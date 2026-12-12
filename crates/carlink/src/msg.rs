//! The payloads of D.2 to D.9: builders for what each side sends, and the schema checks the receiver runs after
//! the D.1 checks (strict parse, `v == 1`). Unknown top-level keys are ignored everywhere (D.1); unknown `args`
//! keys are refused by the registry; `sched` items take only their own keys (see [`crate::sched`]).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::enc;
use crate::json::{MAX_INT, uint};

/// `cc` in a T2 `req`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cc {
    pub slot: String,
    pub code: String,
}

/// A command payload (`t:"req"`, D.2), as SM builds it. Serialised in this field order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Req {
    pub v: u8,
    pub car: String,
    pub vin_h: String,
    pub id: String,
    pub seq: u64,
    pub verb: String,
    pub args: Map<String, Value>,
    pub tier: u8,
    pub issued_ms: u64,
    pub exec_deadline_ms: u64,
    pub actor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idem: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cc: Option<Cc>,
}

impl Req {
    pub fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }
}

/// Result statuses (D.6).
pub const STATUSES: [&str; 6] = ["accepted", "done", "refused", "failed", "expired", "cancelled"];

/// The closed set of codes per status (D.6). `duplicate_of:<ULID>` is a refused code too.
pub fn codes_of(status: &str) -> &'static [&'static str] {
    match status {
        "accepted" => &["ok"],
        "done" => &["ok", "already"],
        "refused" => &[
            "control_off",
            "group_off",
            "blocked_verb",
            "unknown_verb",
            "bad_args",
            "tier_too_low",
            "car_code_needed",
            "car_code_wrong",
            "car_code_locked",
            "rate_limited",
            "busy",
            "not_in_park",
            "gear_unknown",
            "precondition",
            "car_refused",
            "clock_unsynced",
            "clock_skew",
            "changed_on_pi",
        ],
        "failed" => &["ble_down", "no_session", "wake_failed", "timeout", "ble_error", "internal"],
        "expired" => &["expired"],
        "cancelled" => &["cancelled"],
        _ => &[],
    }
}

/// The code as SM stores it: the code when it is in the status's closed set, else `"other"`.
pub fn stored_code<'a>(status: &str, code: &'a str) -> &'a str {
    let dup = status == "refused" && code.strip_prefix("duplicate_of:").is_some_and(enc::is_ulid);
    if dup || codes_of(status).contains(&code) { code } else { "other" }
}

/// A schema refusal (the message is dropped and counted; nothing of it is stored).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaError {
    pub field: String,
    pub why: &'static str,
}

fn err(field: &str, why: &'static str) -> SchemaError {
    SchemaError { field: field.to_string(), why }
}

fn get<'a>(m: &'a Map<String, Value>, k: &str) -> Option<&'a Value> {
    m.get(k).filter(|v| !v.is_null())
}

fn need_str<'a>(m: &'a Map<String, Value>, k: &str) -> Result<&'a str, SchemaError> {
    get(m, k).and_then(Value::as_str).ok_or_else(|| err(k, "missing_or_not_a_string"))
}

fn need_uint(m: &Map<String, Value>, k: &str, lo: u64) -> Result<u64, SchemaError> {
    match get(m, k).and_then(uint) {
        Some(n) if n >= lo => Ok(n),
        Some(_) => Err(err(k, "out_of_range")),
        None => Err(err(k, "missing_or_not_a_non_negative_integer")),
    }
}

fn need_bool(m: &Map<String, Value>, k: &str) -> Result<bool, SchemaError> {
    get(m, k).and_then(Value::as_bool).ok_or_else(|| err(k, "missing_or_not_a_bool"))
}

fn opt_bool(m: &Map<String, Value>, k: &str) -> Result<(), SchemaError> {
    match get(m, k) {
        None => Ok(()),
        Some(v) if v.is_boolean() => Ok(()),
        Some(_) => Err(err(k, "not_a_bool")),
    }
}

fn opt_uint(m: &Map<String, Value>, k: &str) -> Result<(), SchemaError> {
    match get(m, k) {
        None => Ok(()),
        Some(v) if uint(v).is_some() => Ok(()),
        Some(_) => Err(err(k, "not_a_non_negative_integer")),
    }
}

fn car(m: &Map<String, Value>) -> Result<(), SchemaError> {
    if enc::is_car_slug(need_str(m, "car")?) { Ok(()) } else { Err(err("car", "bad_slug")) }
}

fn hex16(m: &Map<String, Value>, k: &str) -> Result<(), SchemaError> {
    if enc::is_hex_of_len(need_str(m, k)?, 16) { Ok(()) } else { Err(err(k, "bad_hex")) }
}

/// `conn`: base64url of 12 bytes (16 characters).
pub fn is_conn(text: &str) -> bool {
    text.len() == 16 && enc::b64url_decode(text).is_some_and(|b| b.len() == 12)
}

/// A `before`/`after` value (D.6): bool, an integer (D.1: these are not among the fields that may be negative, so
/// 0..=2^53−1), a short enum string, or null.
pub fn state_value_ok(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(_) => true,
        Value::Number(n) => n.as_i64().is_some_and(|x| (0..=MAX_INT).contains(&x)),
        Value::String(s) => {
            (1..=16).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        }
        _ => false,
    }
}

/// SM's filter of `before`/`after` (D.6): keys only from the verb's whitelist, values only of the allowed types;
/// anything else (a negative integer included) is dropped, not a refusal of the result.
pub fn filter_state(verb: &str, state: &Map<String, Value>) -> Map<String, Value> {
    let keys = crate::registry::row(verb).map(|r| r.state_keys).unwrap_or(&[]);
    state
        .iter()
        .filter(|(k, v)| keys.contains(&k.as_str()) && state_value_ok(v))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// Whether a result of this status and code may carry `sched` (D.6): `done`, or `refused` with `changed_on_pi`.
/// On every other result `sched` is ignored: never checked, never a refusal, dropped.
pub fn sched_allowed(status: &str, code: &str) -> bool {
    status == "done" || (status == "refused" && code == "changed_on_pi")
}

/// The `sched` SM keeps from a result that passed [`check_res`], for the verb of the command it answers (SM knows
/// it from the `id`): only for `sched-add`, `sched-edit`, `sched-delete` and `warmup-set` (not `warmup-test-*`),
/// and only where [`sched_allowed`]; anything else is dropped (D.6).
pub fn res_sched<'a>(verb: &str, m: &'a Map<String, Value>) -> Option<&'a Map<String, Value>> {
    let s_verb = ["sched-add", "sched-edit", "sched-delete", "warmup-set"].contains(&verb);
    let status = get(m, "status").and_then(Value::as_str).unwrap_or("");
    let code = get(m, "code").and_then(Value::as_str).unwrap_or("");
    if s_verb && sched_allowed(status, code) { get(m, "sched").and_then(Value::as_object) } else { None }
}

/// D.6 result schema.
pub fn check_res(m: &Map<String, Value>) -> Result<(), SchemaError> {
    car(m)?;
    if !enc::is_ulid(need_str(m, "id")?) {
        return Err(err("id", "bad_ulid"));
    }
    let seq = need_uint(m, "seq", 1)?;
    if seq > MAX_INT as u64 {
        return Err(err("seq", "out_of_range"));
    }
    let status = need_str(m, "status")?;
    if !STATUSES.contains(&status) {
        return Err(err("status", "not_in_list"));
    }
    let code = need_str(m, "code")?;
    if let Some(v) = get(m, "msg")
        && !v.is_string()
    {
        return Err(err("msg", "not_a_string"));
    }
    need_uint(m, "at_ms", 0)?;
    let final_keys = ["took_ms", "woke", "attempts", "before", "after", "log_n"];
    if status == "accepted" {
        if let Some(k) = final_keys.iter().find(|k| get(m, k).is_some()) {
            return Err(err(k, "not_on_accepted"));
        }
        return Ok(());
    }
    need_uint(m, "took_ms", 0)?;
    need_bool(m, "woke")?;
    need_uint(m, "attempts", 0)?;
    need_uint(m, "log_n", 1)?;
    for k in ["before", "after"] {
        get(m, k).and_then(Value::as_object).ok_or_else(|| err(k, "missing_or_not_an_object"))?;
    }
    if sched_allowed(status, code)
        && let Some(s) = get(m, "sched")
    {
        let s = s.as_object().ok_or_else(|| err("sched", "not_an_object"))?;
        need_uint(s, "ver", 1).map_err(|e| err("sched.ver", e.why))?;
        if enc::ItemId::parse(need_str(s, "item")?).is_none() {
            return Err(err("sched.item", "bad_item_id"));
        }
        if let Some(rb) = get(s, "read_back") {
            if rb.as_bool() != Some(false) {
                return Err(err("sched.read_back", "only_false"));
            }
            if status != "done" {
                return Err(err("sched.read_back", "only_on_done"));
            }
        }
    }
    Ok(())
}

/// Status `warmup.state` values (S.5).
pub const WARMUP_STATES: &[&str] = &[
    "off",
    "not_configured",
    "no_data",
    "unplugged",
    "not_in_park",
    "outside_window",
    "waiting",
    "heating",
    "cooldown",
    "done",
    "error",
];

/// D.7 status schema. Required: everything of the D.7 example except `prev_conn`, `rssi`, `busy`, `warmup`,
/// `sched_ver`, `relock_s`. Inside `vehicle`, every value may be `null` (unknown), and `bcs` may be `null` (never read).
pub fn check_status(m: &Map<String, Value>) -> Result<(), SchemaError> {
    car(m)?;
    for k in ["vin_h", "pi_kid", "sm_kid"] {
        hex16(m, k)?;
    }
    if !is_conn(need_str(m, "conn")?) {
        return Err(err("conn", "bad_conn"));
    }
    if let Some(p) = get(m, "prev_conn")
        && !p.as_str().is_some_and(is_conn)
    {
        return Err(err("prev_conn", "bad_conn"));
    }
    need_uint(m, "n", 1)?;
    need_uint(m, "pi_ms", 0)?;
    need_bool(m, "clock_synced")?;
    need_bool(m, "control_on")?;
    need_bool(m, "car_code_required")?;
    let allow = get(m, "allow").and_then(Value::as_array).ok_or_else(|| err("allow", "missing_or_not_an_array"))?;
    if !allow.iter().all(|g| g.as_str().and_then(crate::registry::Group::from_allow_name).is_some()) {
        return Err(err("allow", "unknown_group"));
    }
    let ble = need_str(m, "ble")?;
    if !["connected", "connecting", "no_key", "adapter_off", "error"].contains(&ble) {
        return Err(err("ble", "not_in_list"));
    }
    if let Some(r) = get(m, "rssi")
        && r.as_i64().is_none()
    {
        return Err(err("rssi", "not_an_integer"));
    }
    let session = get(m, "session").and_then(Value::as_object).ok_or_else(|| err("session", "missing"))?;
    need_bool(session, "vcsec")?;
    need_bool(session, "infotainment")?;
    let veh = get(m, "vehicle").and_then(Value::as_object).ok_or_else(|| err("vehicle", "missing"))?;
    opt_bool(veh, "asleep")?;
    opt_bool(veh, "user_present")?;
    match get(veh, "gear") {
        None => {
            if get(veh, "gear_age_ms").is_some() {
                return Err(err("vehicle.gear_age_ms", "present_without_gear"));
            }
        }
        Some(g) => {
            if !g.as_str().is_some_and(|g| ["P", "R", "N", "D", "SNA"].contains(&g)) {
                return Err(err("vehicle.gear", "not_in_list"));
            }
            need_uint(veh, "gear_age_ms", 0)?;
        }
    }
    if let Some(bcs) = get(veh, "bcs") {
        let bcs = bcs.as_object().ok_or_else(|| err("vehicle.bcs", "not_an_object"))?;
        for k in ["locked", "frunk_open", "trunk_open", "charge_port_open"] {
            opt_bool(bcs, k)?;
        }
        if let Some(d) = get(bcs, "doors_open")
            && !uint(d).is_some_and(|d| d <= 15)
        {
            return Err(err("vehicle.bcs.doors_open", "out_of_range"));
        }
        need_uint(bcs, "age_ms", 0)?;
    }
    if let Some(b) = get(m, "busy") {
        let b = b.as_object().ok_or_else(|| err("busy", "not_an_object"))?;
        if !enc::is_ulid(need_str(b, "id")?) {
            return Err(err("busy.id", "bad_ulid"));
        }
        need_str(b, "verb")?;
    }
    need_uint(m, "last_seq", 0)?;
    need_uint(m, "access_used_hour", 0)?;
    if need_uint(m, "car_code_slots", 0)? > crate::carcode::MAX_SLOTS as u64 {
        return Err(err("car_code_slots", "out_of_range"));
    }
    let verbs = get(m, "verbs").and_then(Value::as_array).ok_or_else(|| err("verbs", "missing_or_not_an_array"))?;
    if !verbs.iter().all(Value::is_string) {
        return Err(err("verbs", "not_strings"));
    }
    if need_str(m, "version")?.chars().count() > 32 {
        return Err(err("version", "too_long"));
    }
    need_uint(m, "log_n", 0)?;
    opt_uint(m, "sched_ver")?;
    if let Some(r) = get(m, "relock_s")
        && !uint(r).is_some_and(|r| (30..=300).contains(&r))
    {
        return Err(err("relock_s", "out_of_range"));
    }
    if let Some(w) = get(m, "warmup") {
        let w = w.as_object().ok_or_else(|| err("warmup", "not_an_object"))?;
        let state = need_str(w, "state")?;
        if !WARMUP_STATES.contains(&state) {
            return Err(err("warmup.state", "not_in_list"));
        }
        need_bool(w, "test")?;
        // S.5: `how` is the method in use while heating, absent otherwise
        match (state, get(w, "how")) {
            ("heating", Some(h)) if h.as_str().is_some_and(|h| crate::registry::HOW.contains(&h)) => {}
            ("heating", Some(_)) => return Err(err("warmup.how", "not_in_list")),
            ("heating", None) => return Err(err("warmup.how", "missing_while_heating")),
            (_, Some(_)) => return Err(err("warmup.how", "only_while_heating")),
            (_, None) => {}
        }
        // S.5: `msg` (the Pi's error text, at most 200 scalar values) only with `state` `error`
        match (state, get(w, "msg")) {
            ("error", Some(t)) if t.as_str().is_some_and(|t| t.chars().count() <= 200) => {}
            ("error", Some(t)) if t.is_string() => return Err(err("warmup.msg", "too_long")),
            ("error", Some(_)) => return Err(err("warmup.msg", "not_a_string")),
            (_, Some(_)) => return Err(err("warmup.msg", "only_on_error")),
            (_, None) => {}
        }
        for k in ["pack_min_dc", "pack_max_dc"] {
            if let Some(t) = get(w, k)
                && t.as_i64().is_none()
            {
                return Err(err(k, "not_an_integer"));
            }
        }
        need_bool(w, "in_window")?;
        opt_bool(w, "plugged_in")?;
        // S.5: a Stop holds automatic heating back until the next window
        opt_bool(w, "held")?;
        need_uint(w, "since_ms", 0)?;
        opt_uint(w, "age_ms")?;
    }
    Ok(())
}

/// The will payload (C.1): `{v, car, conn, online:false}`.
pub fn check_will(m: &Map<String, Value>) -> Result<(), SchemaError> {
    car(m)?;
    if !is_conn(need_str(m, "conn")?) {
        return Err(err("conn", "bad_conn"));
    }
    if get(m, "online").and_then(Value::as_bool) != Some(false) {
        return Err(err("online", "must_be_false"));
    }
    Ok(())
}

/// The log batch payload (D.8): `{v, car, first_n, entries:[1..=20 base64url strings]}`. The entries themselves
/// are checked by [`crate::log::check_batch`].
pub fn check_log(m: &Map<String, Value>) -> Result<(), SchemaError> {
    car(m)?;
    need_uint(m, "first_n", 1)?;
    let e = get(m, "entries").and_then(Value::as_array).ok_or_else(|| err("entries", "missing_or_not_an_array"))?;
    if e.is_empty() || e.len() > crate::log::MAX_BATCH || !e.iter().all(Value::is_string) {
        return Err(err("entries", "bad_entries"));
    }
    Ok(())
}

/// The schema check of any verified payload by its type.
pub fn check(kind: crate::envelope::Kind, m: &Map<String, Value>) -> Result<(), SchemaError> {
    use crate::envelope::Kind;
    match kind {
        Kind::Req => crate::checks::req_shape(m).map_err(|f| err(f, "bad_req")),
        Kind::Res => check_res(m),
        Kind::Status => check_status(m),
        Kind::Log => check_log(m),
        Kind::Sched => crate::sched::check_sched(m).map_err(|e| SchemaError { field: e.field, why: e.why }),
        Kind::Will => check_will(m),
    }
}
