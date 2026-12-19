//! Pairing a car with the Sentry USB in it (docs/car-control.md, B), `/api/v1/cars/{car}/control/pairing`. The keys are
//! pasted by the owner on both sides and their fingerprints compared: nothing of it goes over the broker.
//!
//! | Route (admins who see the car) | |
//! |---|---|
//! | `GET .../pairing` | how far it is: the state, both keys' fingerprints, what to type on the Pi |
//! | `POST .../pairing` | `{ vin?, confirm_password, code? }` -> 201: starts one; the Pi's broker password shown once |
//! | `POST .../pairing/key` | `{ pi_key }` -> `{ kid, fingerprint }`: a pasted key read, nothing kept |
//! | `PUT .../pairing` | `{ pi_key, fingerprint, fingerprint_matches: true, login, replace?, confirm_password, code? }`: the Pi's key pinned |
//! | `POST .../pairing/password` | `{ confirm_password, code? }`: a new broker password for the Pi, shown once |
//! | `DELETE .../pairing` | `{ started?, confirm_password }` (never a two-step code): unpaired, the Pi cut off now; with `started` only the one not finished goes |
//!
//! - **Kept** in the database setting [`KEY`], with each car's logins in the broker's own setting: both change together,
//!   under the settings' lock ([`changing`]). Nothing is stored before the first pairing starts.
//! - **Starting** one leaves a car's pairing as it is: the older login works until the new key is pinned. One not
//!   finished within [`STARTED_MS`] is removed with its login.
//! - **The VIN** is never kept by this server, so it is typed when a pairing starts: checked against what is known of
//!   the car, and only its hash (`vin_h`, B.1) kept.
//! - **No command key** (B.4): a data folder that was restored or moved has the pairings and not the key they were made
//!   with. Such a pairing becomes `needs_repair` and its login is turned off, at start before the broker takes a
//!   connection ([`at_start`]), and before every change ([`tidy`]). Only pairing again ends it. While that can't be
//!   told at a start (the disk, or a setting that can't be read) no car-control login signs in; it is tried again until
//!   it can.
//! - Pairing turns no control on: a car paired for the first time, or again after it was unpaired, starts with its
//!   control off ([`super::settings`]); a pairing that needs a repair turns it off until an admin turns it back on. The
//!   Pi forgets its car codes when it is paired again, so every car-code slot known here goes too.
//! - Verifying the Pi (its first signed status, then a `ping`, B.2 step 4) is the command service's: it says what came
//!   of it with [`verified`] and [`key_mismatch`].

use super::keys::KeyError;
use super::settings as control;
use crate::accounts_admin::confirm_password;
use crate::ctx::{Admin, audit_details, target};
use crate::resources::mqtt_broker::{self as broker, StoredLogin};
use crate::resources::{certificate, settings};
use crate::{ApiError, ApiResult, AppState, CarParam, JsonBody, ids};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use carlink::keys::{Side, fingerprint, kid, parse_key_text};
use engine::Engine;
use model::CarId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;

/// The database setting the pairings are kept under (absent until the first one starts). A plain export leaves it out
/// (`moving::plain::strip_settings`).
pub const KEY: &str = "car_control_pairing";
/// How long a started pairing waits for the Pi's key.
pub const STARTED_MS: u64 = 30 * 60_000;
const LOOK_EVERY: Duration = Duration::from_secs(30);

/// Every car's pairing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Pairings {
    /// Car id (`c1`) -> its pairing.
    #[serde(default)]
    pub cars: BTreeMap<String, Pairing>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Pairing {
    /// The Pi whose key is pinned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paired: Option<Paired>,
    /// One started and not finished, beside it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<Started>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairState {
    /// The Pi's key is pinned; nothing it signed was checked with it yet.
    Pinned,
    /// The Pi answered a signed `ping`.
    Verified,
    /// What the Pi sent first was not signed by the pinned key.
    PiKeyMismatch,
    /// This server has no command key (or another one) for it: off until the car is paired again.
    NeedsRepair,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Paired {
    pub state: PairState,
    /// The Pi's login on the built-in broker: its user name (never given out twice, unlike a login's id after the
    /// broker was removed).
    pub login: String,
    /// The command key the Pi was given.
    pub sm_kid: String,
    pub vin_h: String,
    /// The Pi's key, as it was pasted (`spk1:...`).
    pub pi_pub: String,
    pub pi_kid: String,
    pub pinned_ms: u64,
    #[serde(default)]
    pub verified_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Started {
    pub login: String,
    pub sm_kid: String,
    pub vin_h: String,
    pub started_ms: u64,
}

impl Started {
    fn expired(&self, now: u64) -> bool {
        now >= self.started_ms.saturating_add(STARTED_MS)
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/cars/{car}/control/pairing", get(read).post(start).put(pin).delete(unpair))
        .route("/api/v1/cars/{car}/control/pairing/key", post(read_key))
        .route("/api/v1/cars/{car}/control/pairing/password", post(new_password))
}

// ---- the setting

/// The saved pairings. Ones that can't be read are an error, never taken for none (their logins would go).
pub fn load(e: &Engine) -> ApiResult<Pairings> {
    match e.db().setting(KEY) {
        Ok(None) => Ok(Pairings::default()),
        Ok(Some(v)) => serde_json::from_value(v)
            .map_err(|e| ApiError::server(format!("car control's pairings can't be read: {e}"))),
        Err(e) => Err(ApiError::server(format!("reading car control's pairings: {e}"))),
    }
}

fn save(e: &Engine, p: &Pairings) -> ApiResult<()> {
    let r = if p.cars.is_empty() {
        e.db().remove_setting(KEY).map(|_| ())
    } else {
        e.db().set_setting(KEY, serde_json::to_value(p)?)
    };
    r.map_err(|e| ApiError::server(format!("saving car control's pairings: {e}")))
}

/// What a change works on: the pairings and the built-in broker's setting (`None`: never turned on, or removed).
struct Both {
    pairings: Pairings,
    broker: Option<broker::Stored>,
    /// What becomes of a car's command numbers once the pairings are saved (a change that could not be saved must not
    /// have a pairing's numbers start again).
    numbers: Option<(String, Numbers)>,
    /// Why [`tidy`] could judge nothing (the disk).
    unread: Option<KeyError>,
}

#[derive(Clone, Copy)]
enum Numbers {
    Restart,
    Forget,
}

impl Both {
    /// Removes car control's logins that are `gone`; how many.
    fn remove_logins(&mut self, gone: impl Fn(&StoredLogin) -> bool) -> usize {
        let Some(b) = &mut self.broker else { return 0 };
        let before = b.logins.len();
        b.logins.retain(|l| !(l.is_carlink() && gone(l)));
        before - b.logins.len()
    }
}

/// What [`tidy`] did to a car's pairing, for the audit log.
#[derive(Debug, PartialEq, Eq)]
enum Tidied {
    /// A started pairing went.
    Dropped(String),
    NeedsRepair(String),
}

/// What no request does: a started pairing that waited too long, or whose command key is gone, goes; a pairing without
/// its command key (`key`: the one this server has) or its numbers needs a repair, its login turned off; a car-control
/// login of no pairing goes (what a crash between two saves left). A second run changes nothing.
fn tidy(both: &mut Both, key: Option<&str>, has_seq: impl Fn(&str) -> bool, now: u64) -> Vec<Tidied> {
    let mut did = Vec::new();
    for (car, p) in &mut both.pairings.cars {
        if p.started.as_ref().is_some_and(|s| s.expired(now) || key != Some(s.sm_kid.as_str())) {
            p.started = None;
            did.push(Tidied::Dropped(car.clone()));
        }
        if let Some(d) = &mut p.paired
            && d.state != PairState::NeedsRepair
            && (key != Some(d.sm_kid.as_str()) || !has_seq(car))
        {
            d.state = PairState::NeedsRepair;
            d.verified_ms = None;
            did.push(Tidied::NeedsRepair(car.clone()));
        }
    }
    both.pairings.cars.retain(|_, p| p.paired.is_some() || p.started.is_some());
    if let Some(b) = &mut both.broker {
        let cars = &both.pairings.cars;
        b.logins.retain_mut(|l| {
            if !l.is_carlink() {
                return true;
            }
            let Some(p) = l.car.as_ref().and_then(|c| cars.get(c)) else { return false };
            if let Some(d) = p.paired.as_ref().filter(|d| d.login == l.username) {
                l.disabled |= d.state == PairState::NeedsRepair;
                return true;
            }
            p.started.as_ref().is_some_and(|s| s.login == l.username)
        });
    }
    did
}

/// [`tidy`] with what this server has. Nothing is judged while the disk doesn't answer ([`Both::unread`]).
fn tidy_here(app: &AppState, both: &mut Both) -> Vec<Tidied> {
    let logins = both.broker.as_ref().is_some_and(|b| b.logins.iter().any(StoredLogin::is_carlink));
    if both.pairings.cars.is_empty() && !logins {
        return Vec::new();
    }
    let keys = &app.control_keys;
    let key = match keys.command_key() {
        Ok(k) => Some(k.kid()),
        Err(KeyError::Missing | KeyError::Damaged) => None,
        Err(e) => {
            both.unread = Some(e);
            return Vec::new();
        }
    };
    let mut with_seq = std::collections::BTreeSet::new();
    for car in both.pairings.cars.keys() {
        match keys.seq(car) {
            Ok(_) => {
                with_seq.insert(car.clone());
            }
            Err(KeyError::Missing | KeyError::Damaged) => {}
            Err(e) => {
                both.unread = Some(e);
                return Vec::new();
            }
        }
    }
    tidy(both, key.as_deref(), |car| with_seq.contains(car), app.now())
}

/// Saves what changed in `both` since `before`, and makes the running broker it (a removed login's connection closes
/// now). The pairings first: what a crash leaves after them, [`tidy`] puts right at the next start.
fn commit(app: &AppState, e: &Engine, before: (&Pairings, &Option<broker::Stored>), both: &mut Both) -> ApiResult<()> {
    if &both.pairings != before.0 {
        save(e, &both.pairings)?;
    }
    if let Some((car, what)) = both.numbers.take() {
        match what {
            Numbers::Restart => app.control_keys.reset_seq(&car)?,
            Numbers::Forget => {
                if let Err(e) = app.control_keys.forget_seq(&car) {
                    tracing::warn!("car control: the command number of {car} could not be removed: {e}");
                }
            }
        }
    }
    if &both.broker != before.1
        && let Some(b) = &mut both.broker
    {
        b.version += 1;
        broker::save(e, b)?;
        broker::apply_now(app, Some(b));
    }
    Ok(())
}

/// One change of the pairings and the broker's logins, under the settings' lock: [`tidy`] first (kept whatever becomes
/// of `f`), then `f`. Saved only when something changed.
async fn changing<R: Send + 'static>(
    app: &AppState,
    f: impl FnOnce(&AppState, &mut Both) -> ApiResult<R> + Send + 'static,
) -> ApiResult<R> {
    app.blocking(move |app| {
        let (r, did) = {
            let _one = settings::CHANGES.lock().unwrap_or_else(|p| p.into_inner());
            let e = app.service::<Engine>()?;
            let mut both = Both { pairings: load(&e)?, broker: broker::load(&e)?, numbers: None, unread: None };
            let before = (both.pairings.clone(), both.broker.clone());
            let did = tidy_here(app, &mut both);
            // (the control settings first: after a crash between the two, the next look does both)
            super::settings::needs_repair_off(&e, app.now(), &both.pairings.cars)?;
            commit(app, &e, (&before.0, &before.1), &mut both)?;
            if both.unread.is_none() && app.service::<broker::BrokerService>().is_ok_and(|b| b.hold_links(false)) {
                // (left out since the start until now)
                broker::apply_now(app, both.broker.as_ref());
            }
            let before = (both.pairings.clone(), both.broker.clone());
            let r = f(app, &mut both).and_then(|r| commit(app, &e, (&before.0, &before.1), &mut both).map(|()| r));
            // (a repair needed, an unpairing or a pairing made again ends what was under way)
            super::service::rights_changed(app);
            super::sched::settle_up(app, &e);
            (r, did)
        };
        let name = |car: &str| ids::parse_car(car).map_or_else(|| car.to_string(), |c| app.car_name(c));
        for t in did {
            match t {
                Tidied::Dropped(car) => {
                    let said =
                        format!("Removed the unfinished pairing of {} with its Sentry USB, and its login.", name(&car));
                    record(app, "car-link-removed", &car, &said)?;
                }
                Tidied::NeedsRepair(car) => {
                    let said = format!(
                        "Turned off the control of {}: this server has no command key for it (restored or moved). \
                         Pair it again.",
                        name(&car)
                    );
                    record(app, "car-link-needs-repair", &car, &said)?;
                }
            }
        }
        r
    })
    .await
}

/// An audit entry of something no account did.
fn record(app: &AppState, code: &str, car: &str, said: &str) -> ApiResult<()> {
    Ok(app.accounts.audit().record(None, None, code, &audit_details(Some(&format!("car:{car}")), said))?)
}

// ---- on its own

/// Before the broker takes a connection: [`tidy`], and looked at again while a started pairing waits or nothing could
/// be judged (car control's logins are left out until it can: [`broker::BrokerService::hold_links`]). Writes nothing
/// when nothing is paired.
pub async fn at_start(app: &AppState) {
    match look(app).await {
        Ok(false) => {}
        Ok(true) => watch(app),
        Err(e) => {
            tracing::error!("car control's pairings could not be checked, so no paired Sentry USB signs in yet: {e}");
            watch(app);
        }
    }
}

/// [`tidy`] now; whether a started pairing still waits. An error when nothing could be judged.
pub async fn look(app: &AppState) -> ApiResult<bool> {
    changing(app, |_, both| match both.unread.take() {
        Some(e) => Err(e.into()),
        None => Ok(both.pairings.cars.values().any(|p| p.started.is_some())),
    })
    .await
}

/// Looks again until no started pairing waits: one that waited too long goes.
fn watch(app: &AppState) {
    let app = app.downgrade();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(LOOK_EVERY).await;
            let Some(app) = app.upgrade() else { return };
            if crate::moving::data_moved(&app) || matches!(look(&app).await, Ok(false)) {
                return;
            }
        }
    });
}

/// A car's pinned pairing (`None`: none).
pub fn paired(app: &AppState, car: CarId) -> ApiResult<Option<Paired>> {
    Ok(load(&*app.service::<Engine>()?)?.cars.remove(&ids::car(car)).and_then(|p| p.paired))
}

/// Whether a car's pairing now is the one that was read before (`of`): not paired again or given another Pi key since.
/// The Pi's key alone does not tell: pairing again keeps it.
fn same(now: &Paired, of: &Paired) -> bool {
    (&now.login, &now.pi_kid, now.pinned_ms) == (&of.login, &of.pi_kid, of.pinned_ms)
}

/// The Pi of the pairing `of` ([`paired`], as it was when the `ping` was sent) answered a signed `ping`. Whether that is
/// the car's pairing still (a later one, or one that needs a repair, is left as it is).
pub async fn verified(app: &AppState, car: CarId, of: &Paired) -> ApiResult<bool> {
    let of = of.clone();
    changing(app, move |app, both| {
        let d = both.pairings.cars.get_mut(&ids::car(car)).and_then(|p| p.paired.as_mut());
        let Some(d) = d.filter(|d| same(d, &of) && d.state != PairState::NeedsRepair) else { return Ok(false) };
        if d.state != PairState::Verified {
            d.state = PairState::Verified;
            d.verified_ms = Some(app.now());
        }
        Ok(true)
    })
    .await
}

/// The first thing that came from the login of the pairing `of` was not signed by its key: said once, in the audit log
/// too. Only a pairing just pinned becomes this; whether it did.
pub async fn key_mismatch(app: &AppState, car: CarId, of: &Paired) -> ApiResult<bool> {
    let of = of.clone();
    let now_so = changing(app, move |_, both| {
        let d = both.pairings.cars.get_mut(&ids::car(car)).and_then(|p| p.paired.as_mut());
        let Some(d) = d.filter(|d| same(d, &of) && d.state == PairState::Pinned) else { return Ok(false) };
        d.state = PairState::PiKeyMismatch;
        Ok(true)
    })
    .await?;
    if now_so {
        app.blocking_writes(move |app| {
            let said = format!(
                "What the Sentry USB of {} sent is not signed by the key it was paired with. It gets no commands.",
                app.car_name(car)
            );
            record(app, "car-link-bad-signature", &ids::car(car), &said)
        })
        .await?;
    }
    Ok(now_so)
}

/// Whether a Pi pins this server's certificate (its key), or is about to: a car is paired or being paired. Pairings
/// that can't be read count as one. One that needs a repair does not: pairing again gives the Pi the new pin.
pub fn pins_certificate(app: &AppState) -> ApiResult<bool> {
    let now = app.now();
    Ok(load(&*app.service::<Engine>()?).map_or(true, |p| {
        p.cars.values().any(|p| {
            p.paired.as_ref().is_some_and(|d| d.state != PairState::NeedsRepair)
                || p.started.as_ref().is_some_and(|s| !s.expired(now))
        })
    }))
}

// ---- the routes

fn of_login<'a>(b: Option<&'a broker::Stored>, username: &str) -> Option<&'a StoredLogin> {
    b?.logins.iter().find(|l| l.is_carlink() && l.username == username)
}

/// A car's pairing in one word, as the API says it.
pub(super) fn state(p: Option<&Pairing>, now: u64) -> ApiResult<Value> {
    Ok(match p {
        Some(Pairing { paired: Some(d), .. }) => serde_json::to_value(d.state)?,
        Some(Pairing { started: Some(s), .. }) if !s.expired(now) => json!("awaiting_pi_key"),
        _ => json!("unpaired"),
    })
}

/// The whole answer of `GET` and of every change.
fn view(app: &AppState, car: CarId) -> ApiResult<Value> {
    let e = app.service::<Engine>()?;
    let slug = ids::car(car);
    let p = load(&e)?.cars.remove(&slug).unwrap_or_default();
    let b = broker::load(&e)?;
    let running = app.service::<broker::BrokerService>().ok().map(|s| s.broker());
    let login = |username: &str| {
        of_login(b.as_ref(), username).map(|l| {
            let client = running.as_ref().and_then(|r| r.client_for_login(&l.id));
            json!({ "id": l.id, "username": l.username, "disabled": l.disabled, "connected": client.is_some() })
        })
    };
    let state = state(Some(&p), app.now())?;
    let started = p.started.filter(|s| !s.expired(app.now()));
    let key = if p.paired.is_some() || started.is_some() { app.control_keys.command_key().ok() } else { None };
    let pi = |d: &Paired| {
        let print = parse_key_text(Side::Pi, &d.pi_pub).ok().map(|k| fingerprint(&k));
        json!({ "key": d.pi_pub, "kid": d.pi_kid, "fingerprint": print, "pinned_ms": d.pinned_ms })
    };
    Ok(json!({
        "car": slug,
        "state": state,
        "ping_refused": super::service::ping_refused(app, car),
        "vin_h": started.as_ref().map(|s| &s.vin_h).or(p.paired.as_ref().map(|d| &d.vin_h)),
        "sentry_mate": key.map(|k| json!({ "key": k.text(), "kid": k.kid(), "fingerprint": k.fingerprint() })),
        "pi": p.paired.as_ref().map(pi),
        "verified_ms": p.paired.as_ref().and_then(|d| d.verified_ms),
        "login": p.paired.as_ref().and_then(|d| login(&d.login)),
        "started": started.as_ref().map(|s| json!({
            "login": login(&s.login), "started_ms": s.started_ms, "expires_ms": s.started_ms + STARTED_MS,
        })),
        "broker": {
            "enabled": b.as_ref().is_some_and(|b| b.enabled),
            "url": broker::pi_address(app),
            "tls_pin": certificate::spki_pin(app).map(|h| certificate::colon_hex(&h)),
        },
    }))
}

async fn viewed(app: &AppState, car: CarId) -> ApiResult<Json<Value>> {
    app.blocking(move |app| view(app, car).map(Json)).await
}

/// `GET /cars/{car}/control/pairing`: writes nothing, and never a password.
async fn read(State(app): State<AppState>, Admin(_): Admin, CarParam(car): CarParam) -> ApiResult<Json<Value>> {
    viewed(&app, car).await
}

/// `vin_h` for a pairing that starts: of the VIN typed, which must be this car's as far as this server can tell, or the
/// one the car was paired with before. The VIN itself is in no answer, log or file.
fn vin_h_of(app: &AppState, car: CarId, typed: Option<&str>) -> ApiResult<String> {
    let e = app.service::<Engine>()?;
    let Some(typed) = typed else {
        let p = load(&e)?.cars.remove(&ids::car(car)).unwrap_or_default();
        return p.started.map(|s| s.vin_h).or(p.paired.map(|d| d.vin_h)).ok_or_else(|| {
            ApiError::invalid("vin", "Type the car's whole VIN (17 characters): this server keeps only its hash.")
        });
    };
    let bad = || ApiError::invalid("vin", "A VIN is 17 letters and digits.");
    let vin = carlink::keys::vin_canonical(typed).ok_or_else(bad)?;
    let known = e.db().car(car).map_err(|e| ApiError::server(format!("reading a car: {e}")))?.and_then(|c| c.vin);
    let prefix = known.map(|v| v.vin_prefix.to_ascii_uppercase()).unwrap_or_default();
    let whose = e.car_for_full_vin(&vin).map_err(|e| ApiError::server(format!("looking a VIN up: {e}")))?;
    if !vin.starts_with(&prefix) || whose.is_some_and(|c| c != car) {
        return Err(ApiError::invalid("vin", "That is not this car's VIN."));
    }
    carlink::keys::vin_h(&vin).ok_or_else(bad)
}

/// `POST /cars/{car}/control/pairing` (B.2 step 1): the command key made if there is none, or a new one while no car is
/// paired or being paired (B.3), a broker login for the Pi, and 30 minutes to finish. An earlier one not finished goes;
/// the car's pairing stays until the new key is pinned.
async fn start(
    State(app): State<AppState>,
    Admin(v): Admin,
    CarParam(car): CarParam,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Response> {
    body.only(&["vin", "confirm_password", "code"])?;
    let vin = body.str("vin")?.map(str::to_string);
    // (what can't work is said before a two-step code is used up)
    let vin_h = app
        .blocking(move |app| {
            broker::broker_on(broker::load(&*app.service::<Engine>()?)?.as_ref())?;
            vin_h_of(app, car, vin.as_deref())
        })
        .await?;
    broker::reconfirm(&app, &v, &body, &headers).await?;
    let by = v.clone();
    let (login, print) = changing(&app, move |app, both| {
        control::unchanged(app, &by)?;
        // (a key made here replaces one that was missing: the cars paired with that one are marked already)
        broker::broker_on(both.broker.as_ref())?;
        // (with no car paired no Sentry USB needs the old one: a copy someone took of it is of no use from now on)
        let key = if both.pairings.cars.is_empty() {
            app.control_keys.new_command_key(app.now())?
        } else {
            app.control_keys.make_command_key(app.now())?
        };
        let slug = ids::car(car);
        if let Some(old) = both.pairings.cars.entry(slug.clone()).or_default().started.take() {
            both.remove_logins(|l| l.username == old.login);
        }
        let Some(b) = &mut both.broker else { return Err(ApiError::server("the broker's settings went away")) };
        let login = broker::carlink_login(app, b, car)?;
        both.pairings.cars.entry(slug).or_default().started =
            Some(Started { login: login.username.clone(), sm_kid: key.kid(), vin_h, started_ms: app.now() });
        Ok((login, key.fingerprint()))
    })
    .await?;
    watch(&app);
    let said = format!(
        "Started pairing {} with its Sentry USB (broker user {}, Sentry Mate's fingerprint {print}).",
        app.car_name_now(car).await,
        login.username
    );
    v.audit(&app, "car-link-pairing-started", Some(&target("car", Some(car), "")), &said).await?;
    let Json(mut out) = viewed(&app, car).await?;
    out["password"] = json!(login.password);
    Ok((StatusCode::CREATED, Json(out)).into_response())
}

/// A pasted Pi key, taken exactly (the page trims it first).
fn pi_key(body: &JsonBody) -> ApiResult<(String, [u8; 32])> {
    let text = body.req_str("pi_key")?.to_string();
    let key = parse_key_text(Side::Pi, &text)
        .map_err(|e| ApiError::invalid("pi_key", &format!("{}.", e.message())).with("reason", e.code()))?;
    Ok((text, key))
}

/// `POST /cars/{car}/control/pairing/key`: the fingerprint of a pasted key, to compare with the Pi's before it is
/// pinned. Keeps nothing.
async fn read_key(Admin(v): Admin, CarParam(_): CarParam, body: JsonBody) -> ApiResult<Json<Value>> {
    body.only(&["pi_key"])?;
    let (_, key) = pi_key(&body)?;
    v.mark_audited();
    Ok(Json(json!({ "kid": kid(&key), "fingerprint": fingerprint(&key) })))
}

pub(super) fn needs_repair() -> ApiError {
    ApiError::conflict(
        "needs_repair",
        "This server has no command key for this car (restored or moved). Pair it again.",
    )
}

pub(super) fn not_paired() -> ApiError {
    ApiError::conflict("not_paired", "This car is not paired with a Sentry USB.")
}

fn not_started() -> ApiError {
    ApiError::conflict(
        "pairing_not_started",
        "No pairing is waiting for the Sentry USB's key (one not finished within 30 minutes is removed): start it again.",
    )
}

/// Whether `PUT` can pin a key: a pairing was started, or with `replace` there is one whose key can be replaced, and it
/// is the one of the broker user `login` (the one the admin saw), which is still there.
fn may_pin(p: Option<&Pairing>, b: Option<&broker::Stored>, replace: bool, login: &str) -> ApiResult<()> {
    let its = match (replace, p.and_then(|p| p.started.as_ref()), p.and_then(|p| p.paired.as_ref())) {
        (true, _, Some(d)) if d.state == PairState::NeedsRepair => return Err(needs_repair()),
        (true, _, Some(d)) => &d.login,
        (false, Some(s), _) => &s.login,
        (true, _, None) => return Err(not_paired()),
        (false, None, _) => return Err(not_started()),
    };
    if its != login {
        return Err(ApiError::conflict(
            "pairing_changed",
            "This car's pairing was started again since: the Sentry USB has the other one's login. Look at it again.",
        ));
    }
    of_login(b, its).map(|_| ()).ok_or_else(login_removed)
}

/// `PUT /cars/{car}/control/pairing` (B.2 step 3, B.3): the Pi's key pinned for the pairing that was started: the car's
/// command numbers start again and its older login goes. With `replace`, only the key of the pairing there is. `login`
/// and `fingerprint` are what the admin had before them: a pairing started again meanwhile, or another key than the one
/// compared, is refused.
async fn pin(
    State(app): State<AppState>,
    Admin(v): Admin,
    CarParam(car): CarParam,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&["pi_key", "fingerprint", "fingerprint_matches", "login", "replace", "confirm_password", "code"])?;
    let (text, key) = pi_key(&body)?;
    let login = body.req_str("login")?.to_string();
    if body.req_str("fingerprint")? != fingerprint(&key) {
        return Err(ApiError::invalid("fingerprint", "That is another key's fingerprint: compare this key's."));
    }
    if body.bool("fingerprint_matches")? != Some(true) {
        return Err(ApiError::invalid(
            "fingerprint_matches",
            "Compare the fingerprint with the one the Sentry USB shows, and say that they match.",
        ));
    }
    let replace = body.bool("replace")?.unwrap_or(false);
    look(&app).await?;
    let seen = login.clone();
    app.blocking(move |app| {
        let e = app.service::<Engine>()?;
        may_pin(load(&e)?.cars.get(&ids::car(car)), broker::load(&e)?.as_ref(), replace, &seen)
    })
    .await?;
    broker::reconfirm(&app, &v, &body, &headers).await?;
    let by = v.clone();
    let (changed, sm_print, settings) = changing(&app, move |app, both| {
        control::unchanged(app, &by)?;
        let slug = ids::car(car);
        let mut settings = None;
        may_pin(both.pairings.cars.get(&slug), both.broker.as_ref(), replace, &login)?;
        let print = app.control_keys.command_key()?.fingerprint();
        let p = both.pairings.cars.entry(slug.clone()).or_default();
        let (login, sm_kid, vin_h) = match (replace, p.paired.clone(), p.started.clone()) {
            (true, Some(d), _) if d.pi_pub == text => return Ok((false, print, None)),
            (true, Some(d), _) => (d.login, d.sm_kid, d.vin_h),
            (false, _, Some(s)) => {
                let first = p.paired.is_none();
                settings = Some(control::paired(&*app.service::<Engine>()?, app.now(), &slug, first)?);
                p.started = None;
                both.numbers = Some((slug.clone(), Numbers::Restart));
                (s.login, s.sm_kid, s.vin_h)
            }
            _ => return Err(not_paired()),
        };
        p.paired = Some(Paired {
            state: PairState::Pinned,
            login: login.clone(),
            sm_kid,
            vin_h,
            pi_pub: text,
            pi_kid: kid(&key),
            pinned_ms: app.now(),
            verified_ms: None,
        });
        if !replace {
            // (what the older pairing's Pi still does ends with it)
            super::service::leaving(app, car);
            // (with the older login goes the schedule list the broker kept of it)
            both.remove_logins(|l| l.car.as_deref() == Some(&*slug) && l.username != login);
        }
        Ok((true, print, settings))
    })
    .await?;
    if !changed {
        v.mark_audited();
        return viewed(&app, car).await;
    }
    let (name, pi_print) = (app.car_name_now(car).await, fingerprint(&key));
    let (code, said) = if replace {
        ("car-link-pi-key-replaced", format!("Replaced the key of {name}'s Sentry USB: its fingerprint is {pi_print}."))
    } else {
        (
            "car-link-paired",
            format!(
                "Paired {name} with its Sentry USB: Sentry Mate's fingerprint {sm_print}, the Sentry USB's {pi_print}."
            ),
        )
    };
    v.audit(&app, code, Some(&target("car", Some(car), "")), &said).await?;
    if let Some(settings) = settings {
        app.blocking_writes(move |app| control::audit(app, &v, &settings)).await?;
    }
    viewed(&app, car).await
}

/// The login [`new_password`] is for: the pairing's, else the started one's.
fn login_to_reset(p: Option<&Pairing>) -> ApiResult<String> {
    match p {
        Some(Pairing { paired: Some(d), .. }) if d.state == PairState::NeedsRepair => Err(needs_repair()),
        Some(Pairing { paired: Some(d), .. }) => Ok(d.login.clone()),
        Some(Pairing { started: Some(s), .. }) => Ok(s.login.clone()),
        _ => Err(not_paired()),
    }
}

fn login_removed() -> ApiError {
    ApiError::conflict(
        "login_removed",
        "The Sentry USB's login went with the built-in MQTT broker when that was removed. Pair the car again.",
    )
}

/// `POST /cars/{car}/control/pairing/password` (B.3): a new password for the Pi's broker login, shown once; its
/// connection closes now. The keys stay.
async fn new_password(
    State(app): State<AppState>,
    Admin(v): Admin,
    CarParam(car): CarParam,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&["confirm_password", "code"])?;
    look(&app).await?;
    app.blocking(move |app| {
        let e = app.service::<Engine>()?;
        let name = login_to_reset(load(&e)?.cars.get(&ids::car(car)))?;
        of_login(broker::load(&e)?.as_ref(), &name).map(|_| ()).ok_or_else(login_removed)
    })
    .await?;
    broker::reconfirm(&app, &v, &body, &headers).await?;
    let password = broker::new_password()?;
    let hash = broker::sha256_hex(&password);
    let by = v.clone();
    let username = changing(&app, move |app, both| {
        control::unchanged(app, &by)?;
        let name = login_to_reset(both.pairings.cars.get(&ids::car(car)))?;
        let logins = both.broker.iter_mut().flat_map(|b| &mut b.logins);
        let l = logins.into_iter().find(|l| l.is_carlink() && l.username == name).ok_or_else(login_removed)?;
        l.password_sha256 = hash;
        Ok(l.username.clone())
    })
    .await?;
    let said = format!(
        "Gave the Sentry USB of {} a new broker password (user {username}); it was disconnected.",
        app.car_name_now(car).await
    );
    v.audit(&app, "car-link-password-reset", Some(&target("car", Some(car), "")), &said).await?;
    Ok(Json(json!({ "username": username, "password": password })))
}

/// `DELETE /cars/{car}/control/pairing` (B.7): the Pi's login, its pinned key and the car's command numbers go now. The
/// password alone: an emergency off is one field. With `started: true` only the pairing that was started and not finished
/// goes, with its login: the one the car has keeps working.
async fn unpair(
    State(app): State<AppState>,
    Admin(v): Admin,
    CarParam(car): CarParam,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&["started", "confirm_password"])?;
    let cancel = body.bool("started")? == Some(true);
    let password = confirm_password(Some(&body), &headers)?;
    let v2 = v.clone();
    app.blocking(move |app| Ok(app.accounts.confirm_password_only(v2.signed_in(), &password)?)).await?;
    let by = v.clone();
    changing(&app, move |app, both| {
        control::unchanged(app, &by)?;
        let slug = ids::car(car);
        if cancel {
            let p = both.pairings.cars.get_mut(&slug).ok_or_else(not_started)?;
            let started = p.started.take().ok_or_else(not_started)?;
            if p.paired.is_none() {
                both.pairings.cars.remove(&slug);
            }
            both.remove_logins(|l| l.username == started.login);
            return Ok(());
        }
        let there = both.pairings.cars.remove(&slug).is_some();
        let logins = both.remove_logins(|l| l.car.as_deref() == Some(&*slug));
        if !there && logins == 0 {
            return Err(not_paired());
        }
        super::service::leaving(app, car);
        both.numbers = Some((slug, Numbers::Forget));
        Ok(())
    })
    .await?;
    let name = app.car_name_now(car).await;
    let said = if cancel {
        format!("Cancelled the unfinished pairing of {name} with its Sentry USB: its login was removed.")
    } else {
        format!("Unpaired {name} from its Sentry USB: its broker login was removed.")
    };
    v.audit(&app, "car-link-removed", Some(&target("car", Some(car), "")), &said).await?;
    Ok(Json(json!({ "deleted": true })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn login(id: &str, kind: &str, car: &str) -> StoredLogin {
        StoredLogin { username: id.into(), kind: kind.into(), car: Some(car.into()), ..StoredLogin::default() }
    }

    fn paired(login: &str, kid: &str) -> Paired {
        Paired {
            state: PairState::Verified,
            login: login.into(),
            sm_kid: kid.into(),
            vin_h: "0".repeat(16),
            pi_pub: String::new(),
            pi_kid: "p".into(),
            pinned_ms: 1,
            verified_ms: Some(2),
        }
    }

    fn started(login: &str, kid: &str, at: u64) -> Started {
        Started { login: login.into(), sm_kid: kid.into(), vin_h: String::new(), started_ms: at }
    }

    /// c1 paired and being paired again, c2 being paired, a login of no pairing, and an admin's own login.
    fn both() -> Both {
        let cars = BTreeMap::from([
            ("c1".to_string(), Pairing { paired: Some(paired("b1", "k")), started: Some(started("b2", "k", 1_000)) }),
            ("c2".to_string(), Pairing { paired: None, started: Some(started("b3", "k", 2_000)) }),
        ]);
        let mut logins = vec![login("b0", "", "c1")];
        for (id, car) in [("b1", "c1"), ("b2", "c1"), ("b3", "c2"), ("b4", "c1"), ("b5", "c9")] {
            logins.push(login(id, broker::CARLINK, car));
        }
        Both {
            pairings: Pairings { cars },
            broker: Some(broker::Stored { logins, ..broker::Stored::default() }),
            numbers: None,
            unread: None,
        }
    }

    fn logins(b: &Both) -> Vec<(&str, bool)> {
        b.broker.iter().flat_map(|b| &b.logins).map(|l| (l.username.as_str(), l.disabled)).collect()
    }

    #[test]
    fn logins_of_no_pairing_go_and_the_rest_stays() {
        let mut b = both();
        assert!(tidy(&mut b, Some("k"), |_| true, 3_000).is_empty());
        assert_eq!(b.pairings, both().pairings);
        assert_eq!(logins(&b), [("b0", false), ("b1", false), ("b2", false), ("b3", false)]);
    }

    #[test]
    fn a_started_pairing_waits_30_minutes() {
        let mut b = both();
        assert!(tidy(&mut b, Some("k"), |_| true, 1_000 + STARTED_MS - 1).is_empty());
        assert_eq!(tidy(&mut b, Some("k"), |_| true, 1_000 + STARTED_MS), [Tidied::Dropped("c1".into())]);
        assert_eq!(b.pairings.cars["c1"].paired, Some(paired("b1", "k")), "the pairing there was stays");
        assert_eq!(logins(&b), [("b0", false), ("b1", false), ("b3", false)]);
        assert_eq!(tidy(&mut b, Some("k"), |_| true, 2_000 + STARTED_MS), [Tidied::Dropped("c2".into())]);
        assert!(!b.pairings.cars.contains_key("c2"));
        assert_eq!(logins(&b), [("b0", false), ("b1", false)]);
    }

    #[test]
    fn without_its_command_key_or_numbers_a_pairing_needs_a_repair() {
        let repair = || Tidied::NeedsRepair("c1".into());
        // no key, another key: what was started goes too
        for key in [None, Some("another")] {
            let mut b = both();
            let did = tidy(&mut b, key, |_| true, 3_000);
            assert_eq!(did, [Tidied::Dropped("c1".into()), repair(), Tidied::Dropped("c2".into())]);
            let d = b.pairings.cars["c1"].paired.as_ref().map(|d| (d.state, d.verified_ms));
            assert_eq!(d, Some((PairState::NeedsRepair, None)));
            assert_eq!(logins(&b), [("b0", false), ("b1", true)], "its login is off, not gone");
            // said once, and the key coming back does not turn it on again
            let after = b.pairings.clone();
            assert!(tidy(&mut b, Some("k"), |_| true, 3_000).is_empty());
            assert_eq!(b.pairings, after);
            assert_eq!(logins(&b), [("b0", false), ("b1", true)]);
        }
        let mut b = both();
        assert_eq!(tidy(&mut b, Some("k"), |car| car != "c1", 3_000), [repair()], "no command numbers");
    }
}
