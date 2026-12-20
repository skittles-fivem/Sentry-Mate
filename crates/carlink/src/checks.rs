//! The Pi's envelope checks (I.3) as one pure function over the Pi's state, in the exact order of I.3. SM's tests
//! run the same function as a fake Pi; the Pi mirrors it (vectors: `checks.json`).
//!
//! What the function does not do (the caller's part, in this order): persist `last_seq = seq` and the `received`
//! cache entry in one fsynced write for every outcome that [`Outcome::persists_seq`]; publish the signed result
//! (only the final for a refusal, `accepted` first otherwise); count the limits the owner set and record the `idem` only for
//! `Accept` (persisted before `accepted` is published).

use ed25519_dalek::VerifyingKey;
use serde_json::{Map, Value};

use crate::carcode::{self, CcRule, CodeResult};
use crate::enc;
use crate::envelope::{self, Kind};
use crate::json::{MAX_INT, uint};
use crate::keys;
use crate::registry::{self, Group, Name, Verb};

/// The Pi's state the checks read.
#[derive(Clone, Debug)]
pub struct Pi<'a> {
    /// The pinned SM key and its kid.
    pub sm_kid: &'a str,
    pub sm_pub: &'a VerifyingKey,
    /// The paired car slug and `vin_h`.
    pub car: &'a str,
    pub vin_h: &'a str,
    /// The persisted `last_seq` for `sm_kid`.
    pub last_seq: u64,
    /// The Pi's clock and whether it is NTP-synced.
    pub now_ms: u64,
    pub clock_synced: bool,
    /// "Accept commands from Sentry Mate".
    pub control_on: bool,
    /// The Pi's allowed groups (E.4 names; `basic` and `system` follow their own rules).
    pub allow: &'a [Group],
    /// The verbs this build supports; `None`: every registry verb.
    pub supported: Option<&'a [&'a str]>,
    /// "Require a car code for risky commands".
    pub car_code_switch: bool,
}

/// What the id cache holds for an id (D.5, I.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cached {
    /// Not in the cache: go on to the seq check.
    No,
    /// Received in this process, no signed result yet: silent drop (`in_progress`); the first delivery publishes.
    InProgress,
    /// This process, `accepted` cached, no final yet: re-publish `accepted`.
    Accepted,
    /// A final is cached: re-publish the final.
    Final,
    /// Received before this restart with no final (whether or not `accepted` was sent): the D.3 restart answer,
    /// then cached as the final.
    Orphaned,
}

/// The Pi's stateful answers, asked only when their check is reached.
pub trait Lookups {
    fn id_cache(&self, id: &str) -> Cached;
    /// Checks and updates a car-code slot (B.5; [`carcode::check`]).
    fn car_code(&mut self, slot: &str, code: &str, now_ms: u64) -> CodeResult;
    /// The limits the owner set (I.4) would allow this envelope (nothing counted here). Not asked for what no limit
    /// holds back ([`limited`]).
    fn caps_ok(&self, verb: &Verb, args: &Map<String, Value>) -> bool;
    /// The earlier id with the same `idem` whose record still blocks (`earlier_recv_ms + 600000 > now`, Pi receive
    /// times). Only accepted envelopes record an `idem` (D.5); refusals and I.3 `expired` record nothing.
    fn idem_earlier(&self, idem: &str) -> Option<String>;
    /// The serial executor is running a car command.
    fn executor_busy(&self) -> bool;
    /// The schedule-store queue (depth 8) is full.
    fn store_queue_full(&self) -> bool;
}

/// The outcome of the checks for one envelope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Silent drop, logged locally at most 1/min. The word says which check.
    Drop(&'static str),
    /// The id is cached: re-publish the latest cached signed result verbatim (D.5).
    Republish,
    /// The id was received before a restart with no final: answer the signed final `failed`/`internal`, "Pi restarted during the
    /// command; it may have happened" (D.3). Never run again.
    Restarted,
    /// The only result: a signed final with this status (`refused` or `expired`) and code. No `accepted`.
    Final { status: &'static str, code: String },
    /// Passed every check: publish `accepted`, then execute (`pi_only`: on the schedule-store queue).
    Accept { tier: u8, pi_only: bool },
}

impl Outcome {
    /// The caller persists `last_seq` and the `received` entry before acting (D.3).
    pub fn persists_seq(&self) -> bool {
        matches!(self, Outcome::Final { .. } | Outcome::Accept { .. })
    }

    fn refuse(code: &str) -> Outcome {
        Outcome::Final { status: "refused", code: code.to_string() }
    }
}

fn str_of<'a>(m: &'a Map<String, Value>, k: &str) -> Option<&'a str> {
    m.get(k).and_then(Value::as_str)
}

fn present<'a>(m: &'a Map<String, Value>, k: &str) -> Option<&'a Value> {
    m.get(k).filter(|v| !v.is_null())
}

/// The group check of I.3: `system` always; `basic` when any group other than `schedules` is allowed; any other
/// group when listed.
pub fn group_allowed(allow: &[Group], g: Group) -> bool {
    match g {
        Group::System => true,
        Group::Basic => {
            allow.iter().any(|a| !matches!(a, Group::Schedules | Group::Basic | Group::System | Group::Internal))
        }
        _ => allow.contains(&g),
    }
}

/// System verbs that pass the master switch (I.3 step 16, I.7) and are never busy: none touches the car or changes
/// trust.
pub const SWITCH_EXEMPT: [&str; 4] = ["ping", "cancel", "log-sync", "log-push-now"];

/// Whether a limit the owner set on the Pi may refuse it, and counts it (I.4): not a lock, what stops something, or what
/// the server sends by itself.
pub fn limited(verb: &Verb, args: &Map<String, Value>) -> bool {
    !SWITCH_EXEMPT.contains(&verb.name) && !registry::first(verb.name, args)
}

/// I.3 step 14a, the actor binding: `ping`, `cancel`, `log-sync` and `log-push-now` need `sys`, and `sys` is refused
/// with every other verb; `rotate-key` needs a `u-` actor (the acting admin); a `sched-` actor is refused with a
/// system verb, an S verb, or a tier-2 command (J.10).
pub fn actor_fits(verb: &Verb, tier: u8, actor: &str) -> bool {
    if SWITCH_EXEMPT.contains(&verb.name) {
        return actor == "sys";
    }
    if actor == "sys" {
        return false;
    }
    if verb.name == "rotate-key" {
        return actor.starts_with("u-");
    }
    !(actor.starts_with("sched-") && (verb.group == Group::System || verb.s_verb || tier == 2))
}

/// `cc` read strictly: an object with exactly `slot` (`^cc-[0-9a-f]{8}$`) and `code` (`^[0-9]{6}$`).
fn read_cc(v: &Value) -> Option<(&str, &str)> {
    let o = v.as_object()?;
    if o.len() != 2 {
        return None;
    }
    let slot = o.get("slot")?.as_str().filter(|s| carcode::is_slot_id(s))?;
    let code = o.get("code")?.as_str().filter(|c| enc::is_digits(c, 6))?;
    Some((slot, code))
}

/// I.3, from the raw MQTT payload that arrived on `…/req`.
pub fn check_req<L: Lookups>(pi: &Pi, l: &mut L, bytes: &[u8]) -> Outcome {
    // size, outer, t, kid, verify_strict, strict inner parse, v == 1
    let opened = match envelope::open(Kind::Req, bytes, pi.sm_kid, pi.sm_pub) {
        Ok(o) => o,
        Err(d) => return Outcome::Drop(d.code()),
    };
    let m = &opened.value;
    if str_of(m, "car") != Some(pi.car) {
        return Outcome::Drop("wrong_car");
    }
    if str_of(m, "vin_h") != Some(pi.vin_h) {
        return Outcome::Drop("wrong_vin_h");
    }
    let Some(id) = str_of(m, "id").filter(|i| enc::is_ulid(i)) else { return Outcome::Drop("bad_id") };
    let Some(seq) = m.get("seq").and_then(uint).filter(|s| (1..=MAX_INT as u64).contains(s)) else {
        return Outcome::Drop("bad_seq");
    };
    match l.id_cache(id) {
        Cached::InProgress => return Outcome::Drop("in_progress"),
        Cached::Accepted | Cached::Final => return Outcome::Republish,
        Cached::Orphaned => return Outcome::Restarted,
        Cached::No => {}
    }
    if seq <= pi.last_seq {
        return Outcome::Drop("old_seq");
    }
    // from here every outcome is a signed result
    if !pi.clock_synced {
        return Outcome::refuse("clock_unsynced");
    }
    let Some(issued) = m.get("issued_ms").and_then(uint) else { return Outcome::refuse("bad_args") };
    if issued > pi.now_ms.saturating_add(5000) {
        return Outcome::refuse("clock_skew");
    }
    let Some(deadline) = m.get("exec_deadline_ms").and_then(uint) else { return Outcome::refuse("bad_args") };
    if pi.now_ms > deadline {
        return Outcome::Final { status: "expired", code: "expired".into() };
    }
    let Some(verb_name) = str_of(m, "verb") else { return Outcome::refuse("bad_args") };
    let verb = match registry::classify(verb_name) {
        Name::Blocked => return Outcome::refuse("blocked_verb"),
        Name::Reserved | Name::Unknown | Name::Internal(_) => return Outcome::refuse("unknown_verb"),
        Name::Verb(v) => v,
    };
    if pi.supported.is_some_and(|s| !s.contains(&verb.name)) {
        return Outcome::refuse("unknown_verb");
    }
    if deadline <= issued || deadline - issued > u64::from(verb.window_s) * 1000 {
        return Outcome::refuse("bad_args");
    }
    let Some(actor) = str_of(m, "actor").filter(|a| keys::is_wire_actor(a)) else {
        return Outcome::refuse("bad_args");
    };
    let idem = match (actor == "sys", present(m, "idem")) {
        (true, None) => None,
        (false, Some(v)) => match v.as_str().filter(|i| enc::is_hex_of_len(i, 32)) {
            Some(i) => Some(i),
            None => return Outcome::refuse("bad_args"),
        },
        _ => return Outcome::refuse("bad_args"),
    };
    let Some(args) = m.get("args").and_then(Value::as_object) else { return Outcome::refuse("bad_args") };
    if registry::validate_args(verb, args).is_err() {
        return Outcome::refuse("bad_args");
    }
    let need = registry::tier(verb, args);
    match m.get("tier").and_then(Value::as_i64) {
        Some(t) if (0..=2).contains(&t) && t == i64::from(need) => {}
        Some(t) if (0..=2).contains(&t) && t < i64::from(need) => return Outcome::refuse("tier_too_low"),
        _ => return Outcome::refuse("bad_args"),
    }
    // step 14a: the actor fits the verb
    if !actor_fits(verb, need, actor) {
        return Outcome::refuse("bad_args");
    }
    let cc = match present(m, "cc") {
        None => None,
        Some(v) => match read_cc(v) {
            Some(c) => Some(c),
            None => return Outcome::refuse("bad_args"),
        },
    };
    let rule = carcode::cc_rule(need, cc.is_some(), pi.car_code_switch);
    if rule == CcRule::BadArgs {
        return Outcome::refuse("bad_args");
    }
    if !pi.control_on && !SWITCH_EXEMPT.contains(&verb.name) {
        return Outcome::refuse("control_off");
    }
    if !group_allowed(pi.allow, registry::group(verb, args)) {
        return Outcome::refuse("group_off");
    }
    match (rule, cc) {
        (CcRule::Verify, Some((slot, code))) => match l.car_code(slot, code, pi.now_ms) {
            CodeResult::Ok(_) => {}
            r => return Outcome::refuse(r.code()),
        },
        (CcRule::Needed, _) => return Outcome::refuse("car_code_needed"),
        _ => {}
    }
    if limited(verb, args) && !l.caps_ok(verb, args) {
        return Outcome::refuse("rate_limited");
    }
    if let Some(i) = idem
        && let Some(earlier) = l.idem_earlier(i)
    {
        return Outcome::refuse(&format!("duplicate_of:{earlier}"));
    }
    let pi_only = registry::pi_only(verb, args);
    let busy = if pi_only { l.store_queue_full() } else { !SWITCH_EXEMPT.contains(&verb.name) && l.executor_busy() };
    if busy {
        return Outcome::refuse("busy");
    }
    Outcome::Accept { tier: need, pi_only }
}

/// The whole `req` schema (what SM builds and its tests check): every field present with its type and format.
/// Returns the first bad field. (The Pi does not use this; it checks lazily in the I.3 order.)
pub fn req_shape(m: &Map<String, Value>) -> Result<(), &'static str> {
    if !str_of(m, "car").is_some_and(enc::is_car_slug) {
        return Err("car");
    }
    if !str_of(m, "vin_h").is_some_and(|v| enc::is_hex_of_len(v, 16)) {
        return Err("vin_h");
    }
    if !str_of(m, "id").is_some_and(enc::is_ulid) {
        return Err("id");
    }
    if !m.get("seq").and_then(uint).is_some_and(|s| (1..=MAX_INT as u64).contains(&s)) {
        return Err("seq");
    }
    if str_of(m, "verb").is_none() {
        return Err("verb");
    }
    if !m.get("args").is_some_and(Value::is_object) {
        return Err("args");
    }
    if !m.get("tier").and_then(Value::as_i64).is_some_and(|t| (0..=2).contains(&t)) {
        return Err("tier");
    }
    for k in ["issued_ms", "exec_deadline_ms"] {
        if m.get(k).and_then(uint).is_none() {
            return Err(if k == "issued_ms" { "issued_ms" } else { "exec_deadline_ms" });
        }
    }
    let actor = str_of(m, "actor").unwrap_or_default();
    if !keys::is_wire_actor(actor) {
        return Err("actor");
    }
    match present(m, "idem") {
        None if actor == "sys" => {}
        Some(v) if actor != "sys" && v.as_str().is_some_and(|i| enc::is_hex_of_len(i, 32)) => {}
        _ => return Err("idem"),
    }
    if let Some(cc) = present(m, "cc")
        && read_cc(cc).is_none()
    {
        return Err("cc");
    }
    Ok(())
}
