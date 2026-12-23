//! The TeslaFi input, for admins: `/api/v1/integrations/teslafi` (docs/ui-api.md, "Integrations: TeslaFi"). For
//! owners who pay for TeslaFi: TeslaFi's own polls of the car, read from its API with the owner's TeslaFi token.
//!
//! | Route | |
//! |---|---|
//! | `GET`/`PATCH /integrations/teslafi` | `{ enabled, accounts, cars, hosts, poll, polls, polls_today, rate_limited_until_ms, last_error, clients_built, tls, version }`; PATCH `{ version, poll }` |
//! | `GET`/`POST /integrations/teslafi/accounts` | POST `{ label, token, time_zone? }` -> 201 Account |
//! | `GET`/`PATCH`/`DELETE /integrations/teslafi/accounts/{account}` | PATCH `{ version, label?, paused?, time_zone?, token? }` |
//! | `GET`/`PUT /integrations/teslafi/accounts/{account}/cars` | PUT `{ version, items: [{ vehicle, match }] }` |
//! | `GET /integrations/teslafi/status` | what each account's poller is doing |
//!
//! All admin only, reads included (`/integrations` is in `policy::ADMIN_READS`). Every change but the car matches
//! asks for the admin's own password again (`confirm_password` or the `X-Sentry-Mate-Password` header) and, when the
//! admin has two-step sign-in on, a code; the car matches take the admin session alone (they store and reveal no
//! token). Every change writes its own audit entry. No answer, audit entry or log line ever holds the TeslaFi
//! token or a VIN serial: the [`teslafi`] crate keeps the token sealed and never hands it out, and the answers here
//! are built from its token-free `Account`.
//!
//! Nothing connects to TeslaFi until an admin adds a token: the service builds no client before that
//! (`clients_built` says how many it built), and a server that starts with no account starts no poller.

use super::overview::Today;
use crate::accounts_admin::{confirm_code, confirm_password};
use crate::ctx::{Admin, JsonBody, audit_details, target};
use crate::events::{Event, Events};
use crate::resources::notices::Notice;
use crate::{ApiError, ApiResult, AppState, Fields, Params, Viewer, ids};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use engine::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use teslafi::{Account, AccountState, AccountStatus, Match, Pace, ServiceError};

/// The TeslaFi input as the web side holds it (handed over with `Builder::service`).
pub type TeslafiService = teslafi::Service<engine::TeslafiSink>;

/// Labels at most (characters).
const MAX_LABEL: usize = 64;

/// The database setting the input's own settings are kept under.
pub const SETTING: &str = "teslafi";

/// The input's settings: how often TeslaFi is read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TeslafiSettings {
    pub poll: Pace,
    /// Supercharger invoices (`/integrations/invoices`): off until an admin turns them on.
    pub invoices: bool,
    pub version: u64,
}

impl TeslafiSettings {
    /// The pollers' cadence: the pace, and whether they read invoices.
    pub fn cadence(&self) -> teslafi::Cadence {
        let mut c = self.poll.cadence();
        c.invoices = self.invoices;
        c
    }
}

impl Default for TeslafiSettings {
    fn default() -> TeslafiSettings {
        TeslafiSettings { poll: Pace::Normal, invoices: false, version: 1 }
    }
}

/// The saved settings (the defaults when none are saved or they don't read).
pub fn load_settings(e: &Engine) -> TeslafiSettings {
    saved_settings(e).unwrap_or_default()
}

/// The saved settings: the defaults when none are saved, an error when the database can't be read (never the
/// defaults then: a change would write them over what was saved).
fn saved_settings(e: &Engine) -> ApiResult<TeslafiSettings> {
    let saved =
        e.db().setting(SETTING).map_err(|err| ApiError::server(format!("reading the TeslaFi settings: {err}")))?;
    Ok(saved.map_or_else(TeslafiSettings::default, |v| {
        serde_json::from_value(v).unwrap_or_else(|err| {
            tracing::error!("the TeslaFi settings can't be read ({err}); the defaults apply until they are saved");
            TeslafiSettings::default()
        })
    }))
}

/// The owner's proxy, the pollers' cadence and the server's default time zone as saved, for
/// [`super::tesla::follow_saved`].
fn saved_options(e: &Engine) -> ApiResult<(Option<tesla::Proxy>, teslafi::Cadence, String)> {
    let server = super::settings::load(e, &[])?;
    let proxy = server.outbound.proxy.as_deref().and_then(tesla::Proxy::parse);
    Ok((proxy, saved_settings(e)?.cadence(), e.default_time_zone()))
}

/// When an account last answered: as saved (every few minutes at most), or as its running poller says, whichever is
/// later.
fn last_ok(a: &Account, st: Option<&AccountStatus>) -> Option<u64> {
    a.last_ok_ms.max(st.and_then(|s| s.last_ok_ms))
}

/// The options the service starts with: the saved pace, the owner's proxy and the server's default time zone.
pub fn options(e: &Engine) -> teslafi::Options {
    let mut o = teslafi::Options::default();
    o.proxy = super::tesla::proxy(e);
    o.cadence = load_settings(e).cadence();
    // (the server's default zone as saved, not the one it started with: it follows the setting)
    o.default_time_zone = e.default_time_zone();
    o
}

/// The TeslaFi input of a server over `engine`, keeping its accounts sealed with `vault` in `data/teslafi`. Builds
/// nothing that talks to the network; start its pollers with [`TeslafiService::start`] (none without an account).
/// What a TeslaFi car first seen and matched to its car by its whole VIN leaves: a `teslafi-car-matched` audit entry in
/// the server's name, about that car, as an admin's match leaves one (counted among the web side's writes, `writes`).
pub fn auto_match_hook(
    engine: &Engine,
    audit: Arc<accounts::Audit>,
    writes: crate::WebWrites,
) -> engine::tesla_in::TeslafiAutoMatchHook {
    let engine = engine.clone();
    Arc::new(move |a: &Account, c: &teslafi::AccountCar| {
        let Some(Match::Car { car }) = c.matched else { return };
        let name = c.display_name.clone().unwrap_or_else(|| c.vehicle.clone());
        let car_name = super::tesla::engine_car_name(&engine, car);
        let summary = format!(
            "Matched TeslaFi car {name} of the TeslaFi account {} to {car_name} automatically by its VIN: it is read \
             from now on.",
            a.label
        );
        let t = crate::ctx::target_of_car(&target("teslafi", None, &format!("{}:{}", a.id, c.vehicle)), Some(car));
        let details = audit_details(Some(&t), &summary);
        let audit = audit.clone();
        crate::writes::hook_write(&writes, move || {
            if let Err(e) = audit.record(None, None, "teslafi-car-matched", &details) {
                tracing::warn!("audit: {e}");
            }
        });
    })
}

/// When TeslaFi refuses an account's token, an audit entry is written in the server's name and the admins' pages get
/// a notice.
pub fn service(
    data: &std::path::Path,
    vault: Arc<vault::Vault>,
    engine: &Engine,
    audit: Arc<accounts::Audit>,
    events: Events,
    writes: crate::WebWrites,
) -> TeslafiService {
    let (audit2, events2, audit3, writes2) = (audit.clone(), events.clone(), audit.clone(), writes.clone());
    let (audit4, writes4, engine4) = (audit.clone(), writes.clone(), engine.clone());
    let hook: engine::tesla_in::TeslafiHook = Arc::new(move |a: &Account| {
        let Some(n) = notice(a) else { return };
        let (what, summary) = match a.state {
            AccountState::Refused => (
                "teslafi-token-refused",
                format!(
                    "TeslaFi refused the token of the TeslaFi account {} (a wrong token, or the TeslaFi subscription \
                     ended): its car is not read.",
                    a.label
                ),
            ),
            _ => ("teslafi-account-error", format!("The TeslaFi account {} is not read: {}", a.label, n.message)),
        };
        let details = audit_details(Some(&target("teslafi", None, &a.id)), &summary);
        let audit = audit.clone();
        crate::writes::hook_write(&writes, move || {
            if let Err(e) = audit.record(None, None, what, &details) {
                tracing::warn!("audit: {e}");
            }
        });
        if let Ok(v) = serde_json::to_value(&n) {
            events.publish(Event::Notice { notice: Arc::new(v), admins_only: true, every_car: true });
        }
    });
    let limited = rate_limit_hook(audit2, events2, writes2);
    let sink = engine::TeslafiSink {
        engine: engine.clone(),
        on_account: Some(hook),
        on_rate_limit: Some(limited),
        on_auto_match: Some(auto_match_hook(&engine4, audit4, writes4)),
    };
    let svc = teslafi::Service::new(data, vault, Arc::new(sink), options(engine));
    let s = svc.clone();
    super::tesla::follow_saved(engine, "TeslaFi", saved_options, move |(proxy, cadence, zone)| {
        s.reconfigure(proxy);
        s.set_cadence(cadence);
        s.set_default_time_zone(&zone);
    });
    // a re-dating done with no ask waiting for it (a restart or the end of a full rebuild carried it on): what
    // follows it is done here, in the server's name
    let (e, s, a) = (engine.clone(), svc.clone(), audit3);
    engine.on_rezone_done(Arc::new(move |car, input| {
        if input == model::Input::TeslafiApi
            && let Err(err) = redate_follow_up(&e, &s, &a, car, None)
        {
            tracing::warn!(car, "what follows a re-dating of TeslaFi's data could not be done: {err:?}");
        }
    }));
    svc
}

/// One follow-up of re-datings at a time ([`redate_follow_up`]): an ask and the hook (a restart's, the end of a full
/// rebuild's) never both write one. Taken before the car's lock, never while it is held.
static FOLLOW_UP: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// What follows the re-datings of a car's TeslaFi data that are done ([`engine::Engine::rezone_owed`]), whoever
/// finished them: an audit entry for each (in the name of the admin who asked, else the server's), the charge costs
/// of the TeslaFi accounts matched to the car read again, then said done; one at a time, so each once. Whether there
/// was any.
pub fn redate_follow_up(
    e: &Engine,
    s: &TeslafiService,
    audit: &accounts::Audit,
    car: model::CarId,
    who: Option<(&str, std::net::IpAddr)>,
) -> ApiResult<bool> {
    let _one = FOLLOW_UP.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let server = |x: engine::Error| ApiError::server(x.to_string());
    let owed = e.rezone_owed(model::Input::TeslafiApi, car).map_err(server)?;
    if owed.is_empty() {
        return Ok(false);
    }
    let accounts: Vec<Account> =
        s.accounts().into_iter().filter(|a| a.cars.iter().any(|c| c.matched == Some(Match::Car { car }))).collect();
    for o in &owed {
        for a in &accounts {
            let m = &o.moved;
            let summary = format!(
                "Dated the data the TeslaFi account {} stored for car {} before {} again: read in {}, not {} ({} \
                 samples, {} state spans, {} drives and {} charges moved). What was built from it is built again, \
                 and TeslaFi's charge costs are read again.",
                a.label,
                ids::car(car),
                utc_minute(o.before_ms),
                o.to,
                o.from,
                m.samples,
                m.spans,
                m.drives,
                m.charges
            );
            let details = audit_details(Some(&target("teslafi", None, &a.id)), &summary);
            audit.record(who.map(|w| w.0), who.map(|w| w.1), "teslafi-data-redated", &details)?;
        }
    }
    for a in &accounts {
        s.restart_costs(&a.id).map_err(|err| failed(s, Some(&a.id), err))?;
    }
    e.api_rezone_followed_up(model::Input::TeslafiApi, car).map_err(server)?;
    Ok(true)
}

/// How long the start's look at live TeslaFi data waits before it tries again a car a rebuild held off.
const SHIFT_LATER: std::time::Duration = std::time::Duration::from_secs(300);

/// The cars the accounts read, each with the zone its times are read in now (a car two accounts read in zones that
/// differ is left out: which of them stored its data is not known).
fn read_zones(s: &TeslafiService) -> Vec<(model::CarId, String)> {
    let mut out: std::collections::BTreeMap<model::CarId, Option<String>> = std::collections::BTreeMap::new();
    for a in s.accounts() {
        let zone = zone_now(s, &a);
        for c in &a.cars {
            let Some(Match::Car { car }) = c.matched else { continue };
            let z = out.entry(car).or_insert_with(|| Some(zone.clone()));
            if z.as_deref() != Some(zone.as_str()) {
                *z = None;
            }
        }
    }
    out.into_iter().filter_map(|(car, z)| Some((car, z?))).collect()
}

/// Live TeslaFi data stored hours early (read as UTC until the account's zone was set right), dated again at the
/// start, once, by itself: the car's other data shows which part of it is early ([`engine::live_shift`]); where it
/// does not, nothing is changed and the next start looks again. What follows is what follows an admin's re-dating (the
/// audit entry, in the server's name, and the charge costs read again). A car a rebuild holds is tried again every
/// 5 minutes while the server runs. Without an account nothing is looked at or written.
pub fn repair_live_times(app: &AppState) -> ApiResult<()> {
    use engine::live_shift::LiveShift;
    let (Ok(s), Ok(e)) = (svc(app), app.service::<Engine>()) else { return Ok(()) };
    // (after the first look, only the cars a rebuild held: the others are looked at again at the next start)
    let mut held: Option<Vec<model::CarId>> = None;
    loop {
        let mut waits = Vec::new();
        for (car, zone) in read_zones(&s) {
            if e.is_stopping() {
                return Ok(());
            }
            if held.as_ref().is_some_and(|h| !h.contains(&car)) {
                continue;
            }
            match e.teslafi_live_shift(car, &zone) {
                Ok(LiveShift::Settled) => {}
                Ok(LiveShift::Right) => tracing::info!(car, "live TeslaFi data: its times are right"),
                Ok(LiveShift::Moved(r)) => tracing::info!(
                    car,
                    samples = r.samples,
                    drives = r.drives,
                    charges = r.charges,
                    "live TeslaFi data read as UTC was dated again in {zone}"
                ),
                Ok(LiveShift::Unsettled(why)) => {
                    tracing::debug!(car, "live TeslaFi data: its times are left as they are: {why}")
                }
                Ok(LiveShift::Waits) => waits.push(car),
                Err(_) if e.is_stopping() => return Ok(()),
                // (what it began stays stored: carried on at the next start)
                Err(x) => tracing::warn!(car, error = %x, "looking at the times of live TeslaFi data"),
            }
            if let Err(x) = redate_follow_up(&e, &s, app.accounts.audit(), car, None) {
                tracing::warn!(car, "what follows a re-dating of TeslaFi's data could not be done: {}", x.message);
            }
        }
        if waits.is_empty() {
            return Ok(());
        }
        for car in &waits {
            // (one asked for that no job is there for is asked for again: none is waited for that nobody does)
            if let Err(x) = e.ask_again(*car) {
                tracing::warn!(car = *car, error = %x, "asking again for the rebuild that its TeslaFi times wait for");
            }
        }
        held = Some(waits);
        let until = std::time::Instant::now() + SHIFT_LATER;
        while std::time::Instant::now() < until {
            if e.is_stopping() {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    }
}

/// What is done when TeslaFi starts limiting an account's requests (a 429 after none): an audit entry in the server's
/// name (counted among the web side's writes, `writes`) and a notice for the admins' pages, as for the Tesla API
/// (`tesla-rate-limited`).
pub fn rate_limit_hook(
    audit: Arc<accounts::Audit>,
    events: Events,
    writes: crate::WebWrites,
) -> engine::tesla_in::TeslafiRateLimitHook {
    Arc::new(move |a: &Account, until_ms: u64| {
        let n = rate_notice(a, until_ms, None);
        let details = audit_details(Some(&target("teslafi", None, &a.id)), &n.message);
        let audit = audit.clone();
        crate::writes::hook_write(&writes, move || {
            if let Err(e) = audit.record(None, None, "teslafi-rate-limited", &details) {
                tracing::warn!("audit: {e}");
            }
        });
        if let Ok(v) = serde_json::to_value(&n) {
            events.publish(Event::Notice { notice: Arc::new(v), admins_only: true, every_car: true });
        }
    })
}

/// The settings changed: the pollers follow a new proxy (they start again with it).
pub fn follow_proxy(app: &AppState, proxy: Option<&str>) {
    if let Ok(svc) = app.service::<TeslafiService>() {
        svc.reconfigure(proxy.and_then(tesla::Proxy::parse));
    }
}

/// The settings changed: the accounts with no zone of their own read TeslaFi's times in the server's default zone.
pub fn follow_time_zone(app: &AppState, zone: &str) {
    if let Ok(svc) = app.service::<TeslafiService>() {
        svc.set_default_time_zone(zone);
    }
}

/// A time in words, UTC to the minute: `2026-11-24 14:05 UTC`.
fn utc_minute(ms: u64) -> String {
    let day = engine::tz::date_str(ms, engine::tz::zone("UTC"));
    format!("{day} {:02}:{:02} UTC", (ms / 3_600_000) % 24, (ms / 60_000) % 60)
}

/// The notice of TeslaFi limiting an account's requests (it answered 429): nothing is asked before `until_ms`.
pub fn rate_notice(a: &Account, until_ms: u64, since_ms: Option<u64>) -> Notice {
    Notice {
        code: "teslafi_rate_limited",
        level: "warning",
        message: format!(
            "TeslaFi is limiting requests for the TeslaFi account \"{}\", next try at {}. This server sets no limit \
             of its own; it waits as long as TeslaFi asks.",
            a.label,
            utc_minute(until_ms)
        ),
        since_ms,
        fix_link: Some("/settings/integrations#teslafi".into()),
        detail: Some(json!({ "account": a.id, "until_ms": until_ms })),
    }
}

/// A span in words: `45 min`, `6 h`, `2 h 30 min`, `3 days`.
fn age_words(ms: u64) -> String {
    let (h, m) = (ms / 3_600_000, (ms / 60_000) % 60);
    match (h, m) {
        (0, m) => format!("{m} min"),
        (h, _) if h >= 48 => format!("{} days", h / 24),
        (h, 0) => format!("{h} h"),
        (h, m) if h < 10 => format!("{h} h {m} min"),
        (h, _) => format!("{h} h"),
    }
}

/// What the age of TeslaFi's data says, as the status words it: `fine`, `no_data` or `time_offset`.
fn data_word(h: teslafi::DataHealth) -> &'static str {
    match h {
        teslafi::DataHealth::Fine => "fine",
        teslafi::DataHealth::NoData { .. } => "no_data",
        teslafi::DataHealth::TimeOffset { .. } => "time_offset",
    }
}

/// The notice of TeslaFi's data being old while the connection works ([`teslafi::data_health`]): `teslafi_no_data`
/// (TeslaFi has had nothing new from the awake car: the problem is on TeslaFi's side) or `teslafi_time_offset`
/// (polls come, dated hours off: the account's time zone is wrong). None while the data is fine.
pub fn data_notice(a: &Account, health: teslafi::DataHealth) -> Option<Notice> {
    let detail = |extra: Value| {
        let mut d = json!({ "account": a.id });
        if let (Some(o), Some(e)) = (d.as_object_mut(), extra.as_object()) {
            o.extend(e.clone());
        }
        Some(d)
    };
    match health {
        teslafi::DataHealth::Fine => None,
        teslafi::DataHealth::NoData { age_ms, last_data_ms } => Some(Notice {
            code: "teslafi_no_data",
            level: "warning",
            message: format!(
                "TeslaFi has had no new data from the car for {} (the TeslaFi account \"{}\"; its last data is from \
                 {}). This server reads TeslaFi without errors, so the car is not sending TeslaFi anything newer: the \
                 problem is on TeslaFi's side or between TeslaFi and the car, not here.",
                age_words(age_ms),
                a.label,
                utc_minute(last_data_ms)
            ),
            since_ms: Some(last_data_ms),
            fix_link: Some("/settings/integrations#teslafi".into()),
            detail: detail(json!({ "last_data_ms": last_data_ms, "age_ms": age_ms })),
        }),
        teslafi::DataHealth::TimeOffset { skew_ms, behind } => Some(Notice {
            code: "teslafi_time_offset",
            level: "warning",
            message: format!(
                "The times TeslaFi gives for the TeslaFi account \"{}\" are {} {} the moment this server reads them, \
                 so every value from it looks {}. Check the account's time zone (Settings, TeslaFi): TeslaFi writes \
                 local time without a zone.",
                a.label,
                age_words(skew_ms),
                if behind { "before" } else { "after" },
                if behind { "old" } else { "to come" }
            ),
            since_ms: None,
            fix_link: Some("/settings/integrations#teslafi".into()),
            detail: detail(json!({ "skew_ms": skew_ms, "behind": behind })),
        }),
    }
}

/// The notice an account in trouble gives (none while it is fine or paused).
pub fn notice(a: &Account) -> Option<Notice> {
    let detail = Some(json!({ "account": a.id }));
    let since_ms = a.last_error.as_ref().map(|e| e.at_ms);
    if a.paused {
        return None;
    }
    match a.state {
        AccountState::Refused => Some(Notice {
            code: "teslafi_token_refused",
            level: "warning",
            message: format!(
                "TeslaFi refused the token of the TeslaFi account \"{}\": a wrong token, or the TeslaFi subscription \
                 ended. Its car is not read until you give a new token (Settings, TeslaFi).",
                a.label
            ),
            since_ms,
            fix_link: Some("/settings/integrations#teslafi".into()),
            detail,
        }),
        AccountState::Error => Some(Notice {
            code: "teslafi_account_error",
            level: "warning",
            message: format!(
                "The TeslaFi account \"{}\" is not read: {}.",
                a.label,
                a.last_error.as_ref().map_or("TeslaFi answers with errors", |e| e.message.as_str())
            ),
            since_ms,
            fix_link: Some("/settings/integrations#teslafi".into()),
            detail,
        }),
        _ => None,
    }
}

/// The notices of every TeslaFi account in trouble (for admins).
pub fn notices(app: &AppState) -> Vec<Notice> {
    let Ok(s) = app.service::<TeslafiService>() else { return Vec::new() };
    let status = s.status();
    let now = app.now();
    let e = app.service::<Engine>().ok();
    let sold = |car| e.as_ref().is_some_and(|e| engine::query::fleet::is_sold(e, car));
    let mut out: Vec<Notice> = Vec::new();
    for a in s.accounts() {
        out.extend(notice(&a));
        let st = status.iter().find(|x| x.account == a.id);
        if a.state == AccountState::Ok
            && !a.paused
            && let Some(until) = st.and_then(|x| x.rate_limited_until_ms)
        {
            let since = st.and_then(|x| x.last_error.as_ref()).filter(|e| e.code == "rate_limited").map(|e| e.at_ms);
            out.push(rate_notice(&a, until, since));
        }
        if let Some(st) = st {
            out.extend(age_notice(&a, st, st.car.is_some_and(sold), now));
        }
    }
    out
}

/// The notice of how old the data of the car an account reads now is ([`data_notice`]). None for a paused account, nor
/// while that car is marked sold (`sold`): nothing of it is taken any more, and TeslaFi may well hear nothing from it.
fn age_notice(a: &Account, st: &AccountStatus, sold: bool, now_ms: u64) -> Option<Notice> {
    if a.paused || sold {
        return None;
    }
    data_notice(a, teslafi::data_health(st, now_ms))
}

/// Whether a vehicle of an account is matched to `car` (it is read for that car), for the car's data sources.
pub fn feeds_car(app: &AppState, car: model::CarId) -> bool {
    app.service::<TeslafiService>()
        .is_ok_and(|s| s.accounts().iter().flat_map(|a| &a.cars).any(|c| c.matched == Some(Match::Car { car })))
}

/// The TeslaFi part of `/system/health`: accounts, matched cars, requests today, the last problem.
pub fn health(app: &AppState) -> Value {
    let Ok(svc) = app.service::<TeslafiService>() else {
        return json!({ "accounts": 0, "cars": 0, "requests_today": 0, "last_error": null });
    };
    let accounts = svc.accounts();
    let status = svc.status();
    json!({
        "accounts": accounts.len(),
        "cars": matched_cars(&accounts),
        "requests_today": status.iter().map(|s| s.polls_today).sum::<u64>(),
        "last_error": last_error(&accounts),
    })
}

/// The TeslaFi row of `/network`: TeslaFi's host (`enabled` while an account is read), off when there is none.
pub fn network_rows(app: &AppState) -> Vec<Value> {
    let Ok(svc) = app.service::<TeslafiService>() else { return Vec::new() };
    let accounts = svc.accounts();
    if accounts.is_empty() {
        return vec![json!({ "purpose": "teslafi", "host": teslafi::HOST, "enabled": false, "last_used_ms": null })];
    }
    let reading = accounts.iter().any(|a| !a.paused && a.state != AccountState::Refused && svc.running(&a.id));
    let status = svc.status();
    let last = accounts.iter().filter_map(|a| last_ok(a, status.iter().find(|s| s.account == a.id))).max();
    svc.hosts()
        .into_iter()
        .map(|h| json!({ "purpose": "teslafi", "host": h, "enabled": reading, "last_used_ms": last }))
        .collect()
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/integrations/teslafi", get(overview).patch(change_settings))
        .route("/api/v1/integrations/teslafi/accounts", get(list).post(add))
        .route("/api/v1/integrations/teslafi/accounts/{teslafi_account}", get(one).patch(change).delete(remove))
        .route("/api/v1/integrations/teslafi/accounts/{teslafi_account}/cars", get(cars).put(put_cars))
        .route("/api/v1/integrations/teslafi/accounts/{teslafi_account}/redate", get(redate_defaults).post(redate))
        .route("/api/v1/integrations/teslafi/accounts/{teslafi_account}/pull", post(pull))
        .route("/api/v1/integrations/teslafi/status", get(status))
}

fn svc(app: &AppState) -> ApiResult<Arc<TeslafiService>> {
    app.service::<TeslafiService>()
}

/// A [`ServiceError`] as the API says it. Never the token or what TeslaFi answered: the codes and plain words only.
fn failed(svc: &TeslafiService, id: Option<&str>, e: ServiceError) -> ApiError {
    match e.code() {
        "no_such_teslafi_account" => ApiError::not_found("no_such_teslafi_account"),
        "no_such_vehicle" => ApiError::not_found("no_such_vehicle"),
        "invalid_token" => ApiError::invalid("token", "Not a TeslaFi token (TeslaFi, Settings, TeslaFi API)."),
        "invalid_time_zone" => ApiError::invalid("time_zone", "Not a time zone (e.g. America/Chicago)."),
        "stale" => ApiError::stale_version(id.and_then(|i| svc.account(i).ok()).map_or(0, |a| a.version)),
        "account_exists" => ApiError::conflict(
            "account_exists",
            "This TeslaFi token's car is already on another TeslaFi account here (or the token is another car's): give \
             that account its token instead.",
        ),
        "car_taken" => ApiError::conflict("car_taken", "That car is already matched to another TeslaFi car."),
        "not_reading" => ApiError::conflict(
            "not_reading",
            "This TeslaFi account is not read now (it is paused, its token was refused, or no car is matched).",
        ),
        "teslafi_refused" => ApiError::new(
            422,
            "teslafi_refused",
            "TeslaFi refused the token: check it on TeslaFi's API page (Settings, TeslaFi API), and that the TeslaFi \
             subscription is active.",
        ),
        "teslafi_unreachable" => ApiError::new(
            502,
            "teslafi_unreachable",
            "TeslaFi could not be reached, or answered with an error. Try again in a few minutes.",
        ),
        _ => ApiError::server(format!("teslafi: {e}")),
    }
}

/// The admin's password again (and two-step code), off the async threads.
async fn reconfirm(app: &AppState, v: &Viewer, body: &JsonBody, headers: &HeaderMap) -> ApiResult<()> {
    let password = confirm_password(Some(body), headers)?;
    let code = confirm_code(Some(body), headers)?;
    let v2 = v.clone();
    app.blocking(move |app| Ok(app.accounts.confirm(v2.signed_in(), &password, code.as_deref())?)).await
}

fn word<T: Serialize>(t: &T) -> Value {
    serde_json::to_value(t).unwrap_or(Value::Null)
}

fn status_word(a: &Account) -> &'static str {
    if a.paused {
        return "paused";
    }
    match a.state {
        AccountState::Checking => "checking",
        AccountState::Ok => "ok",
        AccountState::Refused => "token_refused",
        AccountState::Error => "error",
    }
}

fn match_json(m: Option<Match>) -> Value {
    match m {
        Some(Match::Car { car }) => json!(ids::car(car)),
        Some(Match::New) => json!("new"),
        Some(Match::LeaveOut) => json!("leave_out"),
        None => Value::Null,
    }
}

fn matched_cars(accounts: &[Account]) -> usize {
    accounts.iter().flat_map(|a| &a.cars).filter(|c| matches!(c.matched, Some(Match::Car { .. }))).count()
}

fn error_json(e: &teslafi::store::ErrorInfo) -> Value {
    json!({ "code": e.code, "message": e.message, "at_ms": e.at_ms })
}

/// The newest problem of any account.
fn last_error(accounts: &[Account]) -> Value {
    accounts.iter().filter_map(|a| a.last_error.as_ref().map(|e| (a, e))).max_by_key(|(_, e)| e.at_ms).map_or(
        Value::Null,
        |(a, e)| json!({ "account": a.id, "code": e.code, "message": e.message, "at_ms": e.at_ms }),
    )
}

/// Why an admin of some cars may not change an account or the input's settings.
const EVERY_CAR: &str = "Only an admin who sees every car can change a TeslaFi account or how TeslaFi is read: it reads every car of the \
     account.";

/// Whether `v` may know of an account's car: an admin of every car of each one, an admin of some cars only of one
/// matched to a car they see (an unmatched one may be any car).
fn sees_vehicle(v: &Viewer, c: &teslafi::AccountCar) -> bool {
    v.sees_every_car() || matches!(c.matched, Some(Match::Car { car }) if v.sees(car))
}

/// Whether `v` may know of an account: it reads a car they see. Any other answers as one that does not exist.
fn sees_account(v: &Viewer, a: &Account) -> bool {
    v.sees_every_car() || a.cars.iter().any(|c| sees_vehicle(v, c))
}

/// The accounts `v` may know of.
fn seen_accounts(svc: &TeslafiService, v: &Viewer) -> Vec<Account> {
    svc.accounts().into_iter().filter(|a| sees_account(v, a)).collect()
}

/// The account `id` for `v`: `404` as for one that does not exist when it reads no car they see.
async fn account_for(app: &AppState, s: &Arc<TeslafiService>, id: &str, v: &Viewer) -> ApiResult<Account> {
    let (s, id, v) = (s.clone(), id.to_string(), v.clone());
    app.blocking(move |_| {
        let a = s.account(&id).map_err(|e| failed(&s, Some(&id), e))?;
        if sees_account(&v, &a) { Ok(a) } else { Err(ApiError::not_found("no_such_teslafi_account")) }
    })
    .await
}

/// One car of an account, and the car it most likely is (when not matched: the one car with its VIN prefix).
fn car_json(e: &Engine, c: &teslafi::AccountCar, st: Option<&AccountStatus>) -> Value {
    let suggested = if c.matched.is_none() {
        c.vin_prefix.as_deref().and_then(|p| e.suggest_car(p).ok().flatten()).map(ids::car)
    } else {
        None
    };
    let current = st.is_some_and(|s| s.vehicle.as_deref() == Some(c.vehicle.as_str()));
    json!({
        "vehicle": c.vehicle,
        "vin_prefix": c.vin_prefix,
        "model": c.model.map(|m| format!("Model {m}")),
        "year": c.year,
        "display_name": c.display_name,
        "match": match_json(c.matched),
        "suggested": suggested,
        "current": current,
        "car_state": if current { st.and_then(|s| s.car_state.clone()) } else { None },
    })
}

/// An account as the API writes it (no token: `Account` holds none). For an admin of some cars only the cars matched
/// to cars they see, and none of the account's own activity (what its poller does, when it was last read, its last
/// problem, its requests today, TeslaFi's rate limit): those are of every car it reads.
fn account_json(app: &AppState, day: &Today, e: &Engine, svc: &TeslafiService, a: &Account, v: &Viewer) -> Value {
    let st = svc.status().into_iter().find(|s| s.account == a.id);
    let cars: Vec<Value> = a.cars.iter().filter(|c| sees_vehicle(v, c)).map(|c| car_json(e, c, st.as_ref())).collect();
    if !v.sees_every_car() {
        return json!({
            "id": a.id,
            "label": a.label,
            "hosts": [teslafi::HOST],
            "added_ms": a.added_ms,
            "status": status_word(a),
            "paused": a.paused,
            "time_zone": a.time_zone,
            "running": svc.running(&a.id),
            "mode": null,
            "last_ok_ms": null,
            "last_error": null,
            "polls_today": null,
            "polls_today_zone": null,
            "rate_limited_until_ms": null,
            "tls": st.as_ref().and_then(|s| s.tls),
            "cars": cars,
            "version": a.version,
        });
    }
    json!({
        "id": a.id,
        "label": a.label,
        "hosts": [teslafi::HOST],
        "added_ms": a.added_ms,
        "status": status_word(a),
        "paused": a.paused,
        "time_zone": a.time_zone,
        "running": svc.running(&a.id),
        "mode": st.as_ref().map_or(json!("off"), |s| word(&s.mode)),
        "last_ok_ms": last_ok(a, st.as_ref()),
        "last_error": a.last_error.as_ref().map(error_json),
        "polls_today": day.count(app, &format!("teslafi:{}", a.id), st.as_ref().map_or(0, |s| s.polls_today)),
        "polls_today_zone": day.zone(),
        "rate_limited_until_ms": st.as_ref().and_then(|s| s.rate_limited_until_ms),
        "tls": st.as_ref().and_then(|s| s.tls),
        "cars": cars,
        "version": a.version,
    })
}

/// An account as `v` may see it: one that reads no car they see answers as one that does not exist.
async fn account_answer(app: &AppState, id: String, v: &Viewer) -> ApiResult<Value> {
    account_answer_in(app, Today::of(app, v), id, v).await
}

/// [`account_answer`], its requests today counted as `day` says.
async fn account_answer_in(app: &AppState, day: Today, id: String, v: &Viewer) -> ApiResult<Value> {
    let s = svc(app)?;
    let e = app.service::<Engine>()?;
    let v = v.clone();
    app.blocking(move |app| {
        let a = s.account(&id).map_err(|err| failed(&s, Some(&id), err))?;
        if !sees_account(&v, &a) {
            return Err(ApiError::not_found("no_such_teslafi_account"));
        }
        Ok(account_json(app, &day, &e, &s, &a, &v))
    })
    .await
}

/// How an audit entry says a change of an account's zone ([`zone_changes`] reads it back).
const ZONE_SAID: &str = "set its time zone to ";

fn label_of(body: &JsonBody) -> ApiResult<Option<String>> {
    let Some(l) = body.str("label")? else { return Ok(None) };
    if l.trim().is_empty() {
        return Err(ApiError::invalid("label", "Must not be empty."));
    }
    if l.chars().count() > MAX_LABEL {
        return Err(ApiError::invalid("label", "At most 64 characters."));
    }
    // (the audit entries name the account by its label, and a change of its zone is read back from them)
    if l.to_lowercase().contains(ZONE_SAID) {
        return Err(ApiError::invalid("label", "Must not say \"set its time zone to\"."));
    }
    Ok(Some(l.trim().to_string()))
}

fn token_of(body: &JsonBody) -> ApiResult<Option<teslafi::Secret>> {
    let Some(t) = body.str("token")? else { return Ok(None) };
    let t = t.trim();
    if !teslafi::token_ok(t) {
        return Err(ApiError::invalid("token", "Not a TeslaFi token (TeslaFi, Settings, TeslaFi API)."));
    }
    Ok(Some(teslafi::Secret::new(t)))
}

/// `time_zone`: absent (no change), `null` (the server's default) or an IANA zone.
fn time_zone_of(body: &JsonBody) -> ApiResult<Option<Option<String>>> {
    match body.get("time_zone") {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(z)) if teslafi::time_zone_ok(z.trim()) => Ok(Some(Some(z.trim().to_string()))),
        Some(_) => Err(ApiError::invalid("time_zone", "Must be a time zone (e.g. America/Chicago) or null.")),
    }
}

// ---------------------------------------------------------------- the input as a whole

/// For an admin of some cars: the accounts that read a car they see and those cars only, and nothing of the input's
/// activity (requests, rate limits, problems, clients, charge costs: of every car).
async fn overview(State(app): State<AppState>, Admin(v): Admin) -> ApiResult<Json<Value>> {
    let s = svc(&app)?;
    let e = app.service::<Engine>()?;
    let day = Today::of(&app, &v);
    app.blocking(move |app| {
        let c = s.cadence();
        let settings = saved_settings(&e)?;
        let polls = json!({
            "driving_s": c.driving_ms / 1000,
            "charging_s": c.charging_ms / 1000,
            "parked_s": c.idle_ms / 1000,
            "asleep_s": c.asleep_ms / 1000,
        });
        if !v.sees_every_car() {
            let accounts = seen_accounts(&s, &v);
            let cars = accounts.iter().flat_map(|a| &a.cars).filter(|c| sees_vehicle(&v, c)).count();
            let hosts: Vec<&str> = if accounts.is_empty() { Vec::new() } else { vec![teslafi::HOST] };
            return Ok(Json(json!({
                "enabled": !accounts.is_empty(),
                "accounts": accounts.len(),
                "cars": cars,
                "hosts": hosts,
                "poll": settings.poll.word(),
                "polls": polls,
                "polls_today": null,
                "polls_today_zone": null,
                "rate_limited_until_ms": null,
                "last_error": null,
                "clients_built": null,
                "tls": null,
                "invoices": null,
                "version": settings.version,
            })));
        }
        let accounts = s.accounts();
        let status = s.status();
        Ok(Json(json!({
            "enabled": !accounts.is_empty(),
            "accounts": accounts.len(),
            "cars": matched_cars(&accounts),
            "hosts": s.hosts(),
            "poll": settings.poll.word(),
            "polls": polls,
            "polls_today": status
                .iter()
                .map(|s| day.count(app, &format!("teslafi:{}", s.account), s.polls_today))
                .sum::<u64>(),
            "polls_today_zone": day.zone(),
            "rate_limited_until_ms": status.iter().filter_map(|s| s.rate_limited_until_ms).max(),
            "last_error": last_error(&accounts),
            "clients_built": s.clients_built(),
            "tls": status.iter().find_map(|s| s.tls),
            "invoices": super::invoices::teslafi_block(&e, &s, settings.invoices),
            "version": settings.version,
        })))
    })
    .await
}

/// `PATCH /integrations/teslafi` `{ version, poll }`: how often TeslaFi is read.
async fn change_settings(
    State(app): State<AppState>,
    Admin(v): Admin,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&["version", "poll", "invoices", "confirm_password", "code"])?;
    v.every_car(EVERY_CAR)?;
    let version = body.version()?;
    let invoices = body.bool("invoices")?;
    let pace = match body.str("poll")? {
        None => None,
        Some(p) => Some(Pace::parse(p).ok_or_else(|| ApiError::invalid("poll", "Must be often, normal or gentle."))?),
    };
    reconfirm(&app, &v, &body, &headers).await?;
    let s = svc(&app)?;
    let e = app.service::<Engine>()?;
    let (old, new) = app
        .blocking(move |_| {
            let _one = super::settings::CHANGES.lock().unwrap_or_else(|p| p.into_inner());
            let old = saved_settings(&e)?;
            if old.version != version {
                return Err(ApiError::stale_version(old.version));
            }
            let mut new = old.clone();
            if let Some(p) = pace {
                new.poll = p;
            }
            if let Some(i) = invoices {
                new.invoices = i;
            }
            if new != old {
                new.version = old.version + 1;
                let value = serde_json::to_value(&new).map_err(ApiError::server)?;
                e.db()
                    .set_setting(SETTING, value)
                    .map_err(|err| ApiError::server(format!("teslafi settings: {err}")))?;
                s.set_cadence(new.cadence());
            }
            Ok((old, new))
        })
        .await?;
    if new.invoices != old.invoices {
        let summary = if new.invoices {
            "Turned the charge costs from TeslaFi on."
        } else {
            "Turned the charge costs from TeslaFi off."
        };
        v.audit(&app, "teslafi-invoices-changed", Some(&target("settings", None, "teslafi-invoices")), summary).await?;
    }
    if new.poll != old.poll {
        let summary = format!("Set how often TeslaFi is read to {}.", new.poll.word());
        v.audit(&app, "teslafi-poll-changed", Some(&target("settings", None, "teslafi")), &summary).await?;
    }
    if new == old {
        v.mark_audited();
    }
    overview(State(app), Admin(v)).await
}

/// For an admin of some cars only the accounts whose car read now is one they see, without the account's requests,
/// rate limit and last problem (of every car it reads).
async fn status(State(app): State<AppState>, Admin(v): Admin, q: Params) -> ApiResult<Response> {
    q.wants_csv()?;
    let s = svc(&app)?;
    let day = Today::of(&app, &v);
    let now = app.now();
    let every = v.sees_every_car();
    let items: Vec<Value> = s
        .status()
        .into_iter()
        .filter(|a| every || a.car.is_some_and(|c| v.sees(c)))
        .map(|a| {
            json!({
                "account": a.account,
                "car": a.car.map(ids::car),
                "vehicle": a.vehicle,
                "mode": word(&a.mode),
                "car_state": a.car_state,
                "last_request_ms": a.last_request_ms,
                "next_request_ms": a.next_request_ms,
                "last_data_ms": a.last_data_ms,
                "last_new_ms": a.last_new_ms,
                "data": data_word(teslafi::data_health(&a, now)),
                "polls_today": if every {
                    json!(day.count(&app, &format!("teslafi:{}", a.account), a.polls_today))
                } else {
                    Value::Null
                },
                "polls_today_zone": if every { json!(day.zone()) } else { Value::Null },
                "rate_limited_until_ms": if every { a.rate_limited_until_ms } else { None },
                "tls": a.tls,
                "last_error": if every { a.last_error.as_ref().map(error_json) } else { None },
            })
        })
        .collect();
    crate::csv::answer(&q, "teslafi-status", json!({ "items": items, "next": null }))
}

// ---------------------------------------------------------------- accounts

async fn list(State(app): State<AppState>, Admin(v): Admin, q: Params) -> ApiResult<Response> {
    q.wants_csv()?;
    let s = svc(&app)?;
    let e = app.service::<Engine>()?;
    let day = Today::of(&app, &v);
    app.blocking(move |app| {
        let items: Vec<Value> = seen_accounts(&s, &v).iter().map(|a| account_json(app, &day, &e, &s, a, &v)).collect();
        crate::csv::answer(&q, "teslafi-accounts", json!({ "items": items, "next": null }))
    })
    .await
}

async fn one(State(app): State<AppState>, Admin(v): Admin, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    account_answer(&app, id, &v).await.map(Json)
}

/// `POST /integrations/teslafi/accounts` `{ label, token, time_zone? }`: checked with TeslaFi (one or two reads)
/// before anything is kept.
async fn add(State(app): State<AppState>, Admin(v): Admin, headers: HeaderMap, body: JsonBody) -> ApiResult<Response> {
    body.only(&["label", "token", "time_zone", "confirm_password", "code"])?;
    v.every_car(EVERY_CAR)?;
    let label = label_of(&body)?.unwrap_or_else(|| "TeslaFi account".into());
    let token = token_of(&body)?.ok_or_else(|| ApiError::bad_input("token", "Required."))?;
    let time_zone = time_zone_of(&body)?.flatten();
    reconfirm(&app, &v, &body, &headers).await?;
    let s = svc(&app)?;
    let a = s.add(&label, token, time_zone, app.now()).await.map_err(|e| failed(&s, None, e))?;
    let n = a.cars.len();
    let summary = format!(
        "Added the TeslaFi account {} ({}; checked with TeslaFi).",
        a.label,
        if n == 0 { "its car not named yet".to_string() } else { format!("{n} car{}", if n == 1 { "" } else { "s" }) }
    );
    v.audit(&app, "teslafi-account-added", Some(&target("teslafi", None, &a.id)), &summary).await?;
    Ok((StatusCode::CREATED, Json(account_answer(&app, a.id.clone(), &v).await?)).into_response())
}

/// `PATCH /integrations/teslafi/accounts/{account}` `{ version, label?, paused?, time_zone?, token? }`.
async fn change(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&["version", "label", "paused", "time_zone", "token", "confirm_password", "code"])?;
    let version = body.version()?;
    let label = label_of(&body)?;
    let paused = body.bool("paused")?;
    let time_zone = time_zone_of(&body)?;
    let token = token_of(&body)?;
    let s = svc(&app)?;
    let before = account_for(&app, &s, &id, &v).await?;
    v.every_car(EVERY_CAR)?;
    reconfirm(&app, &v, &body, &headers).await?;
    let change = teslafi::Change { label: label.clone(), paused, time_zone: time_zone.clone() };
    // all or nothing: a new token is checked with TeslaFi first, and when TeslaFi refuses it or cannot be reached
    // nothing at all is changed
    let new_token = token.is_some();
    let after = match token {
        Some(t) => s.change(&id, version, change, Some(t)).await.map_err(|e| failed(&s, Some(&id), e))?,
        None => {
            let (s, id) = (s.clone(), id.clone());
            app.blocking(move |_| s.update(&id, version, change).map_err(|e| failed(&s, Some(&id), e))).await?
        }
    };
    let target = target("teslafi", None, &id);
    let mut audited = false;
    if let Some(p) = paused
        && p != before.paused
    {
        let (what, summary) = if p {
            ("teslafi-account-paused", format!("Paused the TeslaFi account {}: its car is not read.", after.label))
        } else {
            ("teslafi-account-resumed", format!("Resumed the TeslaFi account {}.", after.label))
        };
        v.audit(&app, what, Some(&target), &summary).await?;
        audited = true;
    }
    let mut what = Vec::new();
    if label.as_deref().is_some_and(|l| l != before.label) {
        what.push(format!("renamed it from {}", before.label));
    }
    if let Some(z) = &time_zone
        && *z != before.time_zone
    {
        // (the zone it was read in until now too: the zone a re-dating starts from, [`redate_defaults`]); the zone
        // it is read in unchanged (its own set to the server's default or back) is said otherwise, never read as a
        // change of the zone
        let was = before.time_zone.clone().unwrap_or_else(|| s.default_time_zone());
        let is = z.clone().unwrap_or_else(|| s.default_time_zone());
        what.push(match z {
            _ if is == was && z.is_none() => {
                format!("made it follow the server's default time zone ({was}, as before)")
            }
            _ if is == was => format!("gave it {was} as its own time zone (as before, from the server's default)"),
            Some(z) => format!("{ZONE_SAID}{z} (from {was})"),
            None => format!("{ZONE_SAID}the server's default (from {was})"),
        });
    }
    if !what.is_empty() {
        let summary = format!("Changed the TeslaFi account {}: {}.", after.label, what.join(", "));
        v.audit(&app, "teslafi-account-changed", Some(&target), &summary).await?;
        audited = true;
    }
    if new_token {
        let summary = format!("Gave the TeslaFi account {} a new token (checked with TeslaFi).", after.label);
        v.audit(&app, "teslafi-token-replaced", Some(&target), &summary).await?;
        audited = true;
    }
    if !audited {
        v.mark_audited();
    }
    account_answer(&app, id, &v).await.map(Json)
}

/// `DELETE /integrations/teslafi/accounts/{account}`: polling stops at once and the sealed file (with the token) is
/// deleted. The history already stored stays.
async fn remove(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&["confirm_password", "code"])?;
    let s = svc(&app)?;
    let a = account_for(&app, &s, &id, &v).await?;
    v.every_car(EVERY_CAR)?;
    reconfirm(&app, &v, &body, &headers).await?;
    {
        let (s, id) = (s.clone(), id.clone());
        app.blocking(move |_| s.remove(&id).map_err(|e| failed(&s, Some(&id), e))).await?;
    }
    let summary = format!(
        "Removed the TeslaFi account {}: its token is deleted here; the history already stored stays.",
        a.label
    );
    v.audit(&app, "teslafi-account-removed", Some(&target("teslafi", None, &id)), &summary).await?;
    Ok(Json(json!({ "deleted": true, "id": id })))
}

// ---------------------------------------------------------------- data stored in a wrong zone

/// The newest changes of an account's zone in the audit log, newest first: when, and the zone it was set to (`None`:
/// the server's default). The log is read back from the newest entry, at most this many entries.
const ZONE_CHANGES_LOOKED_AT: usize = 20_000;

/// A change of an account's zone: when, the zone set (none: the server's default), the zone it was read in until then.
type ZoneChange = (u64, Option<String>, Option<String>);

/// The changes of the account's zone in the audit log, newest first (two at most): when, the zone set (none: the
/// server's default) and the zone it was read in until then, where the entry says it.
fn zone_changes(app: &AppState, id: &str) -> ApiResult<Vec<ZoneChange>> {
    let tag = format!("[{}] ", target("teslafi", None, id));
    let (mut out, mut cursor, mut seen) = (Vec::new(), None::<String>, 0usize);
    loop {
        let page = app.accounts.audit().list(accounts::audit::MAX_PAGE, cursor.as_deref())?;
        seen += page.entries.len();
        for e in &page.entries {
            if e.action != "teslafi-account-changed" || !e.details.starts_with(&tag) {
                continue;
            }
            let Some((_, rest)) = e.details.split_once(ZONE_SAID) else { continue };
            let zone = rest.split([',', '.', ' ']).next().unwrap_or_default().trim();
            let was = rest
                .split_once(" (from ")
                .and_then(|(_, w)| w.split_once(')'))
                .map(|(w, _)| w.trim())
                .filter(|w| teslafi::time_zone_ok(w))
                .map(str::to_string);
            let zone = teslafi::time_zone_ok(zone).then(|| zone.to_string());
            // (a zone set to the one the times were read in already: nothing was read otherwise)
            if zone.is_some() && zone == was {
                continue;
            }
            out.push((e.t_ms, zone, was));
            if out.len() >= 2 {
                return Ok(out);
            }
        }
        match page.next {
            // (a page with nothing, or the same place again: the end)
            Some(n) if seen < ZONE_CHANGES_LOOKED_AT && !page.entries.is_empty() && cursor.as_ref() != Some(&n) => {
                cursor = Some(n)
            }
            _ => return Ok(out),
        }
    }
}

/// The zone the account's times are read in now.
fn zone_now(s: &TeslafiService, a: &Account) -> String {
    a.time_zone.clone().unwrap_or_else(|| s.default_time_zone())
}

/// `GET .../accounts/{account}/redate`: what dating its stored data again starts from: the zone its times are read
/// in now, when that was last set (from the audit log; `null` when the log has no change of it) and the zone it was
/// read in before (as the change says it, else the zone of the change before that; the server's default when the
/// zone was never changed; else `null`: not known).
async fn redate_defaults(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let s = svc(&app)?;
    // (a re-dating is of every car of the account: for an admin who sees every car only, as is what it starts from)
    account_for(&app, &s, &id, &v).await?;
    v.every_car(EVERY_CAR)?;
    app.blocking(move |app| {
        let a = s.account(&id).map_err(|e| failed(&s, Some(&id), e))?;
        let changes = zone_changes(app, &id)?;
        let before_ms = changes.first().map(|c| c.0);
        // the zone the data before the moment is in now, when a re-dating said it; else the zone before the last
        // change; not known: the server's default zone
        let e = app.service::<Engine>()?;
        let said = before_ms.and_then(|t| {
            a.cars.iter().find_map(|c| match c.matched {
                Some(Match::Car { car }) => e.rezone_zone_before(model::Input::TeslafiApi, car, t).ok().flatten(),
                _ => None,
            })
        });
        Ok(Json(json!({
            "zone": zone_now(&s, &a),
            "before_ms": before_ms,
            // (the server's zone only when the account's zone was never changed: after a change the log does not
            // say the zone of, an entry written before changes said it, it is not known and the admin gives it)
            "zone_before": said
                .or_else(|| changes.first().and_then(|c| c.2.clone()))
                .or_else(|| changes.get(1).and_then(|c| c.1.clone()))
                .or_else(|| changes.is_empty().then(|| s.default_time_zone())),
        })))
    })
    .await
}

/// `POST .../accounts/{account}/redate` `{ zone_before, before_ms?, confirm_password, code? }`: the data the account
/// stored for its cars before `before_ms` (by its stored time; default: when its zone was last set, from the audit
/// log) was read in `zone_before`: it is dated again in the zone the account's times are read in now
/// ([`engine::rezone`]), what was built from it is built again, and TeslaFi's charge costs are read again from the
/// start. Asking the same again moves nothing. Answers what moved for each car.
async fn redate(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&["zone_before", "before_ms", "confirm_password", "code"])?;
    let zone_before = match body.str("zone_before")?.map(str::trim) {
        Some(z) if teslafi::time_zone_ok(z) => z.to_string(),
        _ => return Err(ApiError::invalid("zone_before", "Must be the time zone the times were read in (e.g. UTC).")),
    };
    let asked = body.u64("before_ms")?;
    if asked.is_some_and(|t| t > app.now()) {
        return Err(ApiError::invalid("before_ms", "Must not be in the future."));
    }
    let s = svc(&app)?;
    let a = account_for(&app, &s, &id, &v).await?;
    v.every_car(EVERY_CAR)?;
    reconfirm(&app, &v, &body, &headers).await?;
    let before_ms = match asked {
        Some(t) => t,
        None => {
            let id = id.clone();
            let changes = app.blocking(move |app| zone_changes(app, &id)).await?;
            changes.first().map(|c| c.0).ok_or_else(|| {
                ApiError::invalid("before_ms", "The audit log has no change of this account's zone: give the moment.")
            })?
        }
    };
    let zone = zone_now(&s, &a);
    let cars: Vec<model::CarId> = a
        .cars
        .iter()
        .filter_map(|c| match c.matched {
            Some(Match::Car { car }) => Some(car),
            _ => None,
        })
        .collect();
    let e = app.service::<Engine>()?;
    // the cars one after the other, then what follows (an audit entry for each car whose data moved, the charge
    // costs read again), all in one task: an answer no one waits for any more does not stop it half way
    v.mark_audited();
    let (who, ip) = (v.name().to_string(), v.client().address);
    let (zb, z) = (zone_before.clone(), zone.clone());
    let (out, errors) = app
        .blocking(move |app| {
            let (mut out, mut errors) = (Vec::new(), Vec::new());
            for car in cars {
                match e.api_rezone(model::Input::TeslafiApi, car, &zb, &z, before_ms) {
                    Ok(r) => out.push(json!({
                        "car": ids::car(car), "samples": r.samples, "spans": r.spans, "drives": r.drives,
                        "charges": r.charges, "already": r.already,
                    })),
                    Err(err) => errors.push(json!({ "car": ids::car(car), "message": err.to_string() })),
                }
                // what follows each re-dating of the car done (this one, one carried on, one an earlier ask
                // finished), also when this ask failed
                // (one that fails stays owed, done at the next ask or start: the other cars are still asked)
                if let Err(err) = redate_follow_up(&e, &s, app.accounts.audit(), car, Some((&who, ip))) {
                    tracing::warn!(car = %ids::car(car), error = %err.message, "a TeslaFi re-dating's follow-up failed; left for later");
                    errors.push(json!({
                        "car": ids::car(car),
                        "message": format!(
                            "what follows the re-dating (its audit entry, the charge costs read again) is done later: {}",
                            err.message
                        ),
                    }));
                }
            }
            match errors.first() {
                Some(first) if out.is_empty() => Err(ApiError::conflict(
                    "redate_failed",
                    first["message"].as_str().unwrap_or("the data could not be dated again").to_string(),
                )),
                _ => Ok((out, errors)),
            }
        })
        .await?;
    Ok(Json(json!({
        "zone_before": zone_before, "zone": zone, "before_ms": before_ms, "cars": out, "errors": errors,
    })))
}

// ---------------------------------------------------------------- "Pull now"

/// Why an admin of some cars may not pull a TeslaFi account.
const PULL_EVERY_CAR: &str =
    "Only an admin who sees every car of the account can pull it: its read is of every car it reads.";

/// `POST /integrations/teslafi/accounts/{account}/pull` `{}`: TeslaFi's latest poll read now, still never within
/// 10 s of the account's last request nor during TeslaFi's wait. Never a wake: the data is only as fresh as
/// TeslaFi's own last poll of the car (`code: new_poll` when it had a newer one, `same_poll` when not). The answer
/// `{ state: read|busy|rate_limited|failed, at_ms, car_state, data_ms, until_ms, code, message, repeated, pending }`.
async fn pull(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path(id): Path<String>,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&[])?;
    let s = svc(&app)?;
    let a = account_for(&app, &s, &id, &v).await?;
    if !a.cars.iter().all(|c| sees_vehicle(&v, c)) {
        v.every_car(PULL_EVERY_CAR)?;
    }
    let ticket = s.pull(&id, app.now()).map_err(|e| failed(&s, Some(&id), e))?;
    v.mark_audited();
    let o = match ticket {
        tesla::Ticket::Done(o) => o,
        tesla::Ticket::Waiting(rx) => match tokio::time::timeout(super::tesla::PULL_WAIT, rx).await {
            Ok(Ok(o)) => o,
            _ => {
                return Ok(Json(json!({
                    "state": "busy",
                    "at_ms": app.now(),
                    "car_state": null,
                    "data_ms": null,
                    "until_ms": null,
                    "code": "pull_under_way",
                    "message": "The pull is still under way: ask again to see how it went.",
                    "repeated": false,
                    "pending": true,
                })));
            }
        },
    };
    let mut out = serde_json::to_value(&o).unwrap_or(Value::Null);
    if let Value::Object(m) = &mut out {
        // (never a wake)
        m.remove("wake");
        m.insert("pending".into(), json!(false));
    }
    Ok(Json(out))
}

// ---------------------------------------------------------------- the cars of an account

async fn cars(State(app): State<AppState>, Admin(v): Admin, Path(id): Path<String>, q: Params) -> ApiResult<Response> {
    q.wants_csv()?;
    crate::csv::answer(&q, "teslafi-account-cars", cars_answer(&app, id, &v).await?)
}

/// An account's cars as the list `GET .../cars` answers (those `v` may see).
async fn cars_answer(app: &AppState, id: String, v: &Viewer) -> ApiResult<Value> {
    // (its cars only: the day's count isn't part of it)
    let a = account_answer_in(app, Today::in_zone(app, None), id, v).await?;
    Ok(json!({ "items": a["cars"].clone(), "next": null, "version": a["version"].clone() }))
}

/// `PUT /integrations/teslafi/accounts/{account}/cars` `{ version, items: [{ vehicle, match }] }`: `match` is a car
/// (`c3`), `"new"` (a new car is made for it), `"leave_out"` (never read) or `null` (not decided: not read). Only a
/// matched car gets TeslaFi's data.
async fn put_cars(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path(id): Path<String>,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    body.only(&["version", "items"])?;
    let version = body.version()?;
    let Some(Value::Array(items)) = body.get("items") else {
        return Err(ApiError::bad_input("items", "Required: a list of { vehicle, match }."));
    };
    let s = svc(&app)?;
    let before = account_for(&app, &s, &id, &v).await?;
    let mut changes: Vec<(String, Option<Match>)> = Vec::new();
    let mut bad = Fields::new();
    let shape = "Must be a car id, \"new\", \"leave_out\" or null.";
    for (i, item) in items.iter().enumerate() {
        let Value::Object(m) = item else {
            return Err(ApiError::bad_input(&format!("items.{i}"), "Must be { vehicle, match }."));
        };
        if let Some(k) = m.keys().find(|k| *k != "vehicle" && *k != "match") {
            return Err(ApiError::bad_input(&format!("items.{i}.{k}"), "Unknown field."));
        }
        let Some(vehicle) = m.get("vehicle").and_then(Value::as_str) else {
            return Err(ApiError::bad_input(&format!("items.{i}.vehicle"), "Required: the car's id here (fv1)."));
        };
        // (a car an admin of some cars may not know of answers as one the account does not have)
        if !before.cars.iter().any(|c| c.vehicle == vehicle && sees_vehicle(&v, c)) {
            bad.add(&format!("items.{i}.vehicle"), "No such car on this account.");
            continue;
        }
        if changes.iter().any(|(v, _)| v == vehicle) {
            bad.add(&format!("items.{i}.vehicle"), "Named twice.");
            continue;
        }
        let m = match m.get("match") {
            None | Some(Value::Null) => None,
            Some(Value::String(w)) if w == "new" => {
                // (a new car would be one this admin does not see)
                if !v.sees_every_car() {
                    bad.add(&format!("items.{i}.match"), "Only an admin who sees every car can make a new car.");
                    continue;
                }
                Some(Match::New)
            }
            Some(Value::String(w)) if w == "leave_out" => Some(Match::LeaveOut),
            Some(Value::String(w)) => {
                let Some(car) = ids::parse_car(w) else {
                    return Err(ApiError::bad_input(&format!("items.{i}.match"), shape));
                };
                if !v.sees_existing(&app, car) {
                    bad.add(&format!("items.{i}.match"), "No such car.");
                    continue;
                }
                Some(Match::Car { car })
            }
            Some(_) => return Err(ApiError::bad_input(&format!("items.{i}.match"), shape)),
        };
        changes.push((vehicle.to_string(), m));
    }
    bad.invalid()?;
    let after = {
        let (s, id, ch) = (s.clone(), id.clone(), changes.clone());
        app.blocking(move |_| s.set_matches(&id, version, &ch).map_err(|e| failed(&s, Some(&id), e))).await?
    };
    let mut audited = false;
    for (vehicle, m) in &changes {
        let old = before.cars.iter().find(|c| &c.vehicle == vehicle).and_then(|c| c.matched);
        if old == *m {
            continue;
        }
        let name = before
            .cars
            .iter()
            .find(|c| &c.vehicle == vehicle)
            .and_then(|c| c.display_name.clone())
            .unwrap_or_else(|| vehicle.clone());
        let car = match m {
            Some(Match::Car { car }) => Some(*car),
            _ => None,
        };
        let of = format!("of the TeslaFi account {}", after.label);
        let summary = match (m, car) {
            (_, Some(c)) => {
                let car_name = app.blocking(move |app| Ok(app.car_name(c))).await?;
                format!("Matched TeslaFi car {name} {of} to {car_name}: it is read from now on.")
            }
            (Some(Match::New), _) => {
                format!("Matched TeslaFi car {name} {of} to a new car of its own: it is read from now on.")
            }
            (Some(Match::LeaveOut), _) => format!("Left TeslaFi car {name} {of} out: it is not read."),
            _ => format!("Unmatched TeslaFi car {name} {of}: it is not read."),
        };
        // (the car it was matched to before when it is matched to none now: the entry is about that car)
        let was = match old {
            Some(Match::Car { car }) => Some(car),
            _ => None,
        };
        let t = crate::ctx::target_of_car(&target("teslafi", None, &format!("{}:{vehicle}", after.id)), car.or(was));
        v.audit(&app, "teslafi-car-matched", Some(&t), &summary).await?;
        audited = true;
    }
    if !audited {
        v.mark_audited();
    }
    // (an admin of some cars who unmatched the last car of theirs on the account sees none of its cars now)
    let e = app.service::<Engine>()?;
    let items = app
        .blocking(move |_| {
            let st = s.status().into_iter().find(|x| x.account == after.id);
            Ok(after
                .cars
                .iter()
                .filter(|c| sees_vehicle(&v, c))
                .map(|c| car_json(&e, c, st.as_ref()))
                .collect::<Vec<Value>>())
        })
        .await?;
    Ok(Json(json!({ "items": items, "next": null, "version": after.version })))
}

/// The charge costs block as `/integrations/teslafi` gives it now (`None` without the TeslaFi input).
pub(crate) fn invoices_now(app: &AppState) -> Option<Value> {
    let s = svc(app).ok()?;
    let e = app.service::<Engine>().ok()?;
    let settings = load_settings(&e);
    Some(super::invoices::teslafi_block(&e, &s, settings.invoices))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account() -> Account {
        Account {
            id: "fa1".into(),
            label: "Made-up TeslaFi".into(),
            added_ms: 0,
            version: 1,
            paused: false,
            time_zone: None,
            state: AccountState::Ok,
            last_ok_ms: None,
            last_error: None,
            cars: Vec::new(),
        }
    }

    #[test]
    fn spans_in_words() {
        assert_eq!(age_words(45 * 60_000), "45 min");
        assert_eq!(age_words(6 * 3_600_000), "6 h");
        assert_eq!(age_words(2 * 3_600_000 + 30 * 60_000), "2 h 30 min");
        assert_eq!(age_words(13 * 3_600_000 + 20 * 60_000), "13 h");
        assert_eq!(age_words(72 * 3_600_000), "3 days");
    }

    #[test]
    fn the_notice_of_no_new_data_says_whose_problem_it_is() {
        // 2027-01-15 02:00 UTC
        let last = 1_799_978_400_000;
        let n = data_notice(&account(), teslafi::DataHealth::NoData { age_ms: 6 * 3_600_000, last_data_ms: last })
            .expect("a notice");
        assert_eq!((n.code, n.level), ("teslafi_no_data", "warning"));
        assert!(n.message.starts_with("TeslaFi has had no new data from the car for 6 h"), "{}", n.message);
        assert!(n.message.contains("2027-01-15 02:00 UTC"), "{}", n.message);
        assert!(n.message.contains("the problem is on TeslaFi's side"), "{}", n.message);
        assert_eq!(n.since_ms, Some(last));
        assert_eq!(n.fix_link.as_deref(), Some("/settings/integrations#teslafi"));
        assert_eq!(n.detail, Some(json!({ "account": "fa1", "last_data_ms": last, "age_ms": 6 * 3_600_000 })));
        assert!(data_notice(&account(), teslafi::DataHealth::Fine).is_none());
    }

    /// TeslaFi's silence and a wrong zone are told of a car the owner has, never of one marked sold.
    #[test]
    fn a_sold_cars_old_teslafi_data_is_no_notice() {
        const NOW: u64 = 1_800_000_000_000;
        const HOUR: u64 = 3_600_000;
        let st = |new_ms: u64, offset_ms: Option<i64>| AccountStatus {
            account: "fa1".into(),
            state: AccountState::Ok,
            mode: teslafi::Mode::Idle,
            vehicle: Some("fv1".into()),
            car: Some(7),
            car_state: Some("Idling".into()),
            polls_today: 0,
            rate_limited_until_ms: None,
            last_request_ms: Some(NOW),
            next_request_ms: None,
            last_data_ms: Some(NOW - 6 * HOUR),
            last_new_ms: Some(new_ms),
            steady_offset_ms: offset_ms,
            awake: true,
            last_ok_ms: Some(NOW),
            last_error: None,
            tls: None,
        };
        let silent = st(NOW - 6 * HOUR, None);
        let offset = st(NOW - 60_000, Some(6 * 3_600_000));
        let code = |st: &AccountStatus, sold: bool| age_notice(&account(), st, sold, NOW).map(|n| n.code);
        assert_eq!(code(&silent, false), Some("teslafi_no_data"));
        assert_eq!(code(&offset, false), Some("teslafi_time_offset"));
        assert_eq!((code(&silent, true), code(&offset, true)), (None, None));
        let paused = Account { paused: true, ..account() };
        assert!(age_notice(&paused, &silent, false, NOW).is_none());
    }

    #[test]
    fn the_notice_of_a_wrong_zone_names_the_setting() {
        let n = data_notice(&account(), teslafi::DataHealth::TimeOffset { skew_ms: 6 * 3_600_000, behind: true })
            .expect("a notice");
        assert_eq!(n.code, "teslafi_time_offset");
        assert!(n.message.contains("are 6 h before the moment this server reads them"), "{}", n.message);
        assert!(n.message.contains("time zone"), "{}", n.message);
        assert_eq!(n.detail, Some(json!({ "account": "fa1", "skew_ms": 6 * 3_600_000, "behind": true })));
    }
}
