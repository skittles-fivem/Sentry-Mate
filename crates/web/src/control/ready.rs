//! "Ready by": the car charged to a battery % by a time, and not before (docs/car-control.md, J.10). It stays at its
//! everyday limit until it has to go on, so it is not left standing with a full battery.
//!
//! - **A plan** ([`Plan`]) says when (a time of day, on days or once), how full, and the everyday limit to go back to.
//!   They are one setting of the database ([`KEY`]), with what each is doing now ([`Run`]), so a restart goes on where
//!   it was.
//! - **When it starts** is worked out again at each look: how long this car takes from the % it has to the one asked
//!   for ([`engine::query::charge_eta::ahead`], its own past charges), and a margin ([`lead_ms`]).
//! - **The battery warm too**, where the plan says so: its heating is turned on [`HEAT_MS`] before the time, only while
//!   the car is plugged in, held at the temperature asked for ([`Plan::heat_to`], on again [`HOLD_DC`] below it), and off at the time.
//!   Unplugged, all of it ends for that time: it does not come on again when the car is plugged in once more. Never blind: without a reading of the battery's temperature it goes off after [`BLIND_MS`]. The charge starts earlier then, as the
//!   heating takes of the same power. What goes wrong with it never holds the charge up.
//! - **What it does**: raises the charge limit; starts the charge where the car does not go on by itself; once the time
//!   has come and the car is full enough, or it was unplugged or driven off, puts the everyday limit back. A limit
//!   that somebody changed meanwhile is left alone. Each is a command like a person's, by the rights of the account that
//!   made the plan ([`By::Schedule`]): never a risky one, and only where the car's switch for commands at set times
//!   is on.
//! - [`step`] decides all of it, with no clock, database or car in it; [`look`] asks it and does what it says.
//!
//! What can't be sent (the Sentry USB is offline, the car is not in Park) is tried again: a plan that was held up for a
//! minute must not leave the car uncharged. Nothing is sent twice for one press: each try is a command of its own, and
//! setting a limit again changes nothing.

use super::confirm;
use super::pairing::PairState;
use super::perm;
use super::routes::{Role, car_state};
use super::service::{Ask, By, Route, issue, trouble};
use super::settings::{self, Person};
use crate::ctx::{CarParam, JsonBody, Viewer, audit_details, target};
use crate::error::Fields;
use crate::resources::notices::Notice;
use crate::{ApiError, ApiResult, AppState, WeakAppState, ids};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, put};
use axum::{Json, Router};
use engine::Engine;
use engine::query::charge_eta::{self, Ahead};
use engine::query::now::now_view_live;
use engine::tz;
use model::{CarId, ChargeId};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// The setting.
pub const KEY: &str = "car_ready";
/// So many plans a car has at most.
const MOST: usize = 10;
const MIN: u64 = 60_000;
/// How often the clock is read, and how often by it the plans are looked at.
const TICK: Duration = Duration::from_secs(1);
const LOOK_MS: u64 = 20_000;
/// The least the limit can be set to (E.3, `set-charge-limit`).
const LEAST_PCT: u64 = 50;
const EVERY_DAY: u8 = 0x7f;
/// Started this long before it would have to be, and a tenth of the time it takes: a cold battery charges slower.
const EARLY_MS: u64 = 10 * MIN;
/// The battery is heated for this long before the time, and the charge starts so much earlier for it.
const HEAT_MS: u64 = 45 * MIN;
const HEAT_TAKES_MS: u64 = 30 * MIN;
/// How warm the battery may be asked to be (tenths of a degree C), and how warm where nothing is said: enough to drive
/// and to brake with the motor, and far below the 50 °C the car heats to by itself for a fast charge.
const HEAT_LEAST_DC: u64 = 100;
const HEAT_MOST_DC: u64 = 450;
const HEAT_USUAL_DC: u16 = 250;
/// Held there: on again once it is this much cooler (5 °F), but not for the last minutes.
const HOLD_DC: u16 = 28;
const HOLD_LAST_MS: u64 = 5 * MIN;
/// A temperature older than this says nothing of now.
const BLIND_MS: u64 = 10 * MIN;
/// So often it is tried to turn the heating on: a car whose software can't do it says no each time.
const HEAT_TRIES: u32 = 5;
/// The longest it reckons with.
const LEAD_MOST_MS: u64 = 20 * 60 * MIN;
/// After the time, a charge that is late still goes on for so long.
const LATE_MS: u64 = 3 * 60 * MIN;
/// This near below what was asked for, it is there (the car stops at its limit, or just under it).
const NEAR_PCT: f64 = 1.0;
/// A car goes on charging by itself once its limit is raised; where it does not within this, it is told to.
const START_AFTER_MS: u64 = 4 * MIN;
const START_AGAIN_MS: u64 = 10 * MIN;
const STARTS: u8 = 3;
/// A limit read this long after it was set is the one the car has (what was on its way before says the old one).
const SETTLED_MS: u64 = MIN;
/// How long a plan that failed is told in the notices, and after how long a limit that could not be put back.
const TOLD_MS: u64 = 24 * 60 * MIN;
const STUCK_MS: u64 = 60 * MIN;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/cars/{car}/control/ready", get(list).post(create))
        .route("/api/v1/cars/{car}/control/ready/{plan}", put(change).delete(remove))
}

/// What this part keeps in memory (`Inner::control_ready`).
#[derive(Default)]
pub struct Ready {
    /// One change of the plans at a time: a look, or a person's.
    one: tokio::sync::Mutex<()>,
    /// When the plans are looked at next.
    next_ms: AtomicU64,
}

// ---- what is kept

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Plans {
    /// The last id given. Never used again: a command's key is made of it.
    last_id: u64,
    /// Car id (`c1`) -> its plans.
    cars: BTreeMap<String, Vec<Plan>>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Plan {
    id: u64,
    on: bool,
    /// Only the next time its clock shows [`Plan::minute`]; it is off after that.
    once: bool,
    /// Bit 0 = Sunday … bit 6 = Saturday, in the car's time zone.
    days: u8,
    /// After midnight.
    minute: u16,
    pct: u8,
    /// The everyday limit, put back after.
    back_pct: u8,
    /// The battery is heated for that time too.
    heat: bool,
    /// How warm it gets at most, in tenths of a degree C (none in a plan of before there was a choice).
    #[serde(skip_serializing_if = "Option::is_none")]
    heat_to_dc: Option<u16>,
    /// Who made it: it may do what they may.
    account: u64,
    /// When it was last changed.
    at_ms: u64,
    /// Removed, and only here until the limit is put back.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    gone: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    run: Option<Run>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last: Option<Last>,
}

/// One time of a plan, from when it had to start until the everyday limit is back.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Run {
    /// The time it is for.
    ready_ms: u64,
    started_ms: u64,
    /// As the plan was when it started.
    pct: u8,
    back_pct: u8,
    /// The limit was, or may have been, raised from here: it has to be put back.
    touched: bool,
    /// When the car had the limit asked for.
    raised_ms: Option<u64>,
    reached_ms: Option<u64>,
    /// The command under way.
    sent: Option<Sent>,
    /// How often the charge was started.
    starts: u8,
    /// Over: only the limit is still to be put back, and the heating to be turned off.
    ended: Option<(End, u64)>,
    heat: Heat,
    /// How often in a row what is to be done now failed, why, and when it is tried again.
    tries: u32,
    why: Option<String>,
    next_ms: u64,
}

/// The heating of a run, with tries of its own.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Heat {
    wanted: bool,
    /// It goes off once the battery is this warm.
    to_dc: u16,
    /// Since when it is, or may be, on from here: it has to be turned off.
    on_ms: Option<u64>,
    /// It was turned on in this run.
    used: bool,
    /// The battery is as warm as asked for, or not much cooler since.
    warm: bool,
    /// It went off as the battery's temperature was not known, and stays so.
    blind: bool,
    tries: u32,
    why: Option<String>,
    next_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Sent {
    id: String,
    what: What,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum What {
    Raise,
    Start,
    Lower,
    HeatOn,
    HeatOff,
}

impl What {
    fn heats(self) -> bool {
        matches!(self, What::HeatOn | What::HeatOff)
    }
}

/// How a time of a plan ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum End {
    /// Full enough by the time.
    Ready,
    /// Full enough, but later.
    Late,
    /// It charged, and did not get there.
    Short,
    /// Unplugged or driven off before it was there.
    Left,
    /// Nothing was sent: `why` says what stood in the way.
    Missed,
    /// Somebody set another limit meanwhile.
    Changed,
    /// The plan was changed, turned off or removed.
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Last {
    ready_ms: u64,
    end: End,
    soc: Option<f64>,
    why: Option<String>,
    at_ms: u64,
}

fn load(e: &Engine) -> ApiResult<Plans> {
    match e.db().setting(KEY) {
        Ok(None) => Ok(Plans::default()),
        Ok(Some(v)) => {
            serde_json::from_value(v).map_err(|e| ApiError::server(format!("the ready-by plans can't be read: {e}")))
        }
        Err(e) => Err(ApiError::server(format!("reading the ready-by plans: {e}"))),
    }
}

fn save(e: &Engine, p: &Plans) -> ApiResult<()> {
    let saved = serde_json::to_value(p).map(|v| e.db().set_setting(KEY, v))?;
    saved.map_err(|e| ApiError::server(format!("saving the ready-by plans: {e}")))
}

// ---- deciding

/// What is known of the car, each reading that can be old with when it was made.
#[derive(Debug, Clone, Default, PartialEq)]
struct Car {
    soc: Option<f64>,
    plugged: Option<(bool, u64)>,
    charging: Option<(bool, u64)>,
    /// On a fast charger: nothing for a plan to do.
    fast: bool,
    limit: Option<(u8, u64)>,
    /// The battery's temperature, °C.
    temp: Option<(f64, u64)>,
    moving: bool,
    /// The charge under way.
    charge: Option<ChargeId>,
}

/// How long before its time a charge of `minutes` has to start (`heat`: with the battery heated meanwhile).
fn lead_ms(minutes: f64, heat: bool) -> u64 {
    let heating = if heat && minutes > 0.0 { HEAT_TAKES_MS } else { 0 };
    ((minutes.max(0.0) * 1.1 * MIN as f64) as u64 + EARLY_MS + heating).min(LEAD_MOST_MS)
}

/// How long after the `tries`th failure in a row it is tried again. `over`: the time has passed, and only something is to
/// be put back: ever more seldom then, as a try may wake the car.
fn again_ms(tries: u32, over: bool) -> u64 {
    let longer = if over { 1 << tries.saturating_sub(5).min(4) } else { 1 };
    (u64::from(tries.clamp(1, 5)) * MIN * longer).min(60 * MIN)
}

impl Plan {
    fn next(&self, after: u64, zone: tz::Tz) -> Option<u64> {
        tz::next_clock(after, zone, self.minute, if self.once { EVERY_DAY } else { self.days })
    }

    /// The time it is for next (not the one it works on now).
    fn next_ms(&self, zone: tz::Tz, now: u64) -> Option<u64> {
        let done = match (&self.run, &self.last) {
            (Some(Run { ended: Some((End::Stopped, _)), .. }), _) => 0,
            (Some(r), _) => r.ready_ms,
            (None, Some(l)) => l.ready_ms,
            (None, None) => 0,
        };
        Some(self).filter(|p| p.on && !p.gone)?.next(done.max(now), zone)
    }

    /// The time it is for changed, or it is not to run any more: what it does now ends.
    fn stop(&mut self, now: u64) {
        self.last = None;
        if let Some(r) = &mut self.run
            && r.ended.is_none()
        {
            r.end(End::Stopped, now);
        }
    }

    /// How warm the battery gets, in tenths of a degree C.
    fn heat_to(&self) -> u16 {
        self.heat_to_dc.unwrap_or(HEAT_USUAL_DC)
    }

    fn named(&self) -> String {
        let warm = if self.heat { " and warm" } else { "" };
        format!("Ready by {} at {}%{warm}", clock(self.minute), self.pct)
    }
}

impl Run {
    fn end(&mut self, how: End, now: u64) {
        (self.ended, self.tries, self.next_ms) = (Some((how, now)), 0, 0);
        if how != End::Missed {
            self.why = None;
        }
    }

    /// The command `what` could not be sent, or was not done.
    fn held(&mut self, what: What, why: &str, now: u64) {
        // (a car that drives is awake: it is asked again soon, for when it is parked)
        let over = self.ended.is_some() && why != "not_in_park";
        let (tries, said, next) = if what.heats() {
            (&mut self.heat.tries, &mut self.heat.why, &mut self.heat.next_ms)
        } else {
            (&mut self.tries, &mut self.why, &mut self.next_ms)
        };
        *tries += 1;
        *said = Some(why.to_string());
        *next = now + again_ms(*tries, over);
    }

    /// Its command ended: done, or (`Err`) why not, and whether it may have happened all the same.
    fn told(&mut self, what: What, done: Result<(), (&str, bool)>, now: u64) {
        self.sent = None;
        let maybe = done.map_or_else(|(_, maybe)| maybe, |()| true);
        match what {
            What::Raise => {
                self.touched |= maybe;
                self.raised_ms = done.is_ok().then_some(now).or(self.raised_ms);
            }
            What::Lower => self.touched &= done.is_err(),
            What::HeatOn if maybe => {
                (self.heat.on_ms, self.heat.used) = (Some(now), true);
                (self.heat.tries, self.heat.next_ms) = (0, 0);
            }
            What::HeatOff if done.is_ok() => self.heat.on_ms = None,
            _ => {}
        }
        match done {
            Ok(()) if what.heats() => (self.heat.tries, self.heat.why) = (0, None),
            Ok(()) => (self.tries, self.why) = (0, None),
            // (one that may be on is not turned on again: what comes next is turning it off, tried at once)
            Err((why, true)) if what == What::HeatOn => self.heat.why = Some(why.to_string()),
            Err((why, _)) => self.held(what, why, now),
        }
    }
}

/// What a plan has to do now. `lead`: how long before its time the charge has to start. `other`: the highest limit
/// another plan of the car holds now. No command of the plan is under way.
fn step(p: &mut Plan, c: &Car, lead: u64, other: Option<u8>, zone: tz::Tz, now: u64) -> Option<What> {
    let begins = if p.heat { lead.max(HEAT_MS) } else { lead };
    let next = p.next_ms(zone, now).filter(|t| now + begins >= *t);
    // (one that only has its limit to put back makes way: what is raised or on stays so)
    let free = p.run.as_ref().is_none_or(|r| r.ended.is_some());
    if let Some(ready_ms) = next.filter(|_| free) {
        if let Some(r) = p.run.take() {
            p.last = last_of(&r, c, now).or(p.last.take());
            let heat = Heat { on_ms: r.heat.on_ms, ..Heat::default() };
            p.run = Some(Run { touched: r.touched, heat, ..Run::default() });
        }
        let heating = (p.heat, p.heat_to());
        let r = p.run.get_or_insert_default();
        (r.ready_ms, r.started_ms, r.pct, r.back_pct) = (ready_ms, now, p.pct, p.back_pct);
        (r.heat.wanted, r.heat.to_dc) = heating;
    }
    let r = p.run.as_mut()?;
    if c.soc.is_some_and(|s| s >= f64::from(r.pct) - NEAR_PCT) {
        r.reached_ms.get_or_insert(now);
    }
    // (another plan of the car sets limits too: what is read then says nothing of a person)
    let settled = r.raised_ms.map(|t| t + SETTLED_MS);
    let by_hand = other.is_none() && c.limit.zip(settled).is_some_and(|((pct, at), since)| at > since && pct != r.pct);

    if r.ended.is_none() {
        let away = c.moving || c.plugged.is_some_and(|(on, at)| !on && at > r.started_ms);
        let how = if r.touched && by_hand {
            Some(End::Changed)
        } else if r.reached_ms.is_some() && (now >= r.ready_ms || away) {
            let late = r.reached_ms.is_some_and(|t| t > r.ready_ms + EARLY_MS);
            Some(if late { End::Late } else { End::Ready })
        } else if away && (r.raised_ms.is_some() || r.heat.used) {
            Some(End::Left)
        } else if now >= r.ready_ms && r.raised_ms.is_none() {
            Some(End::Missed)
        } else {
            (now >= r.ready_ms + LATE_MS).then_some(End::Short)
        };
        if let Some(how) = how {
            r.end(how, now);
            if p.once {
                p.on = false;
            }
        }
    }
    if r.ended.is_some() && (by_hand || other.is_some() || r.back_pct >= r.pct) {
        r.touched = false;
    }

    // the charge first
    let stands = c.moving || c.plugged.is_some_and(|(on, _)| !on);
    let what = if r.ended.is_some() {
        put_back(r, c, now)
    } else {
        let due = r.raised_ms.is_some() || now + lead >= r.ready_ms;
        if due { charge(r, c, stands, other, now) } else { None }
    };
    let what = what.or_else(|| heat(&mut r.heat, c, r.ready_ms, r.ended.is_some(), stands || c.fast, now));
    if what.is_none() && r.ended.is_some() && !r.touched && r.heat.on_ms.is_none() {
        let r = p.run.take()?;
        p.last = last_of(&r, c, now).or(p.last.take());
    }
    what
}

/// The everyday limit, once the time is over.
fn put_back(r: &mut Run, c: &Car, now: u64) -> Option<What> {
    if r.touched && c.moving {
        // (at once when it is parked)
        (r.why, r.tries, r.next_ms) = (Some("not_in_park".into()), 0, 0);
        return None;
    }
    (r.touched && now >= r.next_ms).then_some(What::Lower)
}

/// The charge, from when it has to start. `stands`: it is not plugged in.
fn charge(r: &mut Run, c: &Car, stands: bool, other: Option<u8>, now: u64) -> Option<What> {
    if r.reached_ms.is_some() && r.raised_ms.is_none() {
        // (it is full enough as it is)
        return None;
    }
    if stands || c.fast {
        // (looked at again at once when that is over)
        let why = if stands { "not_plugged_in" } else { "fast_charging" };
        (r.why, r.next_ms, r.tries) = (Some(why.into()), 0, 0);
        return None;
    }
    let Some(since) = r.raised_ms else {
        if other.is_some_and(|o| o >= r.pct) {
            (r.raised_ms, r.why) = (Some(now), None);
            return None;
        }
        return (now >= r.next_ms).then_some(What::Raise);
    };
    let idle = c.charging.is_some_and(|(on, at)| !on && at > since);
    let start = idle && r.reached_ms.is_none() && r.starts < STARTS && now >= since + START_AFTER_MS;
    (start && now >= r.next_ms).then_some(What::Start)
}

/// The battery's heating: on before the time and held at the temperature asked for, off at the time or once the run is
/// over. `no`: not plugged in, or it charges fast.
fn heat(h: &mut Heat, c: &Car, ready_ms: u64, over: bool, no: bool, now: u64) -> Option<What> {
    let known = c.temp.filter(|(_, at)| now.saturating_sub(*at) <= BLIND_MS).map(|(t, _)| t * 10.0);
    let warm = known.is_some_and(|t| t >= f64::from(h.to_dc));
    if let Some(since) = h.on_ms {
        if c.moving {
            // (only a parked car takes it: at once then)
            (h.tries, h.next_ms) = (0, 0);
            return None;
        }
        h.warm |= warm;
        h.blind |= known.is_none() && !h.warm && now >= since + BLIND_MS;
        // (one not plugged in any more would heat from its battery)
        let off = !h.wanted || h.warm || h.blind || over || no || now >= ready_ms;
        return (off && now >= h.next_ms).then_some(What::HeatOff);
    }
    if !h.wanted || h.blind || over || no || now >= ready_ms || now + HEAT_MS < ready_ms {
        return None;
    }
    if h.warm || warm {
        let cooler = known.is_some_and(|t| t <= f64::from(h.to_dc.saturating_sub(HOLD_DC)));
        h.warm = !cooler || now + HOLD_LAST_MS >= ready_ms;
    }
    // (a car that sleeps says no temperature: it wakes for the first time on, and then has to say one)
    (!h.warm && h.tries < HEAT_TRIES && now >= h.next_ms).then_some(What::HeatOn)
}

/// How a run that is over ended (`None`: the plan was changed, and it says nothing of the new one).
fn last_of(r: &Run, c: &Car, now: u64) -> Option<Last> {
    let (end, at_ms) = r.ended.unwrap_or((End::Short, now));
    let why = r.why.clone().filter(|_| end == End::Missed);
    (end != End::Stopped).then_some(Last { ready_ms: r.ready_ms, end, soc: c.soc, why, at_ms })
}

// ---- doing

/// Looks at the plans as long as the app runs.
pub async fn run(app: WeakAppState) {
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let Some(app) = app.upgrade() else { return };
        let (now, next) = (app.now(), app.control_ready.next_ms.load(Ordering::SeqCst));
        // (a clock set back does not keep it waiting)
        if now >= next || next > now + LOOK_MS {
            app.control_ready.next_ms.store(now + LOOK_MS, Ordering::SeqCst);
            if let Err(e) = look(&app).await {
                trouble("looking at the ready-by plans", &e);
            }
        }
    }
}

/// One look at every plan: what came of the command under way, then what is to be done now.
async fn look(app: &AppState) -> ApiResult<()> {
    let _one = app.control_ready.one.lock().await;
    let before = app.blocking(|app| load(&*app.service::<Engine>()?)).await?;
    for (slug, plans) in &before.cars {
        let Some(car) = ids::parse_car(slug).filter(|_| !plans.is_empty()) else { continue };
        // (one car that can't be read keeps no other waiting)
        if let Err(e) = look_at(app, car, plans.clone()).await {
            trouble(&format!("the ready-by plans of {slug}"), &e);
        }
    }
    Ok(())
}

async fn look_at(app: &AppState, car: CarId, mut plans: Vec<Plan>) -> ApiResult<()> {
    let was = plans.clone();
    let (mut plans, todo) = app
        .blocking(move |app| {
            if !app.car_exists(car) {
                return Ok((plans, Vec::new()));
            }
            answers(app, car, &mut plans)?;
            let todo = decide(app, car, &mut plans)?;
            keep(app, car, &was, &plans)?;
            Ok((plans, todo))
        })
        .await?;
    if todo.is_empty() {
        return Ok(());
    }
    let was = plans.clone();
    for (id, what) in todo {
        let Some(p) = plans.iter_mut().find(|p| p.id == id) else { continue };
        let sent = issue(app, ask_of(p, car, what, app.now())).await;
        let now = app.now();
        let Some(r) = &mut p.run else { continue };
        match sent {
            Ok(v) => {
                let id = v["id"].as_str().unwrap_or_default().to_string();
                r.sent = Some(Sent { id, what });
                if what == What::Start {
                    (r.starts, r.next_ms) = (r.starts + 1, now + START_AGAIN_MS);
                }
            }
            Err(e) if e.status >= 500 => return Err(e),
            Err(e) => r.held(what, &reason_of(&e), now),
        }
    }
    // (what is written here was sent: it is kept even when the server stops now)
    app.blocking_writes(move |app| keep(app, car, &was, &plans)).await
}

/// The command `what` of a plan, as its account's.
fn ask_of(p: &Plan, car: CarId, what: What, now: u64) -> Ask {
    let (up, down) = p.run.as_ref().map_or((p.pct, p.back_pct), |r| (r.pct, r.back_pct));
    let body = match what {
        What::Raise => json!({ "verb": "set-charge-limit", "args": { "pct": up } }),
        What::Lower => json!({ "verb": "set-charge-limit", "args": { "pct": down } }),
        What::Start => json!({ "verb": "charge-start", "args": {} }),
        What::HeatOn => json!({ "verb": "battery-precondition", "args": { "on": true } }),
        What::HeatOff => json!({ "verb": "battery-precondition", "args": { "on": false } }),
    };
    Ask {
        by: By::Schedule { id: p.id, account: p.account, name: p.named() },
        car,
        route: Route::Commands,
        body: body.as_object().cloned().unwrap_or_default(),
        key: Some(carlink::keys::scheduler_key(p.id, now)),
        gates: None,
    }
}

/// Why a command was not taken: what a `403` is about says more than its code.
fn reason_of(e: &ApiError) -> String {
    e.extra.get("reason").and_then(Value::as_str).unwrap_or(e.code).to_string()
}

/// Takes in how the commands under way ended.
fn answers(app: &AppState, car: CarId, plans: &mut [Plan]) -> ApiResult<()> {
    let now = app.now();
    for r in plans.iter_mut().filter_map(|p| p.run.as_mut()) {
        let Some(s) = r.sent.clone() else { continue };
        let row = app.control.with(app, |st| st.row(app, car, &s.id))?;
        match row {
            Some(row) if row.in_flight() => {}
            Some(row) if row.status == "done" => r.told(s.what, Ok(()), now),
            Some(row) => {
                let maybe = matches!(row.status.as_str(), "unknown" | "failed" | "cancelled");
                r.told(s.what, Err((row.code.as_deref().unwrap_or(&row.status), maybe)), now);
            }
            None => r.told(s.what, Err(("unknown", true)), now),
        }
    }
    Ok(())
}

/// [`step`] for each plan of the car that has no command under way.
fn decide(app: &AppState, car: CarId, plans: &mut Vec<Plan>) -> ApiResult<Vec<(u64, What)>> {
    if plans.iter().all(|p| p.run.is_none() && !p.on) {
        plans.retain(|p| !p.gone);
        return Ok(Vec::new());
    }
    let (e, now) = (app.service::<Engine>()?, app.now());
    let (c, zone) = car_now(app, &e, car)?;
    let mut out = Vec::new();
    for i in 0..plans.len() {
        let holds = |p: &Plan| p.run.as_ref().filter(|r| r.ended.is_none() && r.touched).map(|r| r.pct);
        let other = plans.iter().enumerate().filter(|(j, _)| *j != i).filter_map(|(_, p)| holds(p)).max();
        let p = &mut plans[i];
        if p.run.as_ref().is_some_and(|r| r.sent.is_some()) {
            continue;
        }
        let was = p.last.clone();
        let lead = lead_ms(ahead_for(&e, car, &c, p, now)?.minutes, p.heat);
        if let Some(what) = step(p, &c, lead, other, zone, now) {
            out.push((p.id, what));
        }
        if p.last != was
            && let Some(l) = p.last.as_ref().filter(|l| matches!(l.end, End::Missed | End::Short))
        {
            say_missed(app, car, p, l);
        }
    }
    plans.retain(|p| !(p.gone && p.run.is_none()));
    Ok(out)
}

/// How long the charge of a plan takes from what the car has now (its everyday limit while that is not known).
fn ahead_for(e: &Engine, car: CarId, c: &Car, p: &Plan, now: u64) -> ApiResult<Ahead> {
    let from = c.soc.unwrap_or(f64::from(p.back_pct));
    charge_eta::ahead(e, car, c.charge, (from, f64::from(p.pct)), now).map_err(crate::resources::now::failed)
}

/// The car as its inputs and its Sentry USB last said, the newer of the two, and the time zone it is in.
fn car_now(app: &AppState, e: &Engine, car: CarId) -> ApiResult<(Car, tz::Tz)> {
    let (n, _) = now_view_live(e, car).map_err(crate::resources::now::failed)?;
    let now = app.now();
    let (said, pi_cable) = app.control.with(app, |st| {
        st.link(app, car)?;
        let l = st.links.get(&car);
        // (the Sentry USB says it beside its battery warm-up)
        let cable = l.and_then(|l| l.status.as_ref()).and_then(|s| {
            let w = s.v.get("warmup")?;
            let age = w.get("age_ms").and_then(Value::as_u64).unwrap_or(0);
            Some((w.get("plugged_in")?.as_bool()?, s.recv_ms.saturating_sub(age)))
        });
        Ok::<_, ApiError>((car_state(app, l, car), cable))
    })?;
    let heard = |k: &str| Some((&said[k]["value"], now.saturating_sub(said[k]["age_ms"].as_u64()?)));
    let flag = |k: &str| heard(k).and_then(|(v, at)| Some((v.as_bool()?, at)));
    let newer = |a: Option<(bool, u64)>, b: Option<(bool, u64)>| match (a, b) {
        (Some(a), Some(b)) => Some(if a.1 >= b.1 { a } else { b }),
        (a, b) => a.or(b),
    };
    let ch = &n.charge;
    let charging = ch.status.as_ref().map(|v| (v.value == "charging", v.at_ms));
    let limit = [
        ch.limit_pct.as_ref().map(|v| (v.value.round() as u8, v.at_ms)),
        heard("limit_pct").and_then(|(v, at)| Some((u8::try_from(v.as_u64()?).ok()?, at))),
    ];
    let gear = confirm::gear(app, car).is_some_and(|(g, age)| age <= 5000 && g != "P");
    let car = Car {
        soc: n.soc_pct.as_ref().map(|v| v.value),
        // (never by the latch, `cable_latched`: it says how the lock stands, not that a cable is in it)
        plugged: newer(ch.plugged.as_ref().map(|v| (v.value, v.at_ms)), pi_cable),
        charging: newer(charging, flag("charging")),
        fast: ch.kind.as_ref().is_some_and(|k| k.value == "dc") && charging.is_some_and(|(on, _)| on),
        limit: limit.into_iter().flatten().max_by_key(|(_, at)| *at),
        temp: n.battery_c.as_ref().map(|v| (v.value, v.at_ms)),
        moving: gear || (n.driving && !n.stale),
        charge: n.live_basis.charge(),
    };
    Ok((car, tz::zone(&n.time_zone)))
}

/// Writes the plans of one car down where they changed; the others stay as they are.
fn keep(app: &AppState, car: CarId, was: &[Plan], plans: &[Plan]) -> ApiResult<()> {
    if was == plans {
        return Ok(());
    }
    let e = app.service::<Engine>()?;
    let (slug, mut all) = (ids::car(car), load(&e)?);
    if plans.is_empty() {
        all.cars.remove(&slug);
    } else {
        all.cars.insert(slug, plans.to_vec());
    }
    save(&e, &all)
}

/// A plan that failed, in the audit log. It never fails what it tells of.
fn say_missed(app: &AppState, car: CarId, p: &Plan, l: &Last) {
    let said = missed_said(&app.car_name(car), p, l);
    let details = audit_details(Some(&target("car", Some(car), "")), &said);
    if let Err(e) = app.accounts.audit().record(None, None, "car-control-ready-missed", &details) {
        tracing::error!("car control: the audit log could not record a plan that failed: {e}");
    }
}

fn missed_said(name: &str, p: &Plan, l: &Last) -> String {
    let had = l.soc.map(|s| format!(" It was at {}%.", s.round())).unwrap_or_default();
    let why = match l.why.as_deref() {
        _ if l.end == End::Short => "it charged too slowly, or stopped",
        Some("not_plugged_in") => "it was not plugged in",
        Some("fast_charging") => "it was at a fast charger",
        Some("pi_offline") => "its Sentry USB was offline",
        Some("ble_down") => "its Sentry USB had no Bluetooth link to it",
        Some("pi_control_off") => "control is off on its Sentry USB",
        Some("not_in_park") => "it was not in Park",
        Some("car_off") => "commands at set times, or its control, are off",
        _ => "the command could not be sent or done",
    };
    format!("{name} was not charged to {}% by {}: {why}.{had}", p.pct, clock(p.minute))
}

/// `07:05`.
fn clock(minute: u16) -> String {
    format!("{:02}:{:02}", minute / 60, minute % 60)
}

/// For an admin: the plans that failed lately, and a limit that could not be put back.
pub(crate) fn notices(app: &AppState, v: &Viewer) -> Vec<Notice> {
    let Some(all) = app.service::<Engine>().ok().and_then(|e| load(&e).ok()) else { return Vec::new() };
    let now = app.now();
    let mut out = Vec::new();
    for (slug, plans) in &all.cars {
        let Some(car) = ids::parse_car(slug).filter(|c| v.sees_existing(app, *c)) else { continue };
        let name = app.car_name(car);
        let mut one = |code, message, at| {
            out.push(Notice {
                code,
                level: "warning",
                message,
                since_ms: Some(at),
                fix_link: Some(format!("/cars/{slug}/schedules").into()),
                detail: Some(json!({ "car": slug })),
            });
        };
        for p in plans {
            // (not plugged in is nothing to repair)
            let failed = |l: &&Last| {
                matches!(l.end, End::Missed | End::Short)
                    && l.why.as_deref() != Some("not_plugged_in")
                    && now.saturating_sub(l.at_ms) < TOLD_MS
            };
            if let Some(l) = p.last.as_ref().filter(failed) {
                one("car_ready_missed", missed_said(&name, p, l), l.at_ms);
            }
            let on = p.run.as_ref().and_then(|r| Some((r.heat.on_ms?, r.ready_ms)));
            if let Some((_, at)) = on.filter(|(_, ready)| now >= ready + STUCK_MS) {
                let said = format!("The battery heating of {name} could not be turned off yet: it may still be on.");
                one("car_ready_heating_stays", said, at);
            }
            if let Some(r) = p.run.as_ref().filter(|r| r.touched && r.why.as_deref() != Some("not_in_park"))
                && let Some((_, at)) = r.ended.filter(|(_, at)| now.saturating_sub(*at) >= STUCK_MS)
            {
                let said = format!(
                    "The charge limit of {name} could not be put back to {}% yet: it may still be {}%.",
                    r.back_pct, r.pct
                );
                one("car_ready_limit_stays", said, at);
            }
        }
    }
    out
}

// ---- the routes

/// Whether an account may make plans for the car: it may send what they send.
fn may_plan(s: &perm::Control, role: &str, p: &Person, car: CarId, now: u64) -> bool {
    // (what is off for the car, or not paired, stops them from running: `why_not` says so)
    let may = |verb: &str, args: Value| {
        let args = args.as_object().cloned().unwrap_or_default();
        perm::may(s, p.who(car), &ids::car(car), true, verb, &args, now).is_ok()
    };
    role == "admin" || (may("set-charge-limit", json!({ "pct": 80 })) && may("charge-start", json!({})))
}

/// Whether an account's plans may heat the battery.
fn may_heat(s: &perm::Control, role: &str, p: &Person, car: CarId, now: u64) -> bool {
    let args = Map::from_iter([("on".to_string(), json!(true))]);
    role == "admin" || perm::may(s, p.who(car), &ids::car(car), true, "battery-precondition", &args, now).is_ok()
}

/// Why nothing of a plan of `p` would be sent now, as long as nobody changes a setting; `heat`: of its heating.
fn why_not(app: &AppState, s: &perm::Control, p: &Person, car: CarId, heat: bool) -> ApiResult<Option<&'static str>> {
    let slug = ids::car(car);
    let state = super::pairing::paired(app, car)?.map(|p| p.state);
    let (verb, k, v) =
        if heat { ("battery-precondition", "on", json!(true)) } else { ("set-charge-limit", "pct", json!(80)) };
    let verified = state == Some(PairState::Verified);
    let may = perm::may(s, p.who(car), &slug, verified, verb, &Map::from_iter([(k.to_string(), v)]), app.now());
    Ok(match may {
        Err(_) if state.is_none() => Some("unpaired"),
        Err(why) => Some(why.reason()),
        Ok(_) if !s.cars.get(&slug).is_some_and(|c| c.schedules) => Some("set_times_off"),
        Ok(_) => None,
    })
}

async fn list(State(app): State<AppState>, v: Viewer, CarParam(car): CarParam) -> ApiResult<Json<Value>> {
    app.blocking(move |app| view(app, &v, car)).await.map(Json)
}

fn view(app: &AppState, v: &Viewer, car: CarId) -> ApiResult<Value> {
    let role = Role::of(app, v, car)?;
    let (e, now) = (app.service::<Engine>()?, app.now());
    let s = settings::load(&e)?;
    let me = Person::of(app, v.id()).ok_or_else(ApiError::not_signed_in)?;
    let (c, zone) = car_now(app, &e, car)?;
    let edits = may_plan(&s, role.word, &me, car, now);
    let plans = load(&e)?.cars.remove(&ids::car(car)).unwrap_or_default();
    let mut items = Vec::new();
    for p in plans.iter().filter(|p| !p.gone) {
        let owner = Person::of(app, p.account);
        let takes = ahead_for(&e, car, &c, p, now)?;
        let next = p.next_ms(zone, now);
        let run = p.run.as_ref().filter(|r| r.ended.is_none());
        let ready = run.map(|r| r.ready_ms).or(next);
        let phase = match &p.run {
            Some(r) if r.ended.is_some() => "putting_back",
            Some(r) if r.reached_ms.is_some() => "ready",
            Some(r) if r.raised_ms.is_some() => "charging",
            Some(_) => "starting",
            None if p.on => "waiting",
            None => "off",
        };
        // (whose it is only to an admin who may know of the account)
        let by = owner.as_ref().filter(|o| role.word == "admin" && o.known_to(v)).map(|o| o.view.name.clone());
        items.push(json!({
            "id": p.id.to_string(), "on": p.on, "once": p.once, "days": p.days, "minute": p.minute, "pct": p.pct,
            "back_pct": p.back_pct, "at_ms": p.at_ms, "you": p.account == v.id(), "by": by,
            "may_edit": edits && (role.word == "admin" || p.account == v.id()),
            "ready_ms": ready, "start_ms": ready.map(|t| t.saturating_sub(lead_ms(takes.minutes, p.heat))),
            "takes_min": takes.minutes.round(), "takes_kw": (takes.kw * 10.0).round() / 10.0,
            "takes_from": if takes.charges == 0 { "guess" } else if takes.here { "here" } else { "elsewhere" },
            "phase": phase, "why": p.run.as_ref().and_then(|r| r.why.as_deref()),
            "why_not": match &owner { Some(o) => why_not(app, &s, o, car, false)?, None => Some("account_gone") },
            "heat": p.heat, "heat_ms": ready.filter(|_| p.heat).map(|t| t.saturating_sub(HEAT_MS)),
            "heating": p.run.as_ref().is_some_and(|r| r.heat.on_ms.is_some()),
            "heat_to_dc": p.heat_to(), "heat_warm": p.run.as_ref().is_some_and(|r| r.heat.warm),
            "heat_why": p.run.as_ref().and_then(|r| {
                r.heat.why.as_deref().or(r.heat.blind.then_some("no_temperature"))
            }),
            "heat_why_not": match owner.as_ref().filter(|_| p.heat) {
                Some(o) => why_not(app, &s, o, car, true)?,
                None => None,
            },
            "last": p.last,
        }));
    }
    Ok(json!({
        "level": if edits { "edit" } else { "view" }, "why_not": why_not(app, &s, &me, car, false)?,
        "may_heat": edits && may_heat(&s, role.word, &me, car, now), "heat_why_not": why_not(app, &s, &me, car, true)?,
        "time_zone": zone.name(), "most": MOST,
        "car": { "soc_pct": c.soc, "limit_pct": c.limit.map(|l| l.0), "plugged": c.plugged.map(|p| p.0),
            "battery_c": c.temp.map(|t| t.0) },
        "items": items,
    }))
}

/// What a person asks for, checked.
fn asked(b: &JsonBody) -> ApiResult<Plan> {
    const KEYS: [&str; 8] = ["on", "once", "days", "minute", "pct", "back_pct", "heat", "heat_to_dc"];
    let mut f = Fields::default();
    for k in b.0.keys().filter(|k| !KEYS.contains(&k.as_str())) {
        f.add(k, "There is no such field.");
    }
    let mut whole = |k: &str, least: u64, most: u64, or: Option<u64>| match b.0.get(k) {
        None if or.is_some() => or.unwrap_or(least),
        v => v.and_then(Value::as_u64).filter(|n| (least..=most).contains(n)).unwrap_or_else(|| {
            f.add(k, &format!("Must be a whole number from {least} to {most}."));
            least
        }),
    };
    let days = whole("days", 0, u64::from(EVERY_DAY), Some(u64::from(EVERY_DAY))) as u8;
    let minute = whole("minute", 0, 1439, None) as u16;
    let pct = whole("pct", LEAST_PCT, 100, None) as u8;
    let back_pct = whole("back_pct", LEAST_PCT, 100, None) as u8;
    let heat_to = whole("heat_to_dc", HEAT_LEAST_DC, HEAT_MOST_DC, Some(u64::from(HEAT_USUAL_DC))) as u16;
    let mut flag = |k: &str, or: bool| match b.0.get(k) {
        None => or,
        v => v.and_then(Value::as_bool).unwrap_or_else(|| {
            f.add(k, "Must be true or false.");
            or
        }),
    };
    let (on, once, heat) = (flag("on", true), flag("once", false), flag("heat", false));
    f.bad_input()?;
    let mut f = Fields::default();
    if days == 0 && !once {
        f.add("days", "Pick at least one day.");
    }
    if back_pct >= pct {
        f.add("back_pct", "Must be lower than what it charges to.");
    }
    f.invalid()?;
    Ok(Plan { on, once, days, minute, pct, back_pct, heat, heat_to_dc: Some(heat_to), ..Plan::default() })
}

fn days_said(p: &Plan) -> String {
    const NAMES: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    match p.days {
        _ if p.once => "once".into(),
        EVERY_DAY => "every day".into(),
        d => (0..7).filter(|i| d & (1 << i) != 0).map(|i| NAMES[i]).collect::<Vec<_>>().join(", "),
    }
}

/// A change of the car's plans by a person, from its rights to the audit log; then the plans are looked at.
async fn changing<R: Send + 'static>(
    app: &AppState,
    v: &Viewer,
    car: CarId,
    heat: bool,
    f: impl FnOnce(&mut Plans, &str, bool, u64) -> ApiResult<(R, String)> + Send + 'static,
) -> ApiResult<R> {
    let _one = app.control_ready.one.lock().await;
    let who = v.clone();
    let done = app
        .blocking_writes(move |app| {
            settings::unchanged(app, &who)?;
            let role = Role::of(app, &who, car)?;
            let e = app.service::<Engine>()?;
            let (s, now) = (settings::load(&e)?, app.now());
            let me = Person::of(app, who.id()).ok_or_else(ApiError::not_signed_in)?;
            if !may_plan(&s, role.word, &me, car, now) {
                return Err(ApiError::not_allowed().with("reason", "group_not_granted"));
            }
            if heat && !may_heat(&s, role.word, &me, car, now) {
                return Err(ApiError::not_allowed().with("reason", "heat_not_granted"));
            }
            let mut all = load(&e)?;
            let (r, said) = f(&mut all, &ids::car(car), role.word == "admin", now)?;
            save(&e, &all)?;
            let said = format!("{}: {said}", app.car_name(car));
            who.record(app, "car-control-ready-changed", Some(&target("car", Some(car), "")), &said)?;
            Ok(r)
        })
        .await?;
    app.control_ready.next_ms.store(0, Ordering::SeqCst);
    Ok(done)
}

async fn create(
    State(app): State<AppState>,
    v: Viewer,
    CarParam(car): CarParam,
    body: JsonBody,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let (new, account) = (asked(&body)?, v.id());
    let id = changing(&app, &v, car, new.heat, move |all, slug, _, now| {
        let plans = all.cars.entry(slug.to_string()).or_default();
        if plans.iter().filter(|p| !p.gone).count() >= MOST {
            let said = format!("A car has at most {MOST} of these. Remove one first.");
            return Err(ApiError::conflict("too_many", said));
        }
        all.last_id += 1;
        let p = Plan { id: all.last_id, account, at_ms: now, ..new };
        let said = format!("added \"{}\", {}.", p.named(), days_said(&p));
        plans.push(p);
        Ok((all.last_id, said))
    })
    .await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id.to_string() }))))
}

/// The plan of the path, for who may change it.
fn plan_of<'a>(all: &'a mut Plans, slug: &str, id: &str, admin: bool, account: u64) -> ApiResult<&'a mut Plan> {
    let id = ids::number(id);
    let mut plans = all.cars.get_mut(slug).into_iter().flatten();
    let p = plans.find(|p| Some(p.id) == id && !p.gone).ok_or_else(|| ApiError::not_found("not_found"))?;
    if !admin && p.account != account {
        return Err(ApiError::not_allowed().with("reason", "not_yours"));
    }
    Ok(p)
}

async fn change(
    State(app): State<AppState>,
    v: Viewer,
    CarParam(car): CarParam,
    Path((_, id)): Path<(String, String)>,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    let (to, account) = (asked(&body)?, v.id());
    changing(&app, &v, car, to.heat, move |all, slug, admin, now| {
        let p = plan_of(all, slug, &id, admin, account)?;
        let was = p.named();
        let new = Plan { id: p.id, account: p.account, at_ms: now, run: p.run.take(), last: p.last.take(), ..to };
        let same = |a: &Plan, b: &Plan| {
            let of = |p: &Plan| (p.on, p.once, p.days, p.minute, p.pct, p.back_pct, p.heat, p.heat_to());
            of(a) == of(b)
        };
        let changed = !same(p, &new);
        *p = new;
        if changed {
            p.stop(now);
        }
        let how = if p.on { days_said(p) } else { "off".into() };
        Ok((Json(json!({ "id": p.id.to_string() })), format!("changed \"{was}\" to \"{}\", {how}.", p.named())))
    })
    .await
}

async fn remove(
    State(app): State<AppState>,
    v: Viewer,
    CarParam(car): CarParam,
    Path((_, id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let account = v.id();
    changing(&app, &v, car, false, move |all, slug, admin, now| {
        let p = plan_of(all, slug, &id, admin, account)?;
        // (it goes once its limit is put back)
        p.stop(now);
        (p.gone, p.on) = (true, false);
        Ok((Json(json!({ "id": id, "removed": true })), format!("removed \"{}\".", p.named())))
    })
    .await
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const HOUR: u64 = 60 * MIN;
    /// 2027-01-04, a Monday, 00:00 UTC.
    const MON: u64 = 1_799_020_800_000;
    const SEVEN: u64 = MON + 7 * HOUR;

    fn plan() -> Plan {
        Plan { id: 1, on: true, days: EVERY_DAY, minute: 420, pct: 90, back_pct: 80, account: 1, ..Plan::default() }
    }

    /// Plugged in and at its everyday limit since long ago.
    fn car() -> Car {
        Car {
            soc: Some(80.0),
            plugged: Some((true, 0)),
            charging: Some((false, 0)),
            limit: Some((80, 0)),
            // (a cold battery, read all the time)
            temp: Some((5.0, u64::MAX)),
            ..Car::default()
        }
    }

    fn go(p: &mut Plan, c: &Car, now: u64) -> Option<What> {
        step(p, c, HOUR, None, tz::Tz::UTC, now)
    }

    fn ok(p: &mut Plan, what: What, now: u64) {
        p.run.as_mut().unwrap().told(what, Ok(()), now);
    }

    /// A plan whose limit was raised in time, and the car that charges since.
    fn raised() -> (Plan, Car) {
        let (mut p, mut c) = (plan(), car());
        assert_eq!(go(&mut p, &c, SEVEN - HOUR), Some(What::Raise));
        ok(&mut p, What::Raise, SEVEN - HOUR);
        (c.limit, c.charging) = (Some((90, SEVEN - HOUR)), Some((true, SEVEN - HOUR + MIN)));
        (p, c)
    }

    #[test]
    fn it_stays_at_the_everyday_limit_until_it_has_to_start() {
        assert_eq!(days_said(&Plan { days: 0b10, ..plan() }), "Mon");
        assert_eq!(tz::date_str(MON, tz::Tz::UTC), "2027-01-04");
        let (mut p, c) = (plan(), car());
        assert_eq!(go(&mut p, &c, SEVEN - HOUR - 1), None);
        assert_eq!(p.run, None);
        assert_eq!(go(&mut p, &c, SEVEN - HOUR), Some(What::Raise));
        // the lead: a tenth more than it takes and ten minutes, and never without end
        assert_eq!(lead_ms(100.0, false), 120 * MIN);
        assert_eq!(lead_ms(0.0, true), 10 * MIN);
        assert_eq!(lead_ms(100.0, true), 150 * MIN);
        assert_eq!(lead_ms(1e9, false), LEAD_MOST_MS);
        // on another day it waits
        let mut p = Plan { days: 0b100, ..plan() };
        assert_eq!(go(&mut p, &c, SEVEN - HOUR), None);
        assert_eq!(go(&mut p, &c, SEVEN + 23 * HOUR), Some(What::Raise));
    }

    #[test]
    fn at_its_time_it_is_full_and_the_everyday_limit_comes_back() {
        let (mut p, mut c) = raised();
        c.soc = Some(89.4);
        assert_eq!(go(&mut p, &c, SEVEN - 5 * MIN), None, "there early: the limit stays until the time");
        assert_eq!(go(&mut p, &c, SEVEN), Some(What::Lower));
        ok(&mut p, What::Lower, SEVEN);
        assert_eq!(go(&mut p, &c, SEVEN + MIN), None);
        assert_eq!((&p.run, p.last.as_ref().unwrap().end), (&None, End::Ready));
        // and the next day again
        c.soc = Some(70.0);
        assert_eq!(go(&mut p, &c, SEVEN + 2 * MIN), None);
        assert_eq!(go(&mut p, &c, SEVEN + 23 * HOUR), Some(What::Raise));
    }

    #[test]
    fn once_is_once() {
        let (mut p, mut c) = raised();
        (p.once, c.soc) = (true, Some(90.0));
        assert_eq!(go(&mut p, &c, SEVEN), Some(What::Lower), "turned off, and the limit still goes back");
        assert!(!p.on);
        ok(&mut p, What::Lower, SEVEN);
        assert_eq!(go(&mut p, &c, SEVEN + 23 * HOUR), None);
        assert_eq!(p.run, None);
    }

    #[test]
    fn one_that_is_unplugged_early_gets_its_limit_back_once_it_is_parked() {
        let (mut p, mut c) = raised();
        (c.soc, c.plugged, c.moving) = (Some(86.0), Some((false, SEVEN - 20 * MIN)), true);
        assert_eq!(go(&mut p, &c, SEVEN - 20 * MIN), None, "not while it drives");
        assert_eq!(p.run.as_ref().unwrap().ended.unwrap().0, End::Left);
        c.moving = false;
        assert_eq!(go(&mut p, &c, SEVEN - 5 * MIN), Some(What::Lower));
        ok(&mut p, What::Lower, SEVEN - 5 * MIN);
        // (the same morning does not begin again, plugged in or not)
        c.plugged = Some((true, SEVEN - 4 * MIN));
        for t in [SEVEN - 3 * MIN, SEVEN - 1, SEVEN, SEVEN + MIN] {
            assert_eq!(go(&mut p, &c, t), None);
        }
        assert_eq!(p.last.unwrap().end, End::Left);
    }

    #[test]
    fn a_limit_somebody_set_is_left_alone() {
        let (mut p, mut c) = raised();
        // (what was read before the car had it says nothing)
        c.limit = Some((85, SEVEN - HOUR + SETTLED_MS));
        assert_eq!(go(&mut p, &c, SEVEN - 50 * MIN), None);
        assert_eq!(p.run.as_ref().unwrap().ended, None);
        c.limit = Some((100, SEVEN - 40 * MIN));
        assert_eq!(go(&mut p, &c, SEVEN - 40 * MIN), None);
        assert_eq!((&p.run, p.last.as_ref().unwrap().end), (&None, End::Changed));
        // down too: the everyday limit set by hand is a no for today
        let (mut p, mut c) = raised();
        c.limit = Some((80, SEVEN - 40 * MIN));
        assert_eq!(go(&mut p, &c, SEVEN - 40 * MIN), None);
        assert_eq!((&p.run, p.last.as_ref().unwrap().end), (&None, End::Changed));
        // also between its end and the everyday limit
        let (mut p, mut c) = raised();
        c.soc = Some(90.0);
        assert_eq!(go(&mut p, &c, SEVEN), Some(What::Lower));
        p.run.as_mut().unwrap().told(What::Lower, Err(("pi_offline", false)), SEVEN);
        c.limit = Some((70, SEVEN + MIN));
        assert_eq!(go(&mut p, &c, SEVEN + 10 * MIN), None);
        assert_eq!(p.run, None);
    }

    #[test]
    fn a_car_that_does_not_go_on_by_itself_is_told_to() {
        let (mut p, mut c) = raised();
        let at = SEVEN - HOUR;
        c.charging = Some((false, at + MIN));
        assert_eq!(go(&mut p, &c, at + MIN), None);
        assert_eq!(go(&mut p, &c, at + START_AFTER_MS), Some(What::Start));
        // a reading of before the limit was raised says nothing
        c.charging = Some((false, at - MIN));
        assert_eq!(go(&mut p, &c, at + START_AFTER_MS), None);
        p.run.as_mut().unwrap().starts = STARTS;
        c.charging = Some((false, at + MIN));
        assert_eq!(go(&mut p, &c, at + START_AFTER_MS), None);
    }

    #[test]
    fn what_stands_in_the_way_is_tried_again_and_said() {
        let (mut p, mut c) = (plan(), car());
        c.plugged = Some((false, 0));
        assert_eq!(go(&mut p, &c, SEVEN - HOUR), None);
        assert_eq!(p.run.as_ref().unwrap().why.as_deref(), Some("not_plugged_in"));
        c.plugged = Some((true, SEVEN - 40 * MIN));
        assert_eq!(go(&mut p, &c, SEVEN - 40 * MIN), Some(What::Raise));
        p.run.as_mut().unwrap().held(What::Raise, "pi_offline", SEVEN - 40 * MIN);
        assert_eq!(go(&mut p, &c, SEVEN - 40 * MIN + 1), None);
        assert_eq!(go(&mut p, &c, SEVEN - 39 * MIN), Some(What::Raise));
        p.run.as_mut().unwrap().held(What::Raise, "pi_offline", SEVEN - 39 * MIN);
        // never sent: nothing to put back
        assert_eq!(go(&mut p, &c, SEVEN), None);
        let l = p.last.clone().unwrap();
        assert_eq!((l.end, l.why.as_deref(), &p.run), (End::Missed, Some("pi_offline"), &None));
        let said = "Red was not charged to 90% by 07:00: its Sentry USB was offline. It was at 80%.";
        assert_eq!(missed_said("Red", &p, &l), said);
        // one that may have happened is put back
        let (mut p, c) = (plan(), car());
        assert_eq!(go(&mut p, &c, SEVEN - HOUR), Some(What::Raise));
        p.run.as_mut().unwrap().told(What::Raise, Err(("unknown", true)), SEVEN - 5 * MIN);
        assert_eq!(go(&mut p, &c, SEVEN), Some(What::Lower));
    }

    #[test]
    fn a_late_one_goes_on_for_a_while() {
        let (mut p, mut c) = raised();
        c.soc = Some(85.0);
        assert_eq!(go(&mut p, &c, SEVEN + HOUR), None);
        c.soc = Some(90.0);
        assert_eq!(go(&mut p, &c, SEVEN + 2 * HOUR), Some(What::Lower));
        assert_eq!(p.run.unwrap().ended.unwrap().0, End::Late);
        let (mut p, mut c) = raised();
        c.soc = Some(85.0);
        assert_eq!(go(&mut p, &c, SEVEN + LATE_MS), Some(What::Lower));
        assert_eq!(p.run.unwrap().ended.unwrap().0, End::Short);
    }

    #[test]
    fn one_that_is_full_enough_sends_nothing() {
        let (mut p, mut c) = (plan(), car());
        c.soc = Some(95.0);
        assert_eq!(go(&mut p, &c, SEVEN - 10 * MIN), None);
        assert_eq!(go(&mut p, &c, SEVEN), None);
        assert_eq!((&p.run, p.last.unwrap().end), (&None, End::Ready));
    }

    #[test]
    fn a_plan_changed_or_removed_meanwhile_puts_the_limit_back_first() {
        let (mut p, c) = raised();
        p.minute = 12 * 60;
        p.stop(SEVEN - 30 * MIN);
        assert_eq!(go(&mut p, &c, SEVEN - 30 * MIN), Some(What::Lower));
        ok(&mut p, What::Lower, SEVEN - 30 * MIN);
        assert_eq!(go(&mut p, &c, SEVEN - 29 * MIN), None);
        assert_eq!((&p.run, &p.last), (&None, &None));
        assert_eq!(go(&mut p, &c, MON + 11 * HOUR), Some(What::Raise));
        // changed to one that has to run now: it goes on, without a way back and forth
        let (mut p, c) = raised();
        (p.pct, p.minute) = (100, 430);
        p.stop(SEVEN - 30 * MIN);
        assert_eq!(go(&mut p, &c, SEVEN - 30 * MIN), Some(What::Raise));
        let r = p.run.unwrap();
        assert_eq!((r.pct, r.touched, r.ended), (100, true, None));
    }

    #[test]
    fn the_battery_is_warm_by_the_time_and_its_heating_goes_off_again() {
        let (mut p, mut c) = (Plan { heat: true, ..plan() }, car());
        assert_eq!(p.named(), "Ready by 07:00 at 90% and warm");
        // the charge starts first, the heating 45 minutes before
        assert_eq!(go(&mut p, &c, SEVEN - HOUR), Some(What::Raise));
        ok(&mut p, What::Raise, SEVEN - HOUR);
        c.charging = Some((true, SEVEN - HOUR + MIN));
        assert_eq!(go(&mut p, &c, SEVEN - 46 * MIN), None);
        assert_eq!(go(&mut p, &c, SEVEN - HEAT_MS), Some(What::HeatOn));
        ok(&mut p, What::HeatOn, SEVEN - HEAT_MS);
        assert_eq!(go(&mut p, &c, SEVEN - 10 * MIN), None);
        // at the time it goes off, also while the charge is late
        assert_eq!(go(&mut p, &c, SEVEN), Some(What::HeatOff));
        ok(&mut p, What::HeatOff, SEVEN);
        assert_eq!(go(&mut p, &c, SEVEN + MIN), None);
        c.soc = Some(90.0);
        assert_eq!(go(&mut p, &c, SEVEN + 5 * MIN), Some(What::Lower));
        ok(&mut p, What::Lower, SEVEN + 5 * MIN);
        assert_eq!(go(&mut p, &c, SEVEN + 6 * MIN), None);
        assert_eq!((&p.run, p.last.as_ref().unwrap().end), (&None, End::Ready));

        // a quick charge does not start earlier than it has to for the heating
        let (mut p, c) = (Plan { heat: true, ..plan() }, car());
        assert_eq!(step(&mut p, &c, 20 * MIN, None, tz::Tz::UTC, SEVEN - HEAT_MS), Some(What::HeatOn));
        ok(&mut p, What::HeatOn, SEVEN - HEAT_MS);
        assert_eq!(step(&mut p, &c, 20 * MIN, None, tz::Tz::UTC, SEVEN - 21 * MIN), None);
        assert_eq!(step(&mut p, &c, 20 * MIN, None, tz::Tz::UTC, SEVEN - 20 * MIN), Some(What::Raise));

        // full enough already: only the heating
        let (mut p, mut c) = (Plan { heat: true, ..plan() }, car());
        c.soc = Some(95.0);
        assert_eq!(go(&mut p, &c, SEVEN - HOUR), None);
        assert_eq!(go(&mut p, &c, SEVEN - HEAT_MS), Some(What::HeatOn));
    }

    #[test]
    fn the_heating_goes_off_once_the_battery_is_as_warm_as_asked_for() {
        let on = |to: Option<u16>| {
            let (mut p, c) = (Plan { heat: true, heat_to_dc: to, ..plan() }, car());
            assert_eq!(go(&mut p, &c, SEVEN - HEAT_MS), Some(What::Raise));
            ok(&mut p, What::Raise, SEVEN - HEAT_MS);
            assert_eq!(go(&mut p, &c, SEVEN - HEAT_MS), Some(What::HeatOn));
            ok(&mut p, What::HeatOn, SEVEN - HEAT_MS);
            (p, c)
        };
        for (to, below, there) in [(Some(300), 29.9, 30.0), (None, 24.9, 25.0)] {
            let (mut p, mut c) = on(to);
            c.temp = Some((below, SEVEN - 20 * MIN));
            assert_eq!(go(&mut p, &c, SEVEN - 20 * MIN), None);
            c.temp = Some((there, SEVEN - 19 * MIN));
            assert_eq!(go(&mut p, &c, SEVEN - 19 * MIN), Some(What::HeatOff));
            // held there: on again 5 °F below, not before, and never by an old reading
            ok(&mut p, What::HeatOff, SEVEN - 19 * MIN);
            c.temp = Some((there - 2.7, SEVEN - 17 * MIN));
            assert_eq!(go(&mut p, &c, SEVEN - 17 * MIN), None);
            assert!(p.run.as_ref().unwrap().heat.warm);
            c.temp = Some((there - 2.8, SEVEN - 26 * MIN));
            assert_eq!(go(&mut p, &c, SEVEN - 15 * MIN), None);
            c.temp = Some((there - 2.8, SEVEN - 15 * MIN));
            assert_eq!(go(&mut p, &c, SEVEN - 15 * MIN), Some(What::HeatOn));
            ok(&mut p, What::HeatOn, SEVEN - 15 * MIN);
            c.temp = Some((there, SEVEN - 8 * MIN));
            assert_eq!(go(&mut p, &c, SEVEN - 8 * MIN), Some(What::HeatOff));
            ok(&mut p, What::HeatOff, SEVEN - 8 * MIN);
            // not for the last minutes
            c.temp = Some((there - 5.0, SEVEN - 5 * MIN));
            assert_eq!(go(&mut p, &c, SEVEN - 5 * MIN), None);
        }
        // warm already: it never comes on; an old reading does not count as one
        for (age, what) in [(MIN, None), (BLIND_MS + 1, Some(What::HeatOn))] {
            let (mut p, mut c) = (Plan { heat: true, ..plan() }, car());
            (c.soc, c.temp) = (Some(95.0), Some((26.0, SEVEN - HEAT_MS - age)));
            assert_eq!(go(&mut p, &c, SEVEN - HEAT_MS), what);
        }
        // not without knowing how warm it is: off after ten minutes, also when the readings stop later
        let (mut p, mut c) = on(None);
        c.temp = None;
        assert_eq!(go(&mut p, &c, SEVEN - HEAT_MS + BLIND_MS - 1), None);
        assert_eq!(go(&mut p, &c, SEVEN - HEAT_MS + BLIND_MS), Some(What::HeatOff));
        let (mut p, mut c) = on(None);
        c.temp = Some((15.0, SEVEN - 30 * MIN));
        assert_eq!(go(&mut p, &c, SEVEN - 20 * MIN), None);
        assert_eq!(go(&mut p, &c, SEVEN - 20 * MIN + 1), Some(What::HeatOff));
        assert!(p.run.unwrap().heat.blind);
        // turned off by the person while it heats: off at once, and the charge goes on
        let (mut p, c) = on(None);
        p.heat = false;
        p.stop(SEVEN - 30 * MIN);
        assert_eq!(go(&mut p, &c, SEVEN - 30 * MIN), Some(What::Raise));
        ok(&mut p, What::Raise, SEVEN - 30 * MIN);
        assert_eq!(go(&mut p, &c, SEVEN - 30 * MIN), Some(What::HeatOff));
    }

    #[test]
    fn unplugged_it_all_ends_and_stays_ended() {
        // while it heats, holds the temperature, or only heats as the car is full enough; plugged in again soon after
        for (soc, holds) in [(80.0, false), (80.0, true), (95.0, false), (95.0, true)] {
            let (mut p, mut c) = (Plan { heat: true, ..plan() }, car());
            c.soc = Some(soc);
            let mut t = SEVEN - HEAT_MS;
            if soc < 90.0 {
                assert_eq!(go(&mut p, &c, t), Some(What::Raise));
                ok(&mut p, What::Raise, t);
            }
            assert_eq!(go(&mut p, &c, t), Some(What::HeatOn));
            ok(&mut p, What::HeatOn, t);
            if holds {
                t += 10 * MIN;
                c.temp = Some((25.0, t));
                assert_eq!(go(&mut p, &c, t), Some(What::HeatOff));
                ok(&mut p, What::HeatOff, t);
            }
            t += MIN;
            (c.plugged, c.temp) = (Some((false, t)), Some((5.0, u64::MAX)));
            let mut sent = Vec::new();
            for n in 0..30 {
                if let Some(w) = go(&mut p, &c, t + n * MIN) {
                    ok(&mut p, w, t + n * MIN);
                    sent.push(w);
                }
                if n == 3 {
                    c.plugged = Some((true, t + n * MIN));
                }
            }
            let lower = (soc < 90.0).then_some(What::Lower);
            let off = (!holds).then_some(What::HeatOff);
            assert_eq!(sent, lower.into_iter().chain(off).collect::<Vec<_>>(), "{soc} {holds}");
            assert_eq!(p.run, None);
        }
        // not raised yet, as the charge is a quick one: the same
        let (mut p, mut c) = (Plan { heat: true, ..plan() }, car());
        let quick = |p: &mut Plan, c: &Car, now| step(p, c, 20 * MIN, None, tz::Tz::UTC, now);
        assert_eq!(quick(&mut p, &c, SEVEN - HEAT_MS), Some(What::HeatOn));
        ok(&mut p, What::HeatOn, SEVEN - HEAT_MS);
        // driven off before it could be sent, which failed often: at once when it is parked
        (c.plugged, c.moving) = (Some((false, SEVEN - 40 * MIN)), true);
        p.run.as_mut().unwrap().heat.next_ms = SEVEN + HOUR;
        assert_eq!(quick(&mut p, &c, SEVEN - 40 * MIN), None);
        c.moving = false;
        assert_eq!(quick(&mut p, &c, SEVEN - 30 * MIN), Some(What::HeatOff));
        ok(&mut p, What::HeatOff, SEVEN - 30 * MIN);
        c.plugged = Some((true, SEVEN - 25 * MIN));
        assert_eq!(quick(&mut p, &c, SEVEN - 15 * MIN), None);
        assert_eq!((&p.run, p.last.unwrap().end), (&None, End::Left));
    }

    #[test]
    fn a_heating_that_fails_or_a_car_that_leaves() {
        // a car that can't do it is asked a few times, and charges all the same
        let (mut p, c) = (Plan { heat: true, ..plan() }, car());
        assert_eq!(go(&mut p, &c, SEVEN - HEAT_MS), Some(What::Raise));
        ok(&mut p, What::Raise, SEVEN - HEAT_MS);
        let (mut asked, mut t) = (0, SEVEN - HEAT_MS);
        while t < SEVEN {
            if let Some(w) = go(&mut p, &c, t) {
                assert_eq!(w, What::HeatOn);
                p.run.as_mut().unwrap().told(w, Err(("car_refused", false)), t);
                asked += 1;
            }
            t += MIN;
        }
        let r = p.run.as_ref().unwrap();
        assert_eq!((asked, r.heat.why.as_deref(), &r.why, r.ended), (HEAT_TRIES, Some("car_refused"), &None, None));
        // unplugged and driven off: off once it is parked, also when nobody knows whether it came on
        let (mut p, mut c) = (Plan { heat: true, ..plan() }, car());
        assert_eq!(go(&mut p, &c, SEVEN - HEAT_MS), Some(What::Raise));
        ok(&mut p, What::Raise, SEVEN - HEAT_MS);
        assert_eq!(go(&mut p, &c, SEVEN - 40 * MIN), Some(What::HeatOn));
        p.run.as_mut().unwrap().told(What::HeatOn, Err(("unknown", true)), SEVEN - 39 * MIN);
        (c.plugged, c.moving) = (Some((false, SEVEN - 20 * MIN)), true);
        assert_eq!(go(&mut p, &c, SEVEN - 20 * MIN), None);
        c.moving = false;
        assert_eq!(go(&mut p, &c, SEVEN - 5 * MIN), Some(What::Lower));
        ok(&mut p, What::Lower, SEVEN - 5 * MIN);
        assert_eq!(go(&mut p, &c, SEVEN - 5 * MIN), Some(What::HeatOff));
        ok(&mut p, What::HeatOff, SEVEN - 5 * MIN);
        assert_eq!(go(&mut p, &c, SEVEN - 4 * MIN), None);
        assert_eq!(p.run, None);
        // tried ever more seldom once the time is over
        assert_eq!([1, 5, 6, 9, 99].map(|n| again_ms(n, true) / MIN), [1, 5, 10, 60, 60]);
        assert_eq!(again_ms(99, false), 5 * MIN);
    }

    #[test]
    fn two_plans_of_a_car_do_not_undo_each_other() {
        // the other one still needs the raised limit: it puts it back
        let (mut p, mut c) = raised();
        c.soc = Some(90.0);
        c.limit = Some((100, SEVEN - 10 * MIN));
        assert_eq!(step(&mut p, &c, HOUR, Some(100), tz::Tz::UTC, SEVEN), None);
        assert_eq!((&p.run, p.last.as_ref().unwrap().end), (&None, End::Ready));
        // one that starts while the other holds a higher limit does not lower it
        let (mut p, c) = (plan(), car());
        assert_eq!(step(&mut p, &c, HOUR, Some(100), tz::Tz::UTC, SEVEN - HOUR), None);
        let r = p.run.unwrap();
        assert_eq!((r.raised_ms, r.touched), (Some(SEVEN - HOUR), false));
    }

    #[test]
    fn what_a_person_asks_for_is_checked() {
        let of = |v: Value| asked(&JsonBody(v.as_object().unwrap().clone()));
        let p = of(json!({ "minute": 420, "pct": 90, "back_pct": 80 })).unwrap();
        assert_eq!((p.on, p.once, p.days), (true, false, EVERY_DAY));
        for (status, v) in [
            (400, json!({ "minute": 1440, "pct": 90, "back_pct": 80 })),
            (400, json!({ "minute": 420, "pct": 40, "back_pct": 80 })),
            (400, json!({ "minute": 420, "pct": 90.5, "back_pct": 80 })),
            (400, json!({ "minute": 420, "pct": 90, "back_pct": 80, "other": 1 })),
            (400, json!({ "minute": 420, "pct": 90, "back_pct": 80, "on": 1 })),
            (400, json!({ "minute": 420, "pct": 90, "back_pct": 80, "heat_to_dc": 490 })),
            (422, json!({ "minute": 420, "pct": 80, "back_pct": 80 })),
            (422, json!({ "minute": 420, "pct": 90, "back_pct": 80, "days": 0 })),
        ] {
            assert_eq!(of(v.clone()).unwrap_err().status, status, "{v}");
        }
        assert!(of(json!({ "minute": 420, "pct": 90, "back_pct": 80, "days": 0, "once": true })).is_ok());
    }
}
