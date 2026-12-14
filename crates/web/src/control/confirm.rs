//! Whether a command had its effect (docs/car-control.md, H.3): what a verb sets ([`target`]), which CAN signals of the
//! car show it ([`Shown`]), and what a frame, or the Pi's own `after`, says of it ([`look`]).
//!
//! The CAN frames come from another device than the Pi (the CAN Bridge), so one that came after the command was sent and
//! shows the target is evidence of its own: `confirmed`. The Pi's own word is never called that.
//!
//! The signals and their values are those of `Model3CAN.dbc`. A verb the car's frames can't prove has none, whatever the
//! registry lists for it: `door-open`, `door-close` and `homelink` (`VCLEFT_*DoorState` and `UI_a040_HomelinkTransmit`
//! are in messages whose layout on today's cars is not known, 0x122 and 0x123 in `override.dbc`, and the base has no
//! `VCRIGHT_*DoorState`), `lock` (the latches of `VCLEFT_*LatchStatus` say a door is shut, not locked),
//! `speed-limit-activate` and `-deactivate` (`UI_limitMode` has no value for Speed Limit Mode).

use super::store::{Before, Confirm, Row};
use crate::AppState;
use engine::Engine;
use engine::query::signals::{AC_AMPS, LastKey, LastValues, Recorded};
use model::CarId;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// The watch for a frame after `done`.
pub const WINDOW_MS: u64 = 20_000;
/// How long the Pi's list may take to show an edit, and a status to say that the warm-up stopped.
const LIST_WINDOW_MS: u64 = 30 * 60_000;
const STOP_WINDOW_MS: u64 = 150_000;
/// A frame that comes late (kept by the sender while it had no connection) tells nothing when it is of this long
/// before the command.
const LATE_FRAME_MS: i64 = 2000;
/// The car's charging limit counts this long (E.3).
const AMPS_MS: u64 = 10 * 60_000;
/// A signal's value before the command counts for "already" when it is at most this old.
pub const BASELINE_MS: u64 = 10_000;

/// Every signal looked at: for [`Shown`], the Park gate and the charging limit.
pub const SIGNALS: &[&str] = &[
    "DI_gear",
    "DI_driveBlocked",
    "VCFRONT_frunkLatchStatus",
    "VCRIGHT_trunkLatchStatus",
    "CP_chargeDoorOpen",
    "CP_latchState",
    "CP_hvChargeStatus",
    "CP_acChargeCurrentLimit",
    "BMS_uiChargeStatus",
    "UI_chargeTerminationPct",
    "UI_acChargeCurrentLimit",
    "UI_hvacReqUserPowerState",
    "UI_hvacReqTempSetpointLeft",
    "UI_hvacReqTempSetpointRight",
    "UI_hvacReqManualDefogState",
    "UI_batteryPreconditioningRequest",
    "UI_frontLeftSeatHeatReq",
    "UI_frontRightSeatHeatReq",
    "UI_rearLeftSeatHeatReq",
    "UI_rearCenterSeatHeatReq",
    "UI_rearRightSeatHeatReq",
    "UI_hvacReqKeepClimateOn",
    "UIsentryMode284",
    "VCFRONT_hornOn",
    "VCFRONT_hazardLightRequest",
    "UI_accessoryPowerRequest",
    "UI_speedLimit",
    "UIvaletMode284",
    "UI_PINToDriveEnabled",
];

/// The signals of the car's build that say what it is fitted with ([`last_known`]).
const FITTED: [&str; 2] = ["GTW_homelinkType", "GTW_rearSeatHeaters"];
/// The signals [`state_of`] reads.
const STATE: [&str; 18] = [
    "VCFRONT_frunkLatchStatus",
    "VCRIGHT_trunkLatchStatus",
    "CP_chargeDoorOpen",
    "CP_latchState",
    "BMS_uiChargeStatus",
    "UI_chargeTerminationPct",
    "UI_acChargeCurrentLimit",
    "UI_hvacReqUserPowerState",
    "UI_hvacReqTempSetpointLeft",
    "UI_hvacReqTempSetpointRight",
    "UI_hvacReqManualDefogState",
    "UI_batteryPreconditioningRequest",
    "UI_hvacReqKeepClimateOn",
    "UIsentryMode284",
    "UIvaletMode284",
    "UI_PINToDriveEnabled",
    "UI_accessoryPowerRequest",
    "UI_speedLimit",
];
/// A `UI_speedLimit` outside this is no limit the car can be set to, but "none" (kph; about 50 to 120 mph).
const LIMIT_KPH: std::ops::RangeInclusive<f64> = 80.0..=195.0;
const KPH_PER_MPH: f64 = 1.609_344;

/// What a signal must be.
#[derive(Debug, Clone, PartialEq)]
pub enum Want {
    /// One of these (a list of the DBC's values).
    Of(&'static [i64]),
    /// This, give or take the second.
    Near(f64, f64),
}

impl Want {
    pub fn is(&self, v: f64) -> bool {
        match self {
            Want::Of(list) => list.iter().any(|w| (*w as f64 - v).abs() < 1e-6),
            Want::Near(w, by) => (w - v).abs() <= *by,
        }
    }
}

/// The signals that show a command's effect.
#[derive(Debug, Clone, PartialEq)]
pub enum Shown {
    /// The first of them that came decides.
    First(Vec<(&'static str, Want)>),
    /// Every one of them.
    All(Vec<(&'static str, Want)>),
}

impl Shown {
    pub fn signals(&self) -> impl Iterator<Item = &'static str> + '_ {
        let (Shown::First(l) | Shown::All(l)) = self;
        l.iter().map(|(s, _)| *s)
    }

    /// What the car's frames say: `of` gives a signal's value and when it came, for those that count. `None`: nothing
    /// yet; else whether it is the target, and when the frame that decided came.
    pub fn says(&self, of: impl Fn(&str) -> Option<(f64, u64)>) -> Option<(bool, u64)> {
        match self {
            Shown::First(l) => l.iter().find_map(|(s, w)| of(s).map(|(v, at)| (w.is(v), at))),
            Shown::All(l) => {
                let all: Option<Vec<(bool, u64)>> = l.iter().map(|(s, w)| of(s).map(|(v, at)| (w.is(v), at))).collect();
                let all = all?;
                Some((all.iter().all(|a| a.0), all.iter().map(|a| a.1).max()?))
            }
        }
    }
}

fn str_of<'a>(args: &'a Map<String, Value>, k: &str) -> Option<&'a str> {
    args.get(k).and_then(Value::as_str)
}

fn on(args: &Map<String, Value>) -> Option<bool> {
    args.get("on").and_then(Value::as_bool)
}

fn num(args: &Map<String, Value>, k: &str) -> Option<f64> {
    args.get(k).and_then(Value::as_f64)
}

fn bit(b: bool) -> Want {
    Want::Of(if b { &[1] } else { &[0] })
}

/// The signals that show `verb`'s effect (`None`: the car's frames can't). `right_hand`: where the driver sits, when
/// known. `warm_up`: how the battery warm-up heats (`manual`, `climate`, `max`), when known.
pub fn shown(verb: &str, args: &Map<String, Value>, right_hand: Option<bool>, warm_up: Option<&str>) -> Option<Shown> {
    const OPEN: Want = Want::Of(&[1, 5]);
    const SHUT: Want = Want::Of(&[2]);
    const CLIMATE_ON: Want = Want::Of(&[1, 2]);
    let one = |s: &'static str, w: Want| Some(Shown::First(vec![(s, w)]));
    match verb {
        "remote-start" => one("DI_driveBlocked", Want::Of(&[0])),
        "frunk-open" => one("VCFRONT_frunkLatchStatus", OPEN),
        "trunk-open" => one("VCRIGHT_trunkLatchStatus", OPEN),
        "trunk-close" => one("VCRIGHT_trunkLatchStatus", SHUT),
        "charge-port-open" => one("CP_chargeDoorOpen", bit(true)),
        "charge-port-close" => one("CP_chargeDoorOpen", bit(false)),
        "charge-cable-unlatch" => one("CP_latchState", Want::Of(&[1])),
        "charge-start" => {
            Some(Shown::First(vec![("BMS_uiChargeStatus", Want::Of(&[3])), ("CP_hvChargeStatus", Want::Of(&[5]))]))
        }
        "charge-stop" => Some(Shown::First(vec![
            ("BMS_uiChargeStatus", Want::Of(&[0, 1, 4, 5])),
            ("CP_hvChargeStatus", Want::Of(&[0, 1, 2])),
        ])),
        "set-charge-limit" => one("UI_chargeTerminationPct", Want::Near(num(args, "pct")?, 0.5)),
        "set-charging-amps" => one("UI_acChargeCurrentLimit", Want::Near(num(args, "amps")?, 0.4)),
        "climate-on" => one("UI_hvacReqUserPowerState", CLIMATE_ON),
        // (3, 4: only cabin overheat protection)
        "climate-off" => one("UI_hvacReqUserPowerState", Want::Of(&[0, 3, 4])),
        "climate-set-temp" => {
            let near = |dc: f64| Want::Near(dc / 10.0, 0.26);
            let mut all = vec![("UI_hvacReqTempSetpointLeft", near(num(args, "driver_dc")?))];
            if right_hand == Some(true) {
                all[0].0 = "UI_hvacReqTempSetpointRight";
            }
            if let Some(p) = num(args, "passenger_dc") {
                // (which side is whose must be known)
                let other = if right_hand? { "UI_hvacReqTempSetpointLeft" } else { "UI_hvacReqTempSetpointRight" };
                all.push((other, near(p)));
            }
            Some(Shown::All(all))
        }
        "defrost-max" => one("UI_hvacReqManualDefogState", Want::Of(if on(args)? { &[2] } else { &[0, 1] })),
        "battery-precondition" => one("UI_batteryPreconditioningRequest", bit(on(args)?)),
        "warmup-test-start" => match warm_up? {
            "manual" => one("UI_batteryPreconditioningRequest", bit(true)),
            "climate" => one("UI_hvacReqUserPowerState", CLIMATE_ON),
            "max" => one("UI_hvacReqManualDefogState", Want::Of(&[2])),
            _ => None,
        },
        "seat-heater" => {
            let signal = match str_of(args, "seat")? {
                "fl" => "UI_frontLeftSeatHeatReq",
                "fr" => "UI_frontRightSeatHeatReq",
                "rl" => "UI_rearLeftSeatHeatReq",
                "rc" => "UI_rearCenterSeatHeatReq",
                "rr" => "UI_rearRightSeatHeatReq",
                _ => return None,
            };
            one(signal, Want::Near(num(args, "level")?, 0.0))
        }
        "climate-keeper" => {
            let mode: &'static [i64] = match str_of(args, "mode")? {
                "off" => &[0],
                "keep" => &[1],
                "dog" => &[2],
                "camp" => &[3],
                _ => return None,
            };
            one("UI_hvacReqKeepClimateOn", Want::Of(mode))
        }
        "sentry-on" => one("UIsentryMode284", bit(true)),
        "sentry-off" => one("UIsentryMode284", bit(false)),
        "honk" => one("VCFRONT_hornOn", bit(true)),
        // (not the driver's own button, a crash, an alarm or Autopilot)
        "flash" => one("VCFRONT_hazardLightRequest", Want::Of(&[2, 3, 4, 8])),
        "keep-accessory" => one("UI_accessoryPowerRequest", bit(on(args)?)),
        "speed-limit-set" => one("UI_speedLimit", Want::Near(num(args, "mph")? * KPH_PER_MPH, 1.0)),
        "valet-mode" => one("UIvaletMode284", bit(on(args)?)),
        "pin-to-drive" => one("UI_PINToDriveEnabled", bit(on(args)?)),
        _ => None,
    }
}

/// What a verb sets its own state keys to (D.6); empty for one with no target.
pub fn target(verb: &str, args: &Map<String, Value>) -> Map<String, Value> {
    let arg = |k: &str| args.get(k).cloned().unwrap_or(Value::Null);
    let action = str_of(args, "action");
    let set = match verb {
        "wake" => json!({ "asleep": false }),
        "lock" => json!({ "locked": true }),
        "unlock" => json!({ "locked": false }),
        "auto-secure" => json!({ "locked": true, "doors_open": 0 }),
        "frunk-open" => json!({ "frunk_open": true }),
        "trunk-open" => json!({ "trunk_open": true }),
        "trunk-close" => json!({ "trunk_open": false }),
        "tonneau" if action == Some("open") => json!({ "tonneau_open": true }),
        "tonneau" if action == Some("close") => json!({ "tonneau_open": false }),
        "charge-port-open" => json!({ "charge_port_open": true }),
        "charge-port-close" => json!({ "charge_port_open": false }),
        "charge-cable-unlatch" => json!({ "cable_latched": false }),
        "charge-start" => json!({ "charging": true }),
        "charge-stop" => json!({ "charging": false }),
        "set-charge-limit" => json!({ "limit_pct": arg("pct") }),
        "set-charging-amps" => json!({ "amps": arg("amps") }),
        "climate-on" => json!({ "hvac_on": true }),
        "climate-off" => json!({ "hvac_on": false }),
        "climate-set-temp" => json!({ "set_dc": arg("driver_dc") }),
        "defrost-max" => json!({ "defrost_on": arg("on") }),
        "battery-precondition" => json!({ "precond_on": arg("on") }),
        "auto-seat-climate" => json!({ "auto_seat": arg("on") }),
        "steering-heater" => json!({ "wheel_heat": arg("on") }),
        "bioweapon-mode" => json!({ "bioweapon": arg("on") }),
        "valet-mode" => json!({ "valet_on": arg("on") }),
        "seat-heater" => json!({ "seat_level": arg("level") }),
        "seat-cooler" => json!({ "seat_cool": arg("level") }),
        "climate-keeper" => json!({ "keeper": arg("mode") }),
        "cabin-overheat" => json!({ "cop": match (on(args), args.get("fan_only") == Some(&json!(true))) {
            (Some(true), true) => "fan_only",
            (Some(true), false) => "on",
            _ => "off",
        } }),
        "cop-temp" => json!({ "cop_level": arg("level") }),
        "windows-close" => json!({ "windows_open": false }),
        "sunroof" if action == Some("close") => json!({ "sunroof_pct": 0 }),
        "sentry-on" => json!({ "sentry_on": true }),
        "sentry-off" => json!({ "sentry_on": false }),
        "volume" if args.contains_key("abs_x10") => json!({ "volume": arg("abs_x10") }),
        "speed-limit-set" => json!({ "limit_mph": arg("mph") }),
        "speed-limit-activate" => json!({ "limit_on": true }),
        "speed-limit-deactivate" => json!({ "limit_on": false }),
        "warmup-test-start" => json!({ "warmup_state": "heating" }),
        _ => Value::Null,
    };
    let Value::Object(set) = set else { return Map::new() };
    set
}

/// Whether what the Pi read (`before`, `after`) is the verb's target. `door-open` and `door-close` have none in D.6 (a
/// door is one bit of `doors_open`): read here from that bit.
pub fn at_target(verb: &str, args: &Map<String, Value>, state: Option<&Map<String, Value>>) -> bool {
    let Some(state) = state else { return false };
    if matches!(verb, "door-open" | "door-close") {
        let bit = match str_of(args, "door") {
            Some("driver_front") => 1,
            Some("passenger_front") => 2,
            Some("driver_rear") => 4,
            Some("passenger_rear") => 8,
            _ => return false,
        };
        let open = state.get("doors_open").and_then(Value::as_u64).map(|d| d & bit != 0);
        return open == Some(verb == "door-open");
    }
    let want = target(verb, args);
    !want.is_empty() && want.iter().all(|(k, v)| !v.is_null() && state.get(k) == Some(v))
}

/// Whether a command is an edit of the Pi's list (S.3), which its list shows ([`super::service::edit_seen`]).
fn is_edit(verb: &str) -> bool {
    matches!(verb, "sched-add" | "sched-edit" | "sched-delete" | "warmup-set")
}

fn signals(row: &Row, warm_up: Option<&str>) -> Option<Shown> {
    shown(&row.verb, &row.args, row.right_hand, row.warm_up.as_deref().or(warm_up))
}

/// Whether a verb's signal shows its effect only while it happens (a horn, the hazard lights): at rest it tells
/// nothing, neither that it happened nor that it did not.
fn momentary(verb: &str) -> bool {
    matches!(verb, "honk" | "flash")
}

/// Whether the car has its wheel on the right, when it is known.
pub fn right_hand(e: &Engine, car: CarId) -> Option<bool> {
    let detail = engine::query::fleet::car(e, car).ok()?;
    serde_json::to_value(detail).ok()?.pointer("/config/right_hand_drive/value")?.as_bool()
}

/// What a command's signals are right before it is sent, and what else [`shown`] needs to know.
pub fn baseline(app: &AppState, car: CarId, row: &mut Row) {
    let Ok(e) = app.service::<Engine>() else { return };
    if row.verb == "climate-set-temp" {
        row.right_hand = right_hand(&e, car);
    }
    let Some(s) = signals(row, None) else { return };
    let now = app.now();
    row.baseline = s
        .signals()
        .filter_map(|name| {
            let w = e.live_can_watched(car, name)?;
            Some(Before { signal: name.into(), value: w.value, recv_ms: now.saturating_sub(w.age_ms) })
        })
        .collect();
}

/// A final came: whether the effect is looked for, and what is known of it already.
pub fn start(row: &mut Row) {
    if row.status != "done" {
        (row.looking, row.confirm) = (false, None);
        return;
    }
    let at_ms = row.final_ms.unwrap_or_default();
    let is = |state: &str, source: Option<&str>| {
        Some(Confirm { state: state.into(), source: source.map(Into::into), at_ms })
    };
    if is_edit(&row.verb) || row.verb == "warmup-test-stop" {
        (row.looking, row.confirm) = (true, is("waiting", None));
        return;
    }
    let shown = signals(row, None);
    let recent = |s: &str| {
        let b = row.baseline.iter().find(|b| b.signal == s)?;
        (row.sent_ms.saturating_sub(b.recv_ms) <= BASELINE_MS).then_some((b.value, b.recv_ms))
    };
    let was = shown.as_ref().and_then(|s| s.says(recent)).is_some_and(|(there, _)| there);
    if was && at_target(&row.verb, &row.args, row.before.as_ref()) {
        (row.looking, row.confirm) = (false, is("already", Some("can")));
    } else if row.code.as_deref() == Some("already") {
        (row.looking, row.confirm) = (false, is("already", Some("pi")));
    } else {
        // (the warm-up's signal depends on how it heats, which the Pi says once it does)
        row.looking = shown.is_some() || row.verb == "warmup-test-start";
        row.confirm = if at_target(&row.verb, &row.args, row.after.as_ref()) {
            is("reported", Some("pi"))
        } else if row.looking {
            is("waiting", None)
        } else {
            None
        };
    }
}

/// Whether the car's frames are looked at for a command: from when it is sent, as a horn may be silent again before the
/// Pi says it is done.
pub fn looked_at(row: &Row) -> bool {
    row.looking || (row.in_flight() && !row.waiting && signals(row, None).is_some())
}

/// Something to say of a command that is looked at.
pub struct Look {
    pub confirm: Option<Confirm>,
    /// Looked at further.
    pub looking: bool,
}

/// Looks at the car's frames, and at the Pi's last status (and when it came), for a command's effect. `None`: nothing
/// new. A frame that shows it while the command still runs is noted in the row ([`Row::can_at`]).
pub fn look(app: &AppState, car: CarId, row: &mut Row, status: Option<(&Map<String, Value>, u64)>) -> Option<Look> {
    let e = app.service::<Engine>().ok()?;
    let (now, done_ms) = (app.now(), row.final_ms.unwrap_or_default());
    let say = |state: &str, source: Option<&str>, at_ms: u64, looking: bool| {
        let confirm = Some(Confirm { state: state.into(), source: source.map(Into::into), at_ms });
        Some(Look { confirm, looking })
    };
    let over = |after: u64| row.looking && now.saturating_sub(done_ms) > after;
    if is_edit(&row.verb) {
        return if over(LIST_WINDOW_MS) { say("unconfirmed", None, now, false) } else { None };
    }
    let warm = status.and_then(|(v, at)| Some((v.get("warmup")?.as_object()?, at)));
    let warm_is = |k: &str| warm.and_then(|(w, _)| w.get(k)).and_then(Value::as_str);
    if row.verb == "warmup-test-stop" {
        return match warm {
            Some((_, at)) if row.looking && at > done_ms && warm_is("state") != Some("heating") => {
                say("reported", Some("pi"), at, false)
            }
            _ if over(STOP_WINDOW_MS) => say("unconfirmed", None, now, false),
            _ => None,
        };
    }
    let moment = if momentary(&row.verb) { signals(row, None) } else { None };
    // (when a frame came here by this server's clock; only one that came after the command was sent tells something)
    let frame = |name: &str, since: u64| {
        let w = match &moment {
            Some(Shown::First(l)) => l.iter().find_map(|(s, w)| match w {
                Want::Of(values) if *s == name => e.live_can_moment(car, s, values),
                _ => None,
            })?,
            _ => e.live_can_watched(car, name)?,
        };
        let came = now.saturating_sub(w.age_ms);
        let own = came as i64 - w.lag_ms;
        (came >= since && own + LATE_FRAME_MS >= row.sent_ms as i64).then_some((w.value, came))
    };
    let shown = signals(row, warm_is("how"));
    let says = |since: u64| shown.as_ref().and_then(|s| s.says(|name| frame(name, since)));
    if row.can_at.is_none()
        && let Some((true, at)) = says(row.sent_ms)
    {
        row.can_at = Some(at);
    }
    if !row.looking {
        return None;
    }
    if let Some(at) = row.can_at {
        return say("confirmed", Some("can"), at, false);
    }
    let waiting = row.confirm.as_ref().is_some_and(|c| c.state == "waiting");
    if row.verb == "warmup-test-start"
        && waiting
        && let Some((_, at)) = warm.filter(|(_, at)| *at > done_ms && warm_is("state") == Some("heating"))
    {
        return say("reported", Some("pi"), at, true);
    }
    if !over(WINDOW_MS) {
        return None;
    }
    // what the Pi read stands, unless a frame after it shows otherwise; without any frames of the car there is nothing
    // to compare with
    let contradicts = says(done_ms).is_some();
    if moment.is_none() && (contradicts || (waiting && e.live_can_now(car).is_some())) {
        return say("unconfirmed", None, now, false);
    }
    Some(Look { confirm: row.confirm.clone().filter(|_| !waiting), looking: false })
}

/// The gear the car's frames show (P, R, N or D; `None` for anything else), and how long ago the frame came.
pub fn gear(app: &AppState, car: CarId) -> Option<(&'static str, u64)> {
    let w = app.service::<Engine>().ok()?.live_can_watched(car, "DI_gear")?;
    let gear = match w.value as i64 {
        1 => "P",
        2 => "R",
        3 => "N",
        4 => "D",
        _ => return None,
    };
    Some((gear, w.age_ms))
}

/// The most the car charges with now, as its frames of the last ten minutes say (E.3).
pub fn amps_max(app: &AppState, car: CarId) -> Option<u64> {
    let w = app.service::<Engine>().ok()?.live_can_watched(car, "CP_acChargeCurrentLimit")?;
    (w.age_ms <= AMPS_MS && w.value >= 1.0).then_some(w.value as u64)
}

/// The car's state as its frames show it: what each state key (D.6) is, and how long ago the frame came.
pub fn can_state(app: &AppState, car: CarId) -> Vec<(&'static str, Value, u64)> {
    let Ok(e) = app.service::<Engine>() else { return Vec::new() };
    let mut out: Vec<(&'static str, Value, u64)> = Vec::new();
    if let Some((g, age)) = gear(app, car) {
        out.push(("gear", json!(g), age));
    }
    if let Some(a) = amps_max(app, car) {
        let age = e.live_can_watched(car, "CP_acChargeCurrentLimit").map_or(0, |w| w.age_ms);
        out.push(("amps_max", json!(a), age));
    }
    let of = |signal: &str| e.live_can_watched(car, signal).map(|w| (w.value, w.age_ms));
    out.extend(state_of(right_hand(&e, car) == Some(true), of));
    out
}

/// What the car's signals say of its state: `of` gives a signal's last value, and its age or time, which each state key
/// (D.6) made of it keeps. `right_hand`: the driver sits on the right. A value that says nothing is left out.
fn state_of<T>(right_hand: bool, of: impl Fn(&str) -> Option<(f64, T)>) -> Vec<(&'static str, Value, T)> {
    let mut out: Vec<(&'static str, Value, T)> = Vec::new();
    let on = |v: i64, yes: &[i64], no: &[i64]| match (yes.contains(&v), no.contains(&v)) {
        (true, _) => Some(json!(true)),
        (_, true) => Some(json!(false)),
        _ => None,
    };
    let mut read = |key: &'static str, signal: &str, is: &dyn Fn(f64, i64) -> Option<Value>| {
        if let Some((value, at)) = of(signal)
            && let Some(v) = is(value, value as i64)
        {
            out.push((key, v, at));
        }
    };
    read("frunk_open", "VCFRONT_frunkLatchStatus", &|_, v| on(v, &[1, 5], &[2]));
    read("trunk_open", "VCRIGHT_trunkLatchStatus", &|_, v| on(v, &[1, 5], &[2]));
    read("charge_port_open", "CP_chargeDoorOpen", &|_, v| on(v, &[1], &[0]));
    read("cable_latched", "CP_latchState", &|_, v| on(v, &[2], &[1]));
    read("charging", "BMS_uiChargeStatus", &|_, v| on(v, &[3], &[0, 1, 4, 5]));
    read("limit_pct", "UI_chargeTerminationPct", &|f, _| (f >= 1.0).then(|| json!(f.round() as i64)));
    // (127 A is the signal's word for "not known")
    read("amps", "UI_acChargeCurrentLimit", &|f, _| AC_AMPS.contains(&f).then(|| json!(f.round() as i64)));
    read("hvac_on", "UI_hvacReqUserPowerState", &|_, v| on(v, &[1, 2], &[0, 3, 4]));
    // (the driver's)
    let side = if right_hand { "UI_hvacReqTempSetpointRight" } else { "UI_hvacReqTempSetpointLeft" };
    read("set_dc", side, &|f, _| Some(json!((f * 10.0).round() as i64)));
    read("defrost_on", "UI_hvacReqManualDefogState", &|_, v| on(v, &[2], &[0, 1]));
    read("precond_on", "UI_batteryPreconditioningRequest", &|_, v| on(v, &[1], &[0]));
    read("keeper", "UI_hvacReqKeepClimateOn", &|_, v| {
        let i = usize::try_from(v).ok()?;
        ["off", "keep", "dog", "camp"].get(i).map(|m| json!(m))
    });
    read("sentry_on", "UIsentryMode284", &|_, v| on(v, &[1], &[0]));
    read("valet_on", "UIvaletMode284", &|_, v| on(v, &[1], &[0]));
    read("p2d_on", "UI_PINToDriveEnabled", &|_, v| on(v, &[1], &[0]));
    read("keep_acc", "UI_accessoryPowerRequest", &|_, v| on(v, &[1], &[0]));
    read("limit_mph", "UI_speedLimit", &|f, _| LIMIT_KPH.contains(&f).then(|| json!((f / KPH_PER_MPH).round() as i64)));
    out
}

/// What the car's newest stored logs last said ([`logged_view`]), by signal, and the currents of its last AC charge.
pub fn logged(e: &Engine, car: CarId) -> engine::query::QResult<LastValues> {
    let names: Vec<&'static str> = STATE.iter().chain(&FITTED).copied().collect();
    engine::query::signals::last_values(e, car, &names)
}

/// The answer of `GET /cars/{car}/control/last-known` made of the car's logs and of what else is stored of it: its
/// state, what it is fitted with, and the most it takes when it charges.
pub fn logged_view(e: &Engine, car: CarId, last: &LastValues) -> engine::query::QResult<Value> {
    if last.key == LastKey::default() {
        return Ok(last_known(None, last, &Recorded::default()));
    }
    Ok(last_known(right_hand(e, car), last, &engine::query::signals::recorded(e, car)?))
}

/// What the car's newest stored values say of its state, each with when it was recorded and where it is from: for the
/// keys that its newest logs lack, however old. A value whose time is not known is left out.
fn recorded_state(right_hand: Option<bool>, r: &Recorded) -> Vec<(&'static str, Value, u64, model::Input)> {
    let x = &r.sample.extra;
    let tenths = |c: Option<f64>| c.map(|c| json!((c * 10.0).round() as i64));
    let whole = |v: Option<f64>| v.map(|v| json!(v.round() as i64));
    let yes = |b: Option<bool>| b.map(|b| json!(b));
    let side = if right_hand == Some(true) {
        (x.setpoint_right_c, "extra.setpoint_right_c")
    } else {
        (x.setpoint_left_c, "extra.setpoint_left_c")
    };
    let keeper = x.keep_climate.as_deref().and_then(|k| match k {
        "off" | "dog" | "camp" => Some(json!(k)),
        "on" => Some(json!("keep")),
        _ => None,
    });
    let mut out: Vec<(&'static str, Value, u64, model::Input)> = [
        ("frunk_open", yes(x.frunk_open), "extra.frunk_open"),
        ("trunk_open", yes(x.trunk_open), "extra.trunk_open"),
        ("charge_port_open", yes(x.charge_port_open), "extra.charge_port_open"),
        ("charging", yes(r.sample.charging), "charging"),
        ("limit_pct", whole(x.charge_limit_pct), "extra.charge_limit_pct"),
        ("amps", whole(x.charge_current_request_a.filter(|a| AC_AMPS.contains(a))), "extra.charge_current_request_a"),
        // (on may be the overheat protection alone)
        ("hvac_on", yes(x.climate_on.filter(|on| !on)), "extra.climate_on"),
        ("set_dc", tenths(side.0), side.1),
        ("precond_on", yes(x.preconditioning_battery), "extra.preconditioning_battery"),
        ("keeper", keeper, "extra.keep_climate"),
        ("sentry_on", yes(x.sentry_mode), "extra.sentry_mode"),
        ("keep_acc", yes(x.accessory_power), "extra.accessory_power"),
    ]
    .into_iter()
    .filter_map(|(key, v, field)| {
        let (at, from) = r.when(field)?;
        Some((key, v?, at, from))
    })
    .collect();
    // (the bits are the driver's and the passenger's: which side is whose must be known)
    let doors = [
        (x.door_fl, "extra.door_fl"),
        (x.door_fr, "extra.door_fr"),
        (x.door_rl, "extra.door_rl"),
        (x.door_rr, "extra.door_rr"),
    ];
    let all: Option<Vec<(bool, (u64, model::Input))>> = doors.iter().map(|(d, f)| Some(((*d)?, r.when(f)?))).collect();
    if let Some(all) = all {
        let bits = if right_hand == Some(true) { [2, 1, 8, 4] } else { [1, 2, 4, 8] };
        let open: u64 = all.iter().zip(bits).filter(|(d, _)| d.0).map(|(_, b)| b).sum();
        if let Some((at, from)) = all.iter().map(|d| d.1).min().filter(|_| open == 0 || right_hand.is_some()) {
            out.push(("doors_open", json!(open), at, from));
        }
    }
    out
}

fn last_known(right_hand: Option<bool>, last: &LastValues, kept: &Recorded) -> Value {
    let of = |signal: &str| last.values.get(signal).copied();
    let mut state: BTreeMap<&'static str, (Value, u64, model::Input)> = BTreeMap::new();
    let logs = state_of(right_hand == Some(true), of).into_iter().map(|(k, v, at)| (k, v, at, model::Input::Smo));
    for (k, v, at, from) in logs.chain(recorded_state(right_hand, kept)) {
        if state.get(k).is_none_or(|(_, was, _)| *was < at) {
            state.insert(k, (v, at, from));
        }
    }
    let c = &last.charge;
    if !state.contains_key("amps")
        && let Some((a, at)) = c.asked.or(c.ran)
    {
        state.insert("amps", (json!(a.round() as i64), at, model::Input::Smo));
    }
    // (the most it takes is no less than what it was asked for or charged with)
    let asked = state.get("amps").and_then(|(v, at, _)| Some((v.as_f64()?, *at)));
    let most = [asked, c.limit, c.asked, c.ran].into_iter().flatten().max_by(|a, b| a.0.total_cmp(&b.0));
    let most = most.filter(|_| c.limit.or(c.ran).is_some());
    let most = most.map(|(a, at)| json!({ "value": a.round() as i64, "source": "smo", "at_ms": at }));
    let state: Map<String, Value> = state
        .into_iter()
        .map(|(k, (v, at_ms, from))| (k.to_string(), json!({ "value": v, "source": from, "at_ms": at_ms })))
        .collect();
    let has = |signal: &str| {
        of(signal).and_then(|(v, _)| match v as i64 {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        })
    };
    json!({
        "state": state, "amps_max": most,
        "fitted": { "homelink": has(FITTED[0]), "rear_seat_heat": has(FITTED[1]) },
    })
}

/// Whether `v` is a value the Pi may say of the state key `k` in its status (D.7, `vehicle.state`).
pub fn status_value_ok(k: &str, v: &Value) -> bool {
    let word = |of: &[&str]| v.as_str().is_some_and(|s| of.contains(&s));
    let most = |top: u64| v.as_u64().is_some_and(|n| n <= top);
    match k {
        "hvac_on" | "defrost_on" | "wheel_heat" | "bioweapon" | "windows_open" | "sentry_on" | "valet_on"
        | "limit_on" | "guest_on" | "keep_acc" | "low_power" | "p2d_on" | "drive_enabled" | "cable_latched"
        | "charging" | "precond_on" | "locked" | "frunk_open" | "trunk_open" | "charge_port_open" | "tonneau_open" => {
            v.is_boolean()
        }
        // (four doors, a bit each)
        "doors_open" => most(15),
        "limit_pct" | "sunroof_pct" => most(100),
        "set_dc" => most(400),
        "amps" | "volume" => most(120),
        "limit_mph" => most(200),
        "keeper" => word(&["off", "keep", "dog", "camp"]),
        "cop" => word(&["off", "on", "fan_only"]),
        "cop_level" => word(&["low", "medium", "high"]),
        "update_state" => word(&["none", "available", "scheduled", "wifi_wait", "downloading", "installing"]),
        _ => false,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use carlink::registry::{Kind, VERBS};
    use engine::query::signals::LastCharge;

    fn args(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    fn says(verb: &str, a: Value, frames: &[(&str, f64)]) -> Option<bool> {
        let of = |s: &str| frames.iter().find(|f| f.0 == s).map(|f| (f.1, 5));
        shown(verb, &args(a), Some(false), Some("max"))?.says(of).map(|s| s.0)
    }

    #[test]
    fn every_signal_is_the_cars_and_its_value_the_verbs() {
        for (verb, a, signal, yes, no) in [
            ("frunk-open", json!({}), "VCFRONT_frunkLatchStatus", 1.0, 2.0),
            ("trunk-open", json!({}), "VCRIGHT_trunkLatchStatus", 5.0, 2.0),
            ("trunk-close", json!({}), "VCRIGHT_trunkLatchStatus", 2.0, 4.0),
            ("charge-port-close", json!({}), "CP_chargeDoorOpen", 0.0, 1.0),
            ("charge-cable-unlatch", json!({}), "CP_latchState", 1.0, 2.0),
            ("charge-start", json!({}), "BMS_uiChargeStatus", 3.0, 2.0),
            ("charge-start", json!({}), "CP_hvChargeStatus", 5.0, 1.0),
            ("charge-stop", json!({}), "BMS_uiChargeStatus", 5.0, 3.0),
            ("set-charge-limit", json!({ "pct": 80 }), "UI_chargeTerminationPct", 80.1, 81.0),
            ("set-charging-amps", json!({ "amps": 16 }), "UI_acChargeCurrentLimit", 16.0, 17.0),
            ("climate-on", json!({}), "UI_hvacReqUserPowerState", 2.0, 4.0),
            ("climate-off", json!({}), "UI_hvacReqUserPowerState", 0.0, 1.0),
            ("climate-set-temp", json!({ "driver_dc": 215 }), "UI_hvacReqTempSetpointLeft", 21.5, 22.0),
            ("defrost-max", json!({ "on": true }), "UI_hvacReqManualDefogState", 2.0, 1.0),
            ("battery-precondition", json!({ "on": false }), "UI_batteryPreconditioningRequest", 0.0, 1.0),
            ("warmup-test-start", json!({}), "UI_hvacReqManualDefogState", 2.0, 0.0),
            ("seat-heater", json!({ "seat": "rc", "level": 2 }), "UI_rearCenterSeatHeatReq", 2.0, 3.0),
            ("climate-keeper", json!({ "mode": "dog" }), "UI_hvacReqKeepClimateOn", 2.0, 3.0),
            ("sentry-off", json!({}), "UIsentryMode284", 0.0, 1.0),
            ("honk", json!({}), "VCFRONT_hornOn", 1.0, 0.0),
            ("flash", json!({}), "VCFRONT_hazardLightRequest", 3.0, 1.0),
            ("keep-accessory", json!({ "on": true }), "UI_accessoryPowerRequest", 1.0, 0.0),
            ("speed-limit-set", json!({ "mph": 75 }), "UI_speedLimit", 121.0, 75.0),
        ] {
            assert_eq!(says(verb, a.clone(), &[(signal, yes)]), Some(true), "{verb} {signal}");
            assert_eq!(says(verb, a.clone(), &[(signal, no)]), Some(false), "{verb} {signal}");
            assert_eq!(says(verb, a, &[]), None, "{verb}");
        }
        let a = || json!({ "driver_dc": 200, "passenger_dc": 230 });
        let left = ("UI_hvacReqTempSetpointLeft", 20.0);
        assert_eq!(says("climate-set-temp", a(), &[left]), None, "both sides");
        assert_eq!(says("climate-set-temp", a(), &[left, ("UI_hvacReqTempSetpointRight", 23.0)]), Some(true));
        // the car's own decoder knows every one
        let dbc = dbc::Profile::Tesla3Y.dbc();
        for s in SIGNALS {
            assert!(dbc.messages.values().any(|m| m.signals.iter().any(|x| x.name == *s)), "{s}");
        }
    }

    fn state(right_hand: bool, frames: &[(&str, f64)]) -> Map<String, Value> {
        let of = |s: &str| frames.iter().find(|f| f.0 == s).map(|f| (f.1, 5u64));
        state_of(right_hand, of).into_iter().map(|(k, v, _)| (k.to_string(), v)).collect()
    }

    #[test]
    fn the_state_the_signals_show() {
        assert!(state(false, &[]).is_empty());
        for (signal, v, key, is) in [
            ("VCFRONT_frunkLatchStatus", 2.0, "frunk_open", json!(false)),
            ("VCRIGHT_trunkLatchStatus", 5.0, "trunk_open", json!(true)),
            ("CP_latchState", 2.0, "cable_latched", json!(true)),
            ("BMS_uiChargeStatus", 3.0, "charging", json!(true)),
            ("UI_chargeTerminationPct", 80.0, "limit_pct", json!(80)),
            ("UI_hvacReqUserPowerState", 4.0, "hvac_on", json!(false)),
            ("UI_hvacReqKeepClimateOn", 3.0, "keeper", json!("camp")),
            ("UI_PINToDriveEnabled", 1.0, "p2d_on", json!(true)),
            ("UI_accessoryPowerRequest", 0.0, "keep_acc", json!(false)),
            ("UI_speedLimit", 80.0, "limit_mph", json!(50)),
            ("UI_speedLimit", 121.0, "limit_mph", json!(75)),
            ("UI_speedLimit", 195.0, "limit_mph", json!(121)),
        ] {
            assert_eq!(Value::Object(state(false, &[(signal, v)])), json!({ key: is }), "{signal} {v}");
        }
        // a value that says nothing is left out: a latch on its way, no limit (the lowest value, and SNA)
        for (signal, v) in [
            ("VCFRONT_frunkLatchStatus", 0.0),
            ("UI_hvacReqKeepClimateOn", 7.0),
            ("UI_speedLimit", 50.0),
            ("UI_speedLimit", 79.0),
            ("UI_speedLimit", 196.0),
            ("UI_speedLimit", 305.0),
        ] {
            assert!(state(false, &[(signal, v)]).is_empty(), "{signal} {v}");
        }
        // the driver's side
        let temps = [("UI_hvacReqTempSetpointLeft", 20.5), ("UI_hvacReqTempSetpointRight", 23.0)];
        assert_eq!((&state(false, &temps)["set_dc"], &state(true, &temps)["set_dc"]), (&json!(205), &json!(230)));
    }

    #[test]
    fn what_is_recorded_fills_what_the_logs_lack() {
        let mut s = model::Sample::default();
        s.extra.trunk_open = Some(true);
        s.extra.climate_on = Some(true);
        s.extra.keep_climate = Some("on".into());
        s.extra.setpoint_left_c = Some(20.5);
        s.extra.setpoint_right_c = Some(22.0);
        (s.extra.door_fl, s.extra.door_fr) = (Some(true), Some(false));
        (s.extra.door_rl, s.extra.door_rr) = (Some(false), Some(false));
        s.extra.sentry_mode = Some(true);
        let times = ["trunk_open", "climate_on", "keep_climate", "setpoint_left_c", "setpoint_right_c"];
        let doors = ["door_fl", "door_fr", "door_rl", "door_rr"];
        let mut r = Recorded::default();
        r.sample = s;
        for (i, f) in times.iter().chain(&doors).enumerate() {
            r.set(&format!("extra.{f}"), 100 + i as u64, model::Input::Smo);
        }
        r.set("extra.trunk_open", 900, model::Input::TeslaApi);
        let last = LastValues {
            values: [("VCRIGHT_trunkLatchStatus", (2.0, 500)), ("UI_hvacReqTempSetpointLeft", (21.0, 800))].into(),
            ..LastValues::default()
        };
        let v = last_known(Some(false), &last, &r);
        let of = |k: &str| v["state"][k].clone();
        assert_eq!(of("trunk_open"), json!({ "value": true, "source": "tesla_api", "at_ms": 900 }), "the newer one");
        assert_eq!(of("set_dc"), json!({ "value": 210, "source": "smo", "at_ms": 800 }));
        assert_eq!(of("keeper")["value"], json!("keep"));
        assert_eq!(of("doors_open"), json!({ "value": 1, "source": "smo", "at_ms": 105 }), "as old as the oldest");
        assert_eq!(of("hvac_on"), Value::Null, "on may be the overheat protection alone");
        assert_eq!(of("sentry_on"), Value::Null, "a value with no time is not shown as one of now");
        let right = last_known(Some(true), &last, &r);
        assert_eq!(
            (&right["state"]["doors_open"]["value"], &right["state"]["set_dc"]["value"]),
            (&json!(2), &json!(220))
        );
        assert_eq!(last_known(None, &last, &r)["state"]["doors_open"], Value::Null, "whose door is not known");
    }

    #[test]
    fn what_the_logs_last_said() {
        let nothing = Recorded::default();
        let none = last_known(None, &LastValues::default(), &nothing);
        let fitted = json!({ "homelink": null, "rear_seat_heat": null });
        assert_eq!(none, json!({ "state": {}, "amps_max": null, "fitted": fitted }));
        let values = [("UIsentryMode284", (1.0, 7)), ("GTW_homelinkType", (0.0, 3)), ("GTW_rearSeatHeaters", (1.0, 3))];
        let of = |values: &[(&'static str, (f64, u64))], charge: LastCharge| {
            let last = LastValues { values: values.iter().copied().collect(), charge, ..LastValues::default() };
            last_known(Some(false), &last, &nothing)
        };
        let v = of(&values, LastCharge::default());
        assert_eq!(v["state"], json!({ "sentry_on": { "value": true, "source": "smo", "at_ms": 7 } }));
        assert_eq!(v["fitted"], json!({ "homelink": false, "rear_seat_heat": true }));
        // the current: what the car was asked for; else that of its last AC charge, with its own time
        let asked = |a: f64| [("UI_acChargeCurrentLimit", (a, 7))];
        let mut charge = LastCharge { asked: None, ran: Some((47.9, 3)), limit: Some((48.0, 2)) };
        let amps = |v: &Value| (v["state"]["amps"]["value"].clone(), v["state"]["amps"]["at_ms"].clone());
        assert_eq!(amps(&of(&asked(16.0), charge)), (json!(16), json!(7)));
        assert_eq!(amps(&of(&asked(127.0), LastCharge::default())), (Value::Null, Value::Null), "not known");
        let v = of(&asked(127.0), charge);
        assert_eq!(amps(&v), (json!(48), json!(3)), "{v}");
        assert_eq!(v["amps_max"], json!({ "value": 48, "source": "smo", "at_ms": 2 }));
        charge.asked = Some((32.0, 4));
        assert_eq!(amps(&of(&[], charge)), (json!(32), json!(4)));
        let dbc = dbc::Profile::Tesla3Y.dbc();
        for s in FITTED {
            assert!(dbc.messages.values().any(|m| m.signals.iter().any(|x| x.name == s)), "{s}");
        }
    }

    #[test]
    fn the_values_a_status_may_have() {
        for (k, v) in [
            ("hvac_on", json!(true)),
            ("set_dc", json!(215)),
            ("sunroof_pct", json!(0)),
            ("doors_open", json!(15)),
            ("limit_pct", json!(100)),
            ("keeper", json!("dog")),
            ("cop", json!("fan_only")),
            ("cop_level", json!("medium")),
            ("update_state", json!("wifi_wait")),
        ] {
            assert!(status_value_ok(k, &v), "{k} {v}");
        }
        for (k, v) in [
            ("hvac_on", json!(1)),
            ("hvac_on", json!(null)),
            ("set_dc", json!(-5)),
            ("set_dc", json!("215")),
            ("limit_pct", json!(true)),
            ("keeper", json!("party")),
            ("cop", json!(true)),
            ("gear", json!("P")),
            ("asleep", json!(false)),
            ("a_later_key", json!(true)),
        ] {
            assert!(!status_value_ok(k, &v), "{k} {v}");
        }
    }

    #[test]
    fn a_verb_the_frames_cannot_prove_has_no_signal() {
        for verb in [
            "lock",
            "unlock",
            "door-open",
            "homelink",
            "speed-limit-activate",
            "wake",
            "trunk-stop",
            "media-next",
            "sched-add",
        ] {
            assert_eq!(shown(verb, &Map::new(), Some(false), None), None, "{verb}");
        }
        let temps = args(json!({ "driver_dc": 200, "passenger_dc": 230 }));
        assert_eq!(shown("climate-set-temp", &temps, None, None), None, "which side the driver sits is not known");
        assert_eq!(shown("warmup-test-start", &Map::new(), None, None), None);
    }

    #[test]
    fn every_signal_a_verb_names_is_watched() {
        for v in VERBS.iter().filter(|v| !v.internal) {
            let mut a = Map::new();
            for x in v.args {
                let val = match x.kind {
                    Kind::Int(lo, _) => json!(lo),
                    Kind::Bool | Kind::True => json!(true),
                    Kind::Enum(l) => json!(l[0]),
                    _ => json!("x"),
                };
                a.insert(x.name.into(), val);
            }
            for how in ["manual", "climate", "max"] {
                if let Some(s) = shown(v.name, &a, Some(false), Some(how)) {
                    assert!(s.signals().all(|s| SIGNALS.contains(&s)), "{}", v.name);
                }
            }
            // a target is told in the verb's own state keys
            assert!(target(v.name, &a).keys().all(|k| v.state_keys.contains(&k.as_str())), "{}", v.name);
        }
    }

    #[test]
    fn the_pis_own_word() {
        let s = |v: Value| args(v);
        assert!(at_target("sentry-on", &Map::new(), Some(&s(json!({ "sentry_on": true })))));
        assert!(!at_target("sentry-on", &Map::new(), Some(&s(json!({ "sentry_on": null })))));
        assert!(!at_target("sentry-on", &Map::new(), None));
        assert!(!at_target("honk", &Map::new(), Some(&Map::new())), "no target: never said to be at it");
        let pct = s(json!({ "pct": 80 }));
        assert!(at_target("set-charge-limit", &pct, Some(&s(json!({ "limit_pct": 80 })))));
        let half = s(json!({ "locked": true }));
        assert!(!at_target("auto-secure", &Map::new(), Some(&half)), "every key");
        let door = s(json!({ "door": "driver_rear" }));
        assert!(at_target("door-open", &door, Some(&s(json!({ "doors_open": 6 })))));
        assert!(at_target("door-close", &door, Some(&s(json!({ "doors_open": 2 })))));
        let cop = s(json!({ "on": true, "fan_only": true }));
        assert!(at_target("cabin-overheat", &cop, Some(&s(json!({ "cop": "fan_only" })))));
    }
}
