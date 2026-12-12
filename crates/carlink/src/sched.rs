//! Schedules (S, B.1a): the `days` bitmask, °C/°F in deci-degrees, `lat`/`lon` normalisation and tolerance, the
//! `sched` message's schema, and SM's S.4 mirror rules.

use serde_json::{Map, Value};

use crate::enc::{self, ItemId};
use crate::registry::{self, ArgError};

/// `days`: bit 0 = Sunday … bit 6 = Saturday.
pub const DAY_NAMES: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

/// The protocol's `days_of_week` for a `days` value: the same bits (Sunday = bit 0). See the README: the Pi team
/// confirms this against vehicle-command before shipping.
pub fn days_to_protocol(days: u8) -> i32 {
    i32::from(days & 0x7f)
}

/// Whether a window `start..end` (minutes after local midnight, `end < start` crossing midnight) with `days` is
/// active at `minute` of `weekday` (0 = Sunday), all in the item's own zone. The day bit names the day the window
/// starts; `start` is inside the window, `end` is not.
pub fn days_active(days: u8, start: u16, end: u16, weekday: u8, minute: u16) -> bool {
    let on = |d: u8| days & (1 << (d % 7)) != 0;
    if start < end {
        on(weekday) && (start..end).contains(&minute)
    } else {
        (on(weekday) && minute >= start) || (on((weekday + 6) % 7) && minute < end)
    }
}

/// `n / d` rounded half away from zero (`d > 0`), exactly.
fn div_round_half_away(n: i64, d: i64) -> i64 {
    let q = n.abs() / d;
    let r = n.abs() % d;
    let m = if 2 * r >= d { q + 1 } else { q };
    if n < 0 { -m } else { m }
}

/// Whole °F for a deci-°C value: round_half_away(dc × 9 / 50 + 32) (the same as `f64::round` on that value).
pub fn f_from_dc(dc: i64) -> i64 {
    div_round_half_away(dc * 9 + 1600, 50)
}

/// Deci-°C for whole °F: round_half_away((°F − 32) × 50 / 9).
pub fn dc_from_f(f: i64) -> i64 {
    div_round_half_away((f - 32) * 50, 9)
}

/// The Pi's normalisation of a car coordinate (S.2): the car's 32-bit float degrees, widened exactly to f64,
/// × 10^6 in f64, rounded half away from zero (`f64::round`).
pub fn micro_degrees(deg: f32) -> i64 {
    (f64::from(deg) * 1_000_000.0).round() as i64
}

/// The S.2 tolerance: two normalised coordinates are equal when they differ by at most 20 micro-degrees.
pub const LATLON_TOLERANCE: i64 = 20;

pub fn latlon_equal(a: i64, b: i64) -> bool {
    (a - b).abs() <= LATLON_TOLERANCE
}

/// At most this many `battery_heat` items in a `sched` message (S.2); 64 items in all.
pub const MAX_BATTERY_HEAT: usize = 20;

/// The longest schedule name (B.1a "Names"), in scalar values.
pub const MAX_NAME: usize = 40;

/// A car schedule's `name` as the Pi publishes it (S.2 "Car field values"): every Cc, Cf, U+2028 and U+2029
/// removed, then cut to [`MAX_NAME`] scalar values; `None` (no `name` key, "Unnamed") when nothing or only
/// White_Space is left. The result always passes the S.3 name rule.
pub fn normalise_car_name(name: &str) -> Option<String> {
    let kept: String = name
        .chars()
        .filter(|c| !(c.is_control() || registry::is_format_char(*c) || matches!(c, '\u{2028}' | '\u{2029}')))
        .take(MAX_NAME)
        .collect();
    (!kept.chars().all(char::is_whitespace)).then_some(kept)
}

/// The keys every `sched` item has besides its type's fields.
const ITEM_COMMON: [&str; 5] = ["id", "type", "ver", "origin", "at_ms"];
const ORIGINS: [&str; 4] = ["pi", "car", "app", "sm"];

/// Why a `sched` payload is refused (the whole message is dropped, G.6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchedError {
    pub field: String,
    pub why: &'static str,
}

fn err(field: impl Into<String>, why: &'static str) -> SchedError {
    SchedError { field: field.into(), why }
}

fn uint_at(m: &Map<String, Value>, k: &str, min: u64) -> Result<u64, SchedError> {
    match m.get(k).and_then(crate::json::uint) {
        Some(n) if n >= min => Ok(n),
        Some(_) => Err(err(k, "out_of_range")),
        None => Err(err(k, "missing_or_not_an_integer")),
    }
}

/// Checks a `sched` payload (S.2) after the D.1 checks: the fields, `car_read`, and every item (S.3 field rules,
/// common keys, id/type agreement, item `ver` ≤ list `ver`, order, limits). Unknown top-level keys are ignored;
/// item keys are exactly the common keys plus the type's fields.
pub fn check_sched(m: &Map<String, Value>) -> Result<(), SchedError> {
    for k in ["car", "vin_h", "pi_kid", "origin", "tz"] {
        if m.get(k).and_then(Value::as_str).is_none() {
            return Err(err(k, "missing_or_not_a_string"));
        }
    }
    let s = |k: &str| m.get(k).and_then(Value::as_str).unwrap_or_default();
    if !enc::is_car_slug(s("car")) {
        return Err(err("car", "bad_slug"));
    }
    if !enc::is_hex_of_len(s("vin_h"), 16) || !enc::is_hex_of_len(s("pi_kid"), 16) {
        return Err(err("vin_h/pi_kid", "bad_hex"));
    }
    if !ORIGINS.contains(&s("origin")) {
        return Err(err("origin", "not_in_list"));
    }
    if !enc::is_tz(s("tz")) {
        return Err(err("tz", "bad_tz"));
    }
    uint_at(m, "n", 1)?;
    let ver = uint_at(m, "ver", 1)?;
    uint_at(m, "pi_ms", 0)?;
    uint_at(m, "at_ms", 0)?;
    let shared = m.get("shared").and_then(Value::as_bool).ok_or_else(|| err("shared", "missing_or_not_a_bool"))?;
    let items = m.get("items").and_then(Value::as_array).ok_or_else(|| err("items", "missing_or_not_an_array"))?;
    let car_read = m.get("car_read").filter(|v| !v.is_null());
    // how many of the Pi's own schedules fail S.3 and were left out of `items`
    let pi_invalid = m.get("pi_invalid").filter(|v| !v.is_null());
    if !shared {
        if !items.is_empty() {
            return Err(err("items", "not_empty_while_not_shared"));
        }
        if car_read.is_some() {
            return Err(err("car_read", "present_while_not_shared"));
        }
        if pi_invalid.is_some() {
            return Err(err("pi_invalid", "present_while_not_shared"));
        }
        return Ok(());
    }
    if pi_invalid.is_some_and(|v| crate::json::uint(v).is_none_or(|n| n == 0)) {
        return Err(err("pi_invalid", "out_of_range"));
    }
    let cr = car_read.and_then(Value::as_object).ok_or_else(|| err("car_read", "missing_or_not_an_object"))?;
    let state = cr.get("state").and_then(Value::as_str).unwrap_or_default();
    if !["ok", "asleep", "no_ble", "failed", "never"].contains(&state) {
        return Err(err("car_read.state", "not_in_list"));
    }
    match (state, cr.get("ok_ms").filter(|v| !v.is_null())) {
        ("never", Some(_)) => return Err(err("car_read.ok_ms", "present_when_never")),
        ("never", None) => {}
        (_, None) => return Err(err("car_read.ok_ms", "missing")),
        (_, Some(v)) if crate::json::uint(v).is_none() => return Err(err("car_read.ok_ms", "not_an_integer")),
        _ => {}
    }
    if let Some(v) = cr.get("unaddressable").filter(|v| !v.is_null())
        && crate::json::uint(v).is_none_or(|n| n == 0)
    {
        return Err(err("car_read.unaddressable", "out_of_range"));
    }
    if let Some(v) = cr.get("truncated").filter(|v| !v.is_null())
        && !v.is_boolean()
    {
        return Err(err("car_read.truncated", "not_a_bool"));
    }
    if items.len() > 64 {
        return Err(err("items", "more_than_64"));
    }
    let mut prev: Option<ItemId> = None;
    let (mut heat, mut wu) = (0, 0);
    for (i, it) in items.iter().enumerate() {
        let f = |w| err(format!("items[{i}]"), w);
        let o = it.as_object().ok_or_else(|| f("not_an_object"))?;
        let id = o.get("id").and_then(Value::as_str).and_then(ItemId::parse).ok_or_else(|| f("bad_id"))?;
        if o.get("type").and_then(Value::as_str) != Some(id.item_type()) {
            return Err(f("type_does_not_match_id"));
        }
        let iv = o.get("ver").and_then(crate::json::uint).ok_or_else(|| f("bad_ver"))?;
        if !(1..=ver).contains(&iv) {
            return Err(f("item_ver_out_of_range"));
        }
        if !o.get("origin").and_then(Value::as_str).is_some_and(|x| ORIGINS.contains(&x)) {
            return Err(f("bad_origin"));
        }
        if o.get("at_ms").and_then(crate::json::uint).is_none() {
            return Err(f("bad_at_ms"));
        }
        registry::validate_item_fields(id.item_type(), o, &ITEM_COMMON)
            .map_err(|ArgError { field, why }| err(format!("items[{i}].{field}"), why))?;
        if prev.is_some_and(|p| p >= id) {
            return Err(f("out_of_order"));
        }
        prev = Some(id);
        match id {
            ItemId::BatteryHeat(_) => heat += 1,
            ItemId::Warmup => wu += 1,
            _ => {}
        }
    }
    if heat > MAX_BATTERY_HEAT {
        return Err(err("items", "more_than_20_battery_heat"));
    }
    if wu != 1 {
        return Err(err("items", "wu_missing"));
    }
    Ok(())
}

/// SM's per-car S.4 state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mirror {
    pub last_n: u64,
    pub last_ver: u64,
    /// The stored mirror: `shared`, `tz`, `items` of the accepted message; `None` when none is stored.
    pub stored: Option<(bool, String, Vec<Value>)>,
}

/// What S.4 does with a verified, valid `sched` message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MirrorAction {
    /// Accept: replace the mirror wholesale, set `last_n`/`last_ver` (while schedules are off on SM: only the marks).
    Accept,
    /// Silent drop (an old retained copy or a duplicate).
    Drop,
    /// Ignore and write `car-sched-version-conflict`.
    Conflict,
}

impl MirrorAction {
    pub fn word(self) -> &'static str {
        match self {
            MirrorAction::Accept => "accept",
            MirrorAction::Drop => "drop",
            MirrorAction::Conflict => "conflict",
        }
    }
}

/// The S.4 rules. `n`, `ver`, `shared`, `tz`, `items` are the message's.
pub fn mirror_action(m: &Mirror, n: u64, ver: u64, shared: bool, tz: &str, items: &[Value]) -> MirrorAction {
    match &m.stored {
        Some((s_shared, s_tz, s_items)) => {
            if n <= m.last_n {
                return MirrorAction::Drop;
            }
            if ver > m.last_ver
                || (ver == m.last_ver && *s_shared == shared && s_tz == tz && s_items.as_slice() == items)
            {
                MirrorAction::Accept
            } else {
                MirrorAction::Conflict
            }
        }
        None => {
            if n >= m.last_n && ver >= m.last_ver {
                MirrorAction::Accept
            } else if n < m.last_n {
                MirrorAction::Drop
            } else {
                MirrorAction::Conflict
            }
        }
    }
}
