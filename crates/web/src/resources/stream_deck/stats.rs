//! The Stream Deck link's stats: each one a value of the car's Now ([`engine::query::now::now_view`], every input
//! merged and its display rules applied, the battery % the car's screen shows included), in the units asked for,
//! with the words a key shows. No second decoder: this only picks, converts and words what the Now already says.
//!
//! The ids and labels are those of `ui/streamdeck/com.sentrymate.stats.sdPlugin/stats.js` (the plugin and its key
//! picker read that file) and of the docs' list (`docs/ui-api.md`, "Stream Deck"): the tests below keep the three
//! the same. None of them is a position: the link never reads the car's location, its places or addresses.

use crate::units::{self, Distance, Pressure, Range, Temperature, Units};
use engine::query::now::NowView;
use serde_json::{Map, Value, json};

/// Every stat: `(id, label)`, in the key picker's order.
pub const STATS: &[(&str, &str)] = &[
    ("state", "State"),
    ("battery", "Battery"),
    ("range", "Range"),
    ("speed", "Speed"),
    ("setSpeed", "Set speed"),
    ("speedLimit", "Speed limit"),
    ("gear", "Gear"),
    ("power", "Power"),
    ("batteryVoltage", "Battery volts"),
    ("batteryCurrent", "Battery amps"),
    ("rearMotorPower", "R motor power"),
    ("frontMotorPower", "F motor power"),
    ("chargeStatus", "Charging"),
    ("chargePower", "Charge power"),
    ("energyAdded", "Energy added"),
    ("toAdd", "Still to add"),
    ("timeToFull", "Time to full"),
    ("doneAt", "Done at"),
    ("chargeLimit", "Charge limit"),
    ("energyLeft", "Energy left"),
    ("batteryTemp", "Battery temp"),
    ("batteryInletTemp", "Battery inlet"),
    ("powertrainInletTemp", "PT inlet temp"),
    ("rearMotorTemp", "R motor temp"),
    ("frontMotorTemp", "F motor temp"),
    ("insideTemp", "Inside temp"),
    ("outsideTemp", "Outside temp"),
    ("tyreFL", "Tyre FL"),
    ("tyreFR", "Tyre FR"),
    ("tyreRL", "Tyre RL"),
    ("tyreRR", "Tyre RR"),
    ("lv12", "12 V battery"),
    ("lv12Current", "12 V current"),
    ("lv12Power", "12 V power"),
    ("lv12State", "12 V state"),
    ("odometer", "Odometer"),
    ("software", "Software"),
];

/// Whether `id` is a stat.
pub fn known(id: &str) -> bool {
    STATS.iter().any(|(s, _)| *s == id)
}

/// `[{ id, label }]`, as the settings page lists them.
pub fn list() -> Value {
    Value::Array(STATS.iter().map(|(id, label)| json!({ "id": id, "label": label })).collect())
}

/// The units of an answer: the server's defaults, or what the request asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Choice {
    pub units: Units,
    pub range: Range,
}

impl Choice {
    /// As the answer names them: `{ distance, temperature, pressure, range }`.
    pub fn json(&self) -> Value {
        json!({
            "distance": self.units.distance,
            "temperature": self.units.temperature,
            "pressure": self.units.pressure,
            "range": self.range,
        })
    }

    /// The cache's key part.
    pub fn key(&self) -> String {
        self.json().to_string()
    }
}

/// A number rounded to `dp` places (never `-0`), and its text.
fn rounded(x: f64, dp: usize) -> (f64, String) {
    let f = 10f64.powi(dp as i32);
    let mut r = (x * f).round() / f;
    if r == 0.0 {
        r = 0.0;
    }
    (r, format!("{r:.dp$}"))
}

/// A stat: `{ label, value, unit, text }` (`value` null and `text` "—" without one).
fn stat(label: &str, value: Value, unit: &str, text: Option<String>) -> Value {
    let text = if value.is_null() { "—".to_string() } else { text.unwrap_or_default() };
    json!({ "label": label, "value": value, "unit": unit, "text": text })
}

pub(super) fn number(label: &str, x: Option<f64>, dp: usize, unit: &str) -> Value {
    match x.filter(|x| x.is_finite()) {
        None => stat(label, Value::Null, unit, None),
        Some(x) => {
            let (r, t) = rounded(x, dp);
            let text = if unit == "%" {
                format!("{t}%")
            } else if unit.is_empty() {
                t
            } else {
                format!("{t} {unit}")
            };
            stat(label, json!(r), unit, Some(text))
        }
    }
}

fn word(label: &str, w: Option<String>) -> Value {
    match w.filter(|w| !w.is_empty()) {
        None => stat(label, Value::Null, "", None),
        Some(w) => stat(label, json!(w.clone()), "", Some(w)),
    }
}

/// `charging` -> `Charging`, `no_power` -> `No power`.
fn capital(w: &str) -> String {
    let w = w.replace('_', " ");
    let mut c = w.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// `45 min`, `1 h 25 min`, `2 h`.
fn duration(min: f64) -> String {
    let m = min.round().max(0.0) as u64;
    match (m / 60, m % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

/// A moment as the car's clock shows it: `14:35`, with the weekday when it is not today there (`Tue 06:10`).
fn clock(ms: u64, now_ms: u64, zone: &str) -> String {
    use chrono::TimeZone;
    let tz: chrono_tz::Tz = zone.parse().unwrap_or(chrono_tz::UTC);
    let Some(t) = tz.timestamp_millis_opt(ms as i64).single() else { return String::new() };
    let today = tz.timestamp_millis_opt(now_ms as i64).single().map(|n| n.date_naive());
    if today == Some(t.date_naive()) { t.format("%H:%M").to_string() } else { t.format("%a %H:%M").to_string() }
}

/// What the charge's power, the energy still to add and the minutes to full show for a car in `state`: the Now's
/// value while it charges (none when the car sent none), 0 while it is known not to charge (parked, driving, asleep:
/// nothing flows, nothing is left to wait for), none while its state is unknown (no value to say 0 of).
fn charge_figure(state: &str, x: Option<f64>) -> Option<f64> {
    match state {
        "charging" => x,
        "unknown" => None,
        _ => Some(0.0),
    }
}

/// When the charge is done: the Now's own finish time, else the car's minutes to full counted from when the car
/// said them (that value's own time, not the newest sample's). Only while charging.
fn done_at(charging: bool, finish_ms: Option<u64>, to_full: Option<(f64, u64)>) -> Option<u64> {
    if !charging {
        return None;
    }
    finish_ms.or_else(|| to_full.map(|(m, at)| at + (m.max(0.0) * 60_000.0) as u64))
}

/// How much older than SMO's newest value a value shown only while driving may be, ms: the car sends these every
/// second or faster while it drives, and keeps no value it does not send (an SNA or NONE frame, a sleeping chassis
/// bus), so an older one is the last drive's, not now's.
pub const LIVE_MS: u64 = 5_000;

/// When SMO's newest value was recorded (its row of a Now's `inputs`). The values shown only while driving come
/// only from the car's logs, so they are measured against this, never against the Now's newest sample, which an API
/// input moves on every few seconds while the logs come about once a minute.
fn smo_newest_of(inputs: &[engine::query::now::InputNow]) -> Option<u64> {
    inputs.iter().find(|i| i.input.kind == model::Origin::Smo.kind()).and_then(|i| i.last_ms)
}

/// A value shown only while the car drives (the set speed, the speed limit, each drive unit's power): while it
/// drives and the value is its own reading from about SMO's newest value (within [`LIVE_MS`]); none otherwise.
fn while_driving(driving: bool, smo_newest_ms: Option<u64>, x: Option<&engine::query::now::V<f64>>) -> Option<f64> {
    let x = x?;
    let newest = smo_newest_ms?;
    (driving && newest.saturating_sub(x.at_ms) <= LIVE_MS).then_some(x.value)
}

/// The 12 V system's power, W: the DC-DC converter's bus voltage (else the 12 V battery's) times its output
/// current, as Sentry Six Manager works it out.
fn lv12_power(volts: Option<f64>, amps: Option<f64>) -> Option<f64> {
    Some(volts? * amps?)
}

/// A power in watts as a stat: whole watts (`"W"`) below 1000 W, from 1 kW up (by the rounded watts, so 999.6 W is
/// `1.0 kW`) kilowatts to one place (`"kW"`), the sign kept. `value` and `unit` switch with the text, so the plugin,
/// which splits the text by `unit`, draws `1.5` big and `kW` small.
fn watts(label: &str, w: Option<f64>) -> Value {
    match w.filter(|w| w.is_finite()) {
        Some(w) if w.abs().round() >= 1000.0 => number(label, Some(w / 1000.0), 1, "kW"),
        w => number(label, w, 0, "W"),
    }
}

/// The DC-DC converter feeds the 12 V system from this output (A) on, as on the Overview (pages/pack-now.js).
const DCDC_ON_A: f64 = 1.0;

/// The 12 V battery's state by its current (positive charging it), in the Overview's words cut to fit a key: with next
/// to none it is held by the car while the DC-DC converter gives current (`dcdc_a`), else it rests.
fn lv12_state(amps: f64, dcdc_a: Option<f64>) -> &'static str {
    if amps.abs() < 0.2 && dcdc_a.is_some_and(|a| a >= DCDC_ON_A) {
        "Kept charged"
    } else if amps.abs() < 0.2 {
        "Resting"
    } else if amps > 0.0 {
        "Charging"
    } else {
        "Discharging"
    }
}

/// A tyre's pressure for its wheel: only while the car's sensor slots are known to be the wheels (else a slot's
/// pressure would be shown as another wheel's): none then.
fn tyre(mapped: bool, kpa: Option<f64>) -> Option<f64> {
    kpa.filter(|_| mapped)
}

/// Every stat of a car's Now, in `c`'s units: `{ <id>: { label, value, unit, text, at_ms } }`, each id of [`STATS`]
/// (`at_ms`: when the car said that value, [`at_of`]).
pub fn of(n: &NowView, c: Choice, now_ms: u64) -> Map<String, Value> {
    let u = c.units;
    let km = u.distance == Distance::Km;
    let dist = |x: Option<f64>| x.map(|k| if km { k } else { units::km_to_mi(k) });
    let (dist_unit, speed_unit) = if km { ("km", "km/h") } else { ("mi", "mph") };
    let temp = |x: Option<f64>| x.map(|c| if u.temperature == Temperature::C { c } else { units::c_to_f(c) });
    let temp_unit = if u.temperature == Temperature::C { "°C" } else { "°F" };
    let (pres, pres_unit, pres_dp) = match u.pressure {
        Pressure::Bar => (units::kpa_to_bar as fn(f64) -> f64, "bar", 1),
        Pressure::Psi => (units::kpa_to_psi as fn(f64) -> f64, "psi", 0),
    };
    let charging = n.state == "charging";
    let ch = &n.charge;
    let val = |x: &Option<engine::query::now::V<f64>>| x.as_ref().map(|v| v.value);
    let charge_fig = |x: Option<f64>| charge_figure(n.state, x);
    let range = match c.range {
        Range::Ideal => val(&n.ideal_range_km).or(val(&n.range_km)),
        Range::Car => val(&n.range_km),
    };
    let to_full_min = charge_fig(val(&ch.to_full_min));
    let done = done_at(charging, ch.finish_ms, ch.to_full_min.as_ref().map(|v| (v.value, v.at_ms)));
    let kw_dp = |x: Option<f64>| if x.is_some_and(|x| x.abs() >= 100.0) { 0 } else { 1 };
    let charge_kw = charge_fig(val(&ch.power_kw));
    let driving = n.driving || n.state == "driving";
    let smo_ms = smo_newest_of(&n.inputs);
    let live = |x: &Option<engine::query::now::V<f64>>| while_driving(driving, smo_ms, x.as_ref());
    let (rear_kw, front_kw) = (live(&n.rear_motor_kw), live(&n.front_motor_kw));
    let mut out = Map::new();
    for (id, label) in STATS {
        let v = match *id {
            "state" => word(label, Some(n.state).filter(|s| *s != "unknown").map(capital)),
            "battery" => number(label, val(&n.soc_pct), 0, "%"),
            "range" => number(label, dist(range), 0, dist_unit),
            "speed" => number(label, dist(val(&n.speed_kph)), 0, speed_unit),
            "gear" => word(label, n.gear.as_ref().map(|g| g.value.to_string())),
            "power" => number(label, val(&n.power_kw), 0, "kW"),
            // (the speed limit is the map's: shown only while driving, never kept for a parked car)
            "setSpeed" => number(label, dist(live(&n.set_speed_kph)), 0, speed_unit),
            "speedLimit" => number(label, dist(live(&n.speed_limit_kph)), 0, speed_unit),
            "batteryVoltage" => number(label, val(&n.pack_v), 1, "V"),
            // as Sentry Six Manager shows it: positive out of the pack (the Now's pack_a is positive into it), a tenth of an
            // amp below 100 A (digits_for, lean/src/can/now.rs:192-200)
            "batteryCurrent" => {
                let amps = val(&n.pack_a).map(|a| -a + 0.0);
                number(label, amps, kw_dp(amps), "A")
            }
            "rearMotorPower" => number(label, rear_kw, kw_dp(rear_kw), "kW"),
            "frontMotorPower" => number(label, front_kw, kw_dp(front_kw), "kW"),
            "chargeStatus" => word(label, ch.status.as_ref().map(|s| capital(s.value))),
            "chargePower" => number(label, charge_kw, kw_dp(charge_kw), "kW"),
            "energyAdded" => number(label, val(&ch.added_kwh), 1, "kWh"),
            "toAdd" => number(label, charge_fig(val(&ch.to_full_kwh)), 1, "kWh"),
            "timeToFull" => match to_full_min {
                Some(m) => stat(label, json!(m.round().max(0.0)), "min", Some(duration(m))),
                None => stat(label, Value::Null, "min", None),
            },
            "doneAt" => match done {
                Some(ms) => stat(label, json!(ms), "", Some(clock(ms, now_ms, &n.time_zone))),
                None => stat(label, Value::Null, "", None),
            },
            "chargeLimit" => number(label, val(&ch.limit_pct), 0, "%"),
            "energyLeft" => number(label, val(&n.energy_remaining_kwh), 1, "kWh"),
            "batteryTemp" => number(label, temp(val(&n.battery_c)), 1, temp_unit),
            "batteryInletTemp" => number(label, temp(val(&n.battery_inlet_c)), 1, temp_unit),
            "powertrainInletTemp" => number(label, temp(val(&n.powertrain_inlet_c)), 0, temp_unit),
            "rearMotorTemp" => number(label, temp(val(&n.rear_motor_c)), 0, temp_unit),
            "frontMotorTemp" => number(label, temp(val(&n.front_motor_c)), 0, temp_unit),
            "insideTemp" => number(label, temp(val(&n.cabin_c)), 0, temp_unit),
            "outsideTemp" => number(label, temp(val(&n.outside_c)), 0, temp_unit),
            "tyreFL" | "tyreFR" | "tyreRL" | "tyreRR" => {
                let i = ["tyreFL", "tyreFR", "tyreRL", "tyreRR"].iter().position(|t| t == id).unwrap_or(0);
                number(label, tyre(n.tyres_slots_mapped, val(&n.tyres_kpa[i])).map(pres), pres_dp, pres_unit)
            }
            "lv12" => number(label, val(&n.lv_v), 1, "V"),
            "lv12Current" => number(label, val(&n.lv_dcdc_a), kw_dp(val(&n.lv_dcdc_a)), "A"),
            "lv12Power" => watts(label, lv12_power(val(&n.lv_dcdc_v).or(val(&n.lv_v)), val(&n.lv_dcdc_a))),
            "lv12State" => word(label, val(&n.lv_battery_a).map(|a| lv12_state(a, val(&n.lv_dcdc_a)).to_string())),
            "odometer" => number(label, dist(val(&n.odometer_km)), 0, dist_unit),
            "software" => {
                word(label, n.software.version.clone().or_else(|| n.off_can.version.as_ref().map(|v| v.value.clone())))
            }
            _ => stat(label, Value::Null, "", None),
        };
        out.insert((*id).to_string(), with_at(v, at_of(id, n, c.range)));
    }
    out
}

/// A stat with its `at_ms`: when the car said the value it shows (null without a value, or when it is no reading,
/// as the software's version).
fn with_at(mut v: Value, at: Option<u64>) -> Value {
    let at = if v["value"].is_null() { None } else { at };
    if let Some(m) = v.as_object_mut() {
        m.insert("at_ms".into(), json!(at));
    }
    v
}

/// When the car said the value stat `id` shows (the same values [`of`] picks; of two, the older).
fn at_of(id: &str, n: &NowView, range: Range) -> Option<u64> {
    use engine::query::now::V;
    fn at<T>(x: &Option<V<T>>) -> Option<u64> {
        x.as_ref().map(|v| v.at_ms)
    }
    let ch = &n.charge;
    let idle = !matches!(n.state, "charging" | "unknown");
    match id {
        "state" => n.at_ms,
        "battery" => at(&n.soc_pct),
        "range" => match range {
            Range::Ideal => at(&n.ideal_range_km).or(at(&n.range_km)),
            Range::Car => at(&n.range_km),
        },
        "speed" => at(&n.speed_kph),
        "gear" => at(&n.gear),
        "power" => at(&n.power_kw),
        "setSpeed" => at(&n.set_speed_kph),
        "speedLimit" => at(&n.speed_limit_kph),
        "batteryVoltage" => at(&n.pack_v),
        "batteryCurrent" => at(&n.pack_a),
        "rearMotorPower" => at(&n.rear_motor_kw),
        "frontMotorPower" => at(&n.front_motor_kw),
        "chargeStatus" => at(&ch.status),
        // (a car known not to charge shows 0 for these: said as of the Now's newest sample, as the time to full is)
        "chargePower" if idle => n.at_ms,
        "chargePower" => at(&ch.power_kw),
        "energyAdded" => at(&ch.added_kwh),
        "toAdd" if idle => n.at_ms,
        "toAdd" => at(&ch.to_full_kwh),
        // (the Now has counted the time to full down to now and dropped a car's estimate once it is old: the
        // value shown is as current as the car's newest values, not as old as the estimate it comes from)
        "timeToFull" | "doneAt" => n.at_ms,
        "chargeLimit" => at(&ch.limit_pct),
        "energyLeft" => at(&n.energy_remaining_kwh),
        "batteryTemp" => at(&n.battery_c),
        "batteryInletTemp" => at(&n.battery_inlet_c),
        "powertrainInletTemp" => at(&n.powertrain_inlet_c),
        "rearMotorTemp" => at(&n.rear_motor_c),
        "frontMotorTemp" => at(&n.front_motor_c),
        "insideTemp" => at(&n.cabin_c),
        "outsideTemp" => at(&n.outside_c),
        "tyreFL" => at(&n.tyres_kpa[0]),
        "tyreFR" => at(&n.tyres_kpa[1]),
        "tyreRL" => at(&n.tyres_kpa[2]),
        "tyreRR" => at(&n.tyres_kpa[3]),
        "lv12" => at(&n.lv_v),
        "lv12Current" => at(&n.lv_dcdc_a),
        "lv12Power" => Some(at(&n.lv_dcdc_v).or(at(&n.lv_v))?.min(at(&n.lv_dcdc_a)?)),
        "lv12State" => at(&n.lv_battery_a),
        "odometer" => at(&n.odometer_km),
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

    /// `[id, label]` pairs of the plugin's stats.js, in its order.
    fn plugin_stats() -> Vec<(String, String)> {
        let js =
            std::fs::read_to_string(format!("{ROOT}/ui/streamdeck/com.sentrymate.stats.sdPlugin/stats.js")).unwrap();
        let list = js.split("var DECK_STATS = [").nth(1).unwrap().split("];").next().unwrap();
        list.split("['")
            .skip(1)
            .map(|p| {
                let mut it = p.split("', '");
                let id = it.next().unwrap().to_string();
                let label = it.next().unwrap().split("']").next().unwrap().to_string();
                (id, label)
            })
            .collect()
    }

    #[test]
    fn the_plugin_and_the_server_list_the_same_stats() {
        let ours: Vec<(String, String)> = STATS.iter().map(|(a, b)| ((*a).to_string(), (*b).to_string())).collect();
        assert_eq!(plugin_stats(), ours, "stats.js and STATS");
    }

    #[test]
    fn the_docs_list_the_same_stats() {
        let doc = std::fs::read_to_string(format!("{ROOT}/docs/ui-api.md")).unwrap();
        let line = doc.lines().find(|l| l.starts_with("- **Stats** ")).expect("the docs' list of stats");
        // the ids, before the note in brackets
        let list = line.split(" (").next().unwrap();
        let ids: Vec<&str> = list.split('`').skip(1).step_by(2).collect();
        assert_eq!(ids, STATS.iter().map(|s| s.0).collect::<Vec<_>>(), "docs/ui-api.md and STATS");
    }

    #[test]
    fn no_stat_is_a_position() {
        for (id, label) in STATS {
            let l = format!("{id} {label}").to_lowercase();
            for word in ["lat", "lon", "location", "place", "address", "elevation", "heading", "position"] {
                assert!(!l.contains(word), "{id}");
            }
        }
    }

    #[test]
    fn done_at_counts_from_the_minutes_own_time_and_tyres_need_their_wheels() {
        assert_eq!(done_at(true, None, Some((30.0, 1_000))), Some(1_000 + 1_800_000));
        assert_eq!(done_at(true, Some(9), Some((30.0, 1_000))), Some(9), "the Now's own finish time first");
        assert_eq!(done_at(false, Some(9), Some((30.0, 1_000))), None, "only while charging");
        assert_eq!(done_at(true, None, Some((-5.0, 1_000))), Some(1_000));
        assert_eq!(tyre(true, Some(290.0)), Some(290.0));
        assert_eq!(tyre(false, Some(290.0)), None, "a slot is not a wheel");
    }

    #[test]
    fn the_charge_figures_are_the_nows_while_charging_0_when_known_not_to_and_none_when_unknown() {
        // charging: the Now's value (none when it sent none)
        assert_eq!(charge_figure("charging", Some(11.0)), Some(11.0));
        assert_eq!(charge_figure("charging", None), None, "a value genuinely missing while charging");
        // known not to charge: 0, whatever the Now still holds
        for state in ["parked", "driving", "asleep"] {
            assert_eq!(charge_figure(state, None), Some(0.0), "{state}");
            assert_eq!(charge_figure(state, Some(11.0)), Some(0.0), "{state}: not the charge's old figure");
        }
        // no state yet: no value to say 0 of
        assert_eq!(charge_figure("unknown", None), None);
        assert_eq!(charge_figure("unknown", Some(11.0)), None);
        // (the minutes read as 0 min, the energy as 0.0 kWh, the power as 0.0 kW)
        assert_eq!(duration(0.0), "0 min");
        assert_eq!(number("Still to add", Some(0.0), 1, "kWh")["text"], "0.0 kWh");
        assert_eq!(number("Charge power", Some(0.0), 1, "kW")["value"], 0.0);
    }

    #[test]
    fn the_set_speed_the_limit_and_the_motors_power_only_while_driving_and_current() {
        let v = |at_ms: u64| engine::query::now::V { value: 104.6, at_ms, origin: model::Origin::Smo };
        let newest = Some(100_000);
        assert_eq!(while_driving(true, newest, Some(&v(100_000))), Some(104.6));
        assert_eq!(while_driving(true, newest, Some(&v(100_000 - LIVE_MS))), Some(104.6));
        // the last drive's value, kept while SNA frames or a sleeping chassis bus send none
        assert_eq!(while_driving(true, newest, Some(&v(100_000 - LIVE_MS - 1))), None, "older than SMO's newest");
        assert_eq!(while_driving(false, newest, Some(&v(100_000))), None, "parked");
        assert_eq!(while_driving(true, None, Some(&v(100_000))), None, "no sample");
        assert_eq!(while_driving(true, newest, None), None);
    }

    fn input(kind: model::Origin, last_ms: u64) -> engine::query::now::InputNow {
        engine::query::now::InputNow { input: kind.into(), last_ms: Some(last_ms), received_ms: None }
    }

    #[test]
    fn the_live_values_are_measured_against_smos_newest_value_not_an_apis() {
        let v = |at_ms: u64| engine::query::now::V { value: 42.5, at_ms, origin: model::Origin::Smo };
        // driving: SMO's newest log a minute old, the Tesla API's poll 2.5 s old moves the Now's newest sample on
        let smo = 100_000;
        let api = smo + 57_500;
        let inputs = [input(model::Origin::TeslaApi, api), input(model::Origin::Smo, smo)];
        let x = v(smo - 1_000);
        assert!(api - x.at_ms > LIVE_MS, "older than the Now's newest sample");
        let smo_ms = smo_newest_of(&inputs);
        assert_eq!(smo_ms, Some(smo));
        assert_eq!(while_driving(true, smo_ms, Some(&x)), Some(42.5), "driving: still shown");
        // parked in Sentry Mode: the vehicle bus logs on (SMO's newest moves) without the chassis frames, so the last
        // drive's values are old against it; and parked
        let sentry = [input(model::Origin::TeslaApi, api), input(model::Origin::Smo, smo + 600_000)];
        assert_eq!(while_driving(true, smo_newest_of(&sentry), Some(&x)), None, "the last drive's");
        assert_eq!(while_driving(false, smo_newest_of(&sentry), Some(&x)), None, "parked");
        assert_eq!(while_driving(false, smo_ms, Some(&x)), None, "parked");
        // no SMO: none (an API never sends these)
        assert_eq!(smo_newest_of(&[input(model::Origin::TeslaApi, api)]), None);
    }

    #[test]
    fn the_12_v_systems_power_and_state() {
        assert_eq!(lv12_power(Some(14.0), Some(20.5)), Some(287.0));
        assert_eq!(lv12_power(None, Some(20.5)), None);
        assert_eq!(lv12_state(0.15, None), "Resting");
        assert_eq!(lv12_state(0.15, Some(0.9)), "Resting");
        assert_eq!(lv12_state(0.15, Some(9.5)), "Kept charged");
        assert_eq!(lv12_state(-0.15, Some(1.0)), "Kept charged");
        assert_eq!(lv12_state(-0.15, Some(0.0)), "Resting");
        assert_eq!(lv12_state(1.2, Some(9.5)), "Charging");
        assert_eq!(lv12_state(-3.0, Some(9.5)), "Discharging");
    }

    #[test]
    fn a_power_is_watts_below_1_kw_and_kilowatts_from_it() {
        let at = |w: f64| {
            let s = watts("12 V power", Some(w));
            (s["text"].as_str().unwrap().to_string(), s["value"].clone(), s["unit"].as_str().unwrap().to_string())
        };
        assert_eq!(at(999.0), ("999 W".into(), json!(999.0), "W".into()));
        assert_eq!(at(1000.0), ("1.0 kW".into(), json!(1.0), "kW".into()));
        assert_eq!(at(1465.0), ("1.5 kW".into(), json!(1.5), "kW".into()));
        assert_eq!(at(-1465.0), ("-1.5 kW".into(), json!(-1.5), "kW".into()));
        assert_eq!(at(-999.0), ("-999 W".into(), json!(-999.0), "W".into()));
        assert_eq!(at(999.6), ("1.0 kW".into(), json!(1.0), "kW".into()));
        assert_eq!(watts("12 V power", None)["text"], "—");
    }

    #[test]
    fn words_and_numbers() {
        assert_eq!(rounded(-0.04, 1), (0.0, "0.0".into()));
        assert_eq!(rounded(2.449, 1).1, "2.4");
        assert_eq!(duration(45.2), "45 min");
        assert_eq!(duration(85.0), "1 h 25 min");
        assert_eq!(duration(120.0), "2 h");
        assert_eq!(capital("no_power"), "No power");
        assert_eq!(number("Battery", Some(78.4), 0, "%")["text"], "78%");
        assert_eq!(number("Range", Some(312.0), 0, "km")["text"], "312 km");
        assert_eq!(
            number("Range", None, 0, "km"),
            json!({ "label": "Range", "value": null, "unit": "km", "text": "—" })
        );
        assert_eq!(number("Power", Some(f64::NAN), 0, "kW")["value"], Value::Null);
        // each stat says when its value was said; none without a value
        assert_eq!(with_at(number("Battery temp", Some(21.04), 1, "°C"), Some(7))["at_ms"], 7);
        assert_eq!(with_at(number("Battery temp", Some(21.04), 1, "°C"), None)["text"], "21.0 °C");
        assert_eq!(with_at(number("Battery temp", None, 1, "°C"), Some(7))["at_ms"], Value::Null);
        // 2026-11-30 14:35 UTC is 15:35 in Oslo; the next day says its weekday
        let at = 1_796_049_300_000;
        assert_eq!(clock(at, at, "Europe/Oslo"), "15:35");
        assert_eq!(clock(at + 86_400_000, at, "Europe/Oslo"), "Tue 15:35");
        assert_eq!(clock(at, at, "Not/AZone"), "14:35");
    }
}
