//! Shared by the vector tests: the one function that computes a case's `out` from its `in` (the generator and
//! the checker both use it), the fixed test keys, and a little mod-L arithmetic to craft the Ed25519 edge cases.
#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used, dead_code)]

use carlink::carcode::{self, Slot};
use carlink::checks::{self, Cached, Lookups, Outcome, Pi};
use carlink::enc;
use carlink::envelope::{self, Kind};
use carlink::keys::{self, Side};
use carlink::park::{self, Bcs, Drive, Read};
use carlink::pilogs::{self, Marks, PartHead, Refused, Verdict};
use carlink::registry::{self, Group, Name};
use carlink::sched::{self, Mirror};
use carlink::{json, log, msg};
use ed25519_dalek::{Signature, SigningKey, Verifier, VerifyingKey};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// The test keys: fixed 32-byte seeds, never real keys.
pub const SM_SEED: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
pub const PI_SEED: &str = "202122232425262728292a2b2c2d2e2f303132333435363738393a3b3c3d3e3f";
pub const SM2_SEED: &str = "404142434445464748494a4b4c4d4e4f505152535455565758595a5b5c5d5e5f";
/// The actor secret of the vectors (`.carlink/actor-secret` stand-in).
pub const ACTOR_SECRET: &str = "a0a1a2a3a4a5a6a7a8a9aaabacadaeafb0b1b2b3b4b5b6b7b8b9babbbcbdbebf";
/// A made-up VIN (maker `XP7`, no real car's).
pub const VIN: &str = "XP7YGCEK0RB000042";
/// RFC 6238's SHA-1 test secret ("12345678901234567890").
pub const CC_SECRET: &str = "3132333435363738393031323334353637383930";

pub fn seed(hex: &str) -> [u8; 32] {
    enc::hex_decode(hex).unwrap().try_into().unwrap()
}

pub fn key(name: &str) -> SigningKey {
    SigningKey::from_bytes(&seed(match name {
        "sm" => SM_SEED,
        "pi" => PI_SEED,
        "sm2" => SM2_SEED,
        _ => panic!("no key {name}"),
    }))
}

pub fn pub_of(name: &str) -> [u8; 32] {
    key(name).verifying_key().to_bytes()
}

pub fn kid_of(name: &str) -> String {
    keys::kid(&pub_of(name))
}

pub fn vin_h() -> String {
    keys::vin_h(VIN).unwrap()
}

pub fn obj(v: &Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_else(|| panic!("no string {k} in {v}"))
}

fn u(v: &Value, k: &str) -> u64 {
    v.get(k).and_then(Value::as_u64).unwrap_or_else(|| panic!("no uint {k} in {v}"))
}

fn i(v: &Value, k: &str) -> i64 {
    v.get(k).and_then(Value::as_i64).unwrap_or_else(|| panic!("no int {k} in {v}"))
}

/// The bytes of an input given as `text` (UTF-8) or `hex`.
pub fn bytes_of(v: &Value) -> Vec<u8> {
    if let Some(t) = v.get("text").and_then(Value::as_str) {
        return t.as_bytes().to_vec();
    }
    enc::hex_decode(s(v, "hex")).unwrap()
}

// --- mod L (the Ed25519 group order), for crafting signatures ---------------------------------------------------

/// L = 2^252 + 27742317777372353535851937790883648493, little-endian 64-bit limbs.
const L: [u64; 5] = [0x5812631a5cf5d3ed, 0x14def9dea2f79cd6, 0, 0x1000000000000000, 0];

fn ge(a: &[u64; 5], b: &[u64; 5]) -> bool {
    for (x, y) in a.iter().zip(b).rev() {
        if x != y {
            return x > y;
        }
    }
    true
}

fn add(a: &[u64; 5], b: &[u64; 5]) -> [u64; 5] {
    let mut r = [0u64; 5];
    let mut c = 0u128;
    for ((o, x), y) in r.iter_mut().zip(a).zip(b) {
        let s = u128::from(*x) + u128::from(*y) + c;
        *o = s as u64;
        c = s >> 64;
    }
    r
}

fn sub(a: &[u64; 5], b: &[u64; 5]) -> [u64; 5] {
    let mut r = [0u64; 5];
    let mut borrow = 0i128;
    for ((o, x), y) in r.iter_mut().zip(a).zip(b) {
        let d = i128::from(*x) - i128::from(*y) - borrow;
        if d < 0 {
            *o = (d + (1i128 << 64)) as u64;
            borrow = 1;
        } else {
            *o = d as u64;
            borrow = 0;
        }
    }
    r
}

fn bit(bytes: &[u8], n: usize) -> bool {
    bytes[n / 8] >> (n % 8) & 1 == 1
}

/// A little-endian number of any length, mod L.
pub fn mod_l(bytes: &[u8]) -> [u64; 5] {
    let mut r = [0u64; 5];
    for n in (0..bytes.len() * 8).rev() {
        r = add(&r, &r);
        if bit(bytes, n) {
            r = add(&r, &[1, 0, 0, 0, 0]);
        }
        if ge(&r, &L) {
            r = sub(&r, &L);
        }
    }
    r
}

/// a × b mod L.
pub fn mul_mod_l(a: &[u64; 5], b: &[u8]) -> [u64; 5] {
    let mut r = [0u64; 5];
    for n in (0..b.len() * 8).rev() {
        r = add(&r, &r);
        if ge(&r, &L) {
            r = sub(&r, &L);
        }
        if bit(b, n) {
            r = add(&r, a);
            if ge(&r, &L) {
                r = sub(&r, &L);
            }
        }
    }
    r
}

pub fn to_bytes32(x: &[u64; 5]) -> [u8; 32] {
    let mut o = [0u8; 32];
    for (chunk, limb) in o.as_chunks_mut::<8>().0.iter_mut().zip(x) {
        chunk.copy_from_slice(&limb.to_le_bytes());
    }
    o
}

pub fn from_bytes32(b: &[u8; 32]) -> [u64; 5] {
    let mut r = [0u64; 5];
    for (limb, chunk) in r.iter_mut().zip(b.as_chunks::<8>().0) {
        *limb = u64::from_le_bytes(*chunk);
    }
    r
}

/// The clamped secret scalar of a seed (RFC 8032 5.1.5).
pub fn secret_scalar(seed: &[u8; 32]) -> [u8; 32] {
    let h = sha2::Sha512::digest(seed);
    let mut a: [u8; 32] = h[..32].try_into().unwrap();
    a[0] &= 248;
    a[31] &= 127;
    a[31] |= 64;
    a
}

/// A signature with a chosen R encoding over `msg` for the key of `seed`: S = H(R ‖ A ‖ M) · a mod L. With R an
/// encoding of the identity this satisfies the cofactorless equation [S]B = R + [k]A, so only the strict checks
/// (small-order R, canonical R) refuse it.
pub fn sig_with_r(seed_bytes: &[u8; 32], r: &[u8; 32], msg: &[u8]) -> [u8; 64] {
    let a_pub = SigningKey::from_bytes(seed_bytes).verifying_key().to_bytes();
    let mut h = sha2::Sha512::new();
    h.update(r);
    h.update(a_pub);
    h.update(msg);
    let k = mod_l(&h.finalize());
    let s = mul_mod_l(&k, &secret_scalar(seed_bytes));
    let mut sig = [0u8; 64];
    sig[..32].copy_from_slice(r);
    sig[32..].copy_from_slice(&to_bytes32(&s));
    sig
}

/// A signature that a weak (small-order) public key `a_pub` of order `order` (1, 2, 4 or 8) "verifies" under the
/// cofactorless equation: R = [r]B of large order (the public key of a test seed), S = r, with the seed searched
/// until k = H(R ‖ A ‖ M) mod L is a multiple of `order`, so [k]A is the identity and [S]B = R + [k]A holds. R and
/// S are canonical and R is not small order, so only the weak-key check on A refuses it.
pub fn sig_for_weak_key(a_pub: &[u8; 32], order: u64, msg: &[u8]) -> [u8; 64] {
    for i in 0u8..=255 {
        let seed_bytes = [i; 32];
        let r_point = SigningKey::from_bytes(&seed_bytes).verifying_key().to_bytes();
        let mut h = sha2::Sha512::new();
        h.update(r_point);
        h.update(a_pub);
        h.update(msg);
        let k = mod_l(&h.finalize());
        if k[0].is_multiple_of(order) {
            let r = mod_l(&secret_scalar(&seed_bytes));
            let mut sig = [0u8; 64];
            sig[..32].copy_from_slice(&r_point);
            sig[32..].copy_from_slice(&to_bytes32(&r));
            return sig;
        }
    }
    panic!("no seed gives k = 0 mod {order}");
}

/// S + L in the S half of a signature (a non-canonical S).
pub fn s_plus_l(sig: &[u8; 64]) -> [u8; 64] {
    let s_val = from_bytes32(&sig[32..].try_into().unwrap());
    let mut o = *sig;
    o[32..].copy_from_slice(&to_bytes32(&add(&s_val, &L)));
    o
}

// --- the fake Pi of checks.json -------------------------------------------------------------------------------

struct Fake {
    l: Value,
}

impl Lookups for Fake {
    fn id_cache(&self, _id: &str) -> Cached {
        match s(&self.l, "id_cache") {
            "in_progress" => Cached::InProgress,
            "accepted" => Cached::Accepted,
            "final" => Cached::Final,
            "orphaned" => Cached::Orphaned,
            _ => Cached::No,
        }
    }
    fn car_code(&mut self, _slot: &str, _code: &str, _now_ms: u64) -> carcode::CodeResult {
        match s(&self.l, "car_code") {
            "car_code_wrong" => carcode::CodeResult::Wrong,
            "car_code_locked" => carcode::CodeResult::Locked,
            _ => carcode::CodeResult::Ok(0),
        }
    }
    fn caps_ok(&self, _verb: &registry::Verb, _args: &Map<String, Value>) -> bool {
        self.l["caps_ok"].as_bool().unwrap()
    }
    fn idem_earlier(&self, _idem: &str) -> Option<String> {
        self.l["idem_earlier"].as_str().map(str::to_string)
    }
    fn executor_busy(&self) -> bool {
        self.l["executor_busy"].as_bool().unwrap()
    }
    fn store_queue_full(&self) -> bool {
        self.l["store_queue_full"].as_bool().unwrap()
    }
}

/// The base Pi state of checks.json (a case's `state` overrides keys of it).
pub fn base_state() -> Value {
    json!({
        "sm_kid": kid_of("sm"), "sm_pub": enc::hex_lower(&pub_of("sm")), "car": "c1", "vin_h": vin_h(),
        "last_seq": 1042, "now_ms": 1765390000000u64, "clock_synced": true, "control_on": true,
        "allow": ["security", "access", "charging", "comfort", "schedules", "alerts", "media", "software", "admin"],
        "supported": null, "car_code_switch": false
    })
}

/// The base lookups of checks.json.
pub fn base_lookups() -> Value {
    json!({"id_cache": "no", "car_code": "ok", "caps_ok": true, "idem_earlier": null,
           "executor_busy": false, "store_queue_full": false})
}

fn merged(base: Value, over: Option<&Value>) -> Value {
    let mut b = obj(&base);
    if let Some(o) = over.and_then(Value::as_object) {
        for (k, v) in o {
            b.insert(k.clone(), v.clone());
        }
    }
    Value::Object(b)
}

fn read_of<T: serde::de::DeserializeOwned>(v: &Value) -> Read<T> {
    serde_json::from_value(v.clone()).unwrap()
}

fn slot_of(v: &Value) -> Option<Slot> {
    (!v.is_null()).then(|| serde_json::from_value(v.clone()).unwrap())
}

fn kind_of(t: &str) -> Kind {
    Kind::from_name(t).unwrap()
}

fn group_list(v: &Value) -> Vec<Group> {
    v.as_array().unwrap().iter().map(|g| Group::from_allow_name(g.as_str().unwrap()).unwrap()).collect()
}

/// Why a list of files is refused, as the HTTP answer's code (`detail` names the first bad thing).
fn files_refused(e: Refused) -> Value {
    match e {
        Refused::NotPaired => json!({"result": "not_paired"}),
        Refused::Bad(pilogs::TOO_LARGE) => json!({"result": "too_large"}),
        Refused::Bad(what) => json!({"result": "bad_upload", "detail": what}),
    }
}

/// A part of a `files_answers` case: `lost` and `bad` are left out when false. (Its bytes, made of `fixtures.fill`,
/// don't matter here.)
fn part_head(p: &Value) -> PartHead {
    PartHead {
        name: s(p, "name").to_string(),
        kind: serde_json::from_value(p["kind"].clone()).unwrap(),
        gen_no: u(p, "gen"),
        from: u(p, "from"),
        to: u(p, "to"),
        lost: p["lost"] == true,
        bad: p["bad"] == true,
    }
}

/// Computes a case's `out` from its op and `in`.
pub fn run(op: &str, x: &Value) -> Value {
    match op {
        // fp.json
        "key_text" => {
            let side = if s(x, "side") == "sm" { Side::Sm } else { Side::Pi };
            let pk = SigningKey::from_bytes(&seed(s(x, "seed"))).verifying_key().to_bytes();
            json!({"pub": enc::hex_lower(&pk), "text": keys::key_text(side, &pk), "kid": keys::kid(&pk),
                   "fingerprint": keys::fingerprint(&pk)})
        }
        "parse_key_text" => {
            let side = if s(x, "expect") == "sm" { Side::Sm } else { Side::Pi };
            match keys::parse_key_text(side, s(x, "text")) {
                Ok(pk) => json!({"result": "ok", "pub": enc::hex_lower(&pk)}),
                Err(e) => json!({"result": e.code(), "message": e.message()}),
            }
        }
        "check_public" => {
            let pk: [u8; 32] = enc::hex_decode(s(x, "pub")).unwrap().try_into().unwrap();
            match keys::check_public(&pk) {
                Ok(_) => json!({"result": "ok"}),
                Err(e) => json!({"result": e.code()}),
            }
        }
        // hash.json
        "vin_h" => match keys::vin_canonical(s(x, "vin")) {
            Some(v) => {
                let mut m = b"sentrymate-vin\x00".to_vec();
                m.extend_from_slice(v.as_bytes());
                json!({"result": "ok", "vin": v, "hashed_hex": enc::hex_lower(&m), "vin_h": keys::vin_h(&v)})
            }
            None => json!({"result": "bad_vin"}),
        },
        "actor" => {
            let mut m = b"sentrymate-actor\x00".to_vec();
            m.extend_from_slice(u(x, "account").to_string().as_bytes());
            json!({"hmac_msg_hex": enc::hex_lower(&m), "actor": keys::actor(&seed(s(x, "secret")), u(x, "account"))})
        }
        "idem" => {
            let mut m = b"sentrymate-idem\x00".to_vec();
            m.extend_from_slice(format!("{}\0{}\0{}", u(x, "account"), s(x, "car"), s(x, "key")).as_bytes());
            json!({"hashed_hex": enc::hex_lower(&m), "idem": keys::idem(u(x, "account"), s(x, "car"), s(x, "key")),
                   "key_format_ok": enc::is_idempotency_key(s(x, "key"))})
        }
        // encoding.json
        "b64url_decode" => match enc::b64url_decode(s(x, "text")) {
            Some(b) => json!({"result": "ok", "hex": enc::hex_lower(&b)}),
            None => json!({"result": "bad_base64"}),
        },
        "b64url_encode" => json!({"text": enc::b64url(&enc::hex_decode(s(x, "hex")).unwrap())}),
        "hex_decode" => match enc::hex_decode(s(x, "text")) {
            Some(b) => json!({"result": "ok", "len": b.len()}),
            None => json!({"result": "bad_hex"}),
        },
        "ulid" => json!({"result": if enc::is_ulid(s(x, "text")) { "ok" } else { "bad_ulid" }}),
        "car_slug" => json!({"result": if enc::is_car_slug(s(x, "text")) { "ok" } else { "bad_slug" }}),
        "car_slug_of_id" => match enc::car_slug(u(x, "id")) {
            Some(t) => json!({"result": "ok", "text": t}),
            None => json!({"result": "bad_id"}),
        },
        "item_id" => match enc::ItemId::parse(s(x, "text")) {
            Some(id) => json!({"result": "ok", "type": id.item_type(), "pi_only": id.pi_only()}),
            None => json!({"result": "bad_item_id"}),
        },
        "login_car" => json!({"car": enc::car_of_login(s(x, "text"))}),
        "spki_pin" => json!({"pin": enc::parse_spki_pin(s(x, "text")).map(|p| enc::spki_pin_text(&p))}),
        "sched_id" => match enc::sched_id(s(x, "text"), x["zero_ok"].as_bool().unwrap()) {
            Some(n) => json!({"result": "ok", "value": n.to_string(), "above_2_53": n > (1u64 << 53)}),
            None => json!({"result": "bad_sched_id"}),
        },
        "json" => match json::parse_object(&bytes_of(x)) {
            Ok(_) => json!({"result": "ok"}),
            Err(e) => json!({"result": "refused", "code": e.code()}),
        },
        "schema" => {
            let m = json::parse_object(s(x, "payload").as_bytes());
            match m {
                Err(e) => json!({"result": "refused", "field": "", "why": e.code()}),
                Ok(m) => match msg::check(kind_of(s(x, "t")), &m) {
                    Ok(()) => json!({"result": "ok"}),
                    Err(e) => json!({"result": "refused", "field": e.field, "why": e.why}),
                },
            }
        }
        "res_kept" => {
            let m = json::parse_object(s(x, "payload").as_bytes()).unwrap();
            let verb = s(x, "verb");
            match msg::check_res(&m) {
                Err(e) => json!({"result": "refused", "field": e.field, "why": e.why}),
                Ok(()) => {
                    let mut out = json!({"result": "ok", "sched": msg::res_sched(verb, &m)});
                    for k in ["before", "after"] {
                        if let Some(o) = m.get(k).and_then(Value::as_object) {
                            out[k] = Value::Object(msg::filter_state(verb, o));
                        }
                    }
                    out
                }
            }
        }
        // envelope.json
        "seal" => {
            let k = key(s(x, "signer"));
            let t = kind_of(s(x, "t"));
            let payload = bytes_of(&x["payload"]);
            let env = envelope::seal(t, &k, &payload);
            json!({"message_hex": enc::hex_lower(&envelope::signed_message(t, &payload)),
                   "sig": enc::b64url(&envelope::sign(t, &k, &payload)),
                   "envelope": String::from_utf8(env.clone()).unwrap(), "envelope_len": env.len()})
        }
        "open" => {
            let (pk, kid) = match x.get("pinned_pub").and_then(Value::as_str) {
                Some(h) => (enc::hex_decode(h).unwrap().try_into().unwrap(), s(x, "pinned_kid").to_string()),
                None => (pub_of(s(x, "pinned")), kid_of(s(x, "pinned"))),
            };
            let bytes = bytes_of(&x["envelope"]);
            let mut out = match VerifyingKey::from_bytes(&pk) {
                Err(_) => json!({"result": "drop", "code": "bad_signature", "detail": ""}),
                Ok(vk) => match envelope::open(kind_of(s(x, "t")), &bytes, &kid, &vk) {
                    Ok(o) => json!({"result": "ok", "payload": String::from_utf8(o.payload).unwrap()}),
                    Err(d) => json!({"result": "drop", "code": d.code(), "detail": d.detail()}),
                },
            };
            if x.get("show_legacy").is_some() {
                // what a non-strict verify would say (informative: why verify_strict is the rule)
                let o = envelope::read_outer(&bytes).ok().unwrap();
                let sig: [u8; 64] = enc::b64url_decode(&o.sig).unwrap().try_into().unwrap();
                let m = envelope::signed_message(kind_of(&o.t), &enc::b64url_decode(&o.p).unwrap());
                let legacy = VerifyingKey::from_bytes(&pk)
                    .map(|vk| vk.verify(&m, &Signature::from_bytes(&sig)).is_ok())
                    .unwrap_or(false);
                out["legacy_verify_accepts"] = json!(legacy);
            }
            out
        }
        // registry.json
        "verb" => {
            let v = registry::row(s(x, "verb")).unwrap();
            json!({"group": v.group.name(), "tier": v.tier, "wake": v.wake.name(), "window_s": v.window_s,
                   "state_keys": v.state_keys, "can": v.can, "evidence": v.evidence, "phase": v.phase,
                   "backend": v.backend(), "admin_only_verb": v.admin_only(), "s_verb": v.s_verb,
                   "internal": v.internal, "was": v.was.map(Group::name),
                   "args": v.args.iter().map(|a| json!({"name": a.name, "required": a.required,
                                                         "rule": format!("{:?}", a.kind)})).collect::<Vec<_>>()})
        }
        "name" => json!({"class": match registry::classify(s(x, "verb")) {
            Name::Verb(_) => "verb",
            Name::Internal(_) => "internal (unknown_verb on the wire)",
            Name::Blocked => "blocked_verb",
            Name::Reserved => "reserved (unknown_verb)",
            Name::Unknown => "unknown_verb",
        }}),
        "args" => {
            let v = registry::row(s(x, "verb")).unwrap();
            let a = obj(&x["args"]);
            match registry::validate_args(v, &a) {
                Ok(()) => json!({"result": "ok", "tier": registry::tier(v, &a), "group": registry::group(v, &a).name(),
                                 "wake": registry::wake(v, &a).name(), "pi_only": registry::pi_only(v, &a),
                                 "park_exempt": registry::park_exempt(v, &a), "opening": registry::opening(v, &a),
                                 "est_ms": registry::est_ms(v, &a), "resend": registry::resend(v, &a).name()}),
                Err(e) => json!({"result": "bad_args", "field": e.field, "why": e.why}),
            }
        }
        "cable_check" => {
            let code = registry::cable_check(s(x, "verb"), x["charging_state"].as_str());
            json!({"result": code.unwrap_or("ok")})
        }
        // park.json
        "park" => {
            let v = registry::row(s(x, "verb")).unwrap();
            let g = park::gate(v, &obj(&x["args"]), &read_of::<Bcs>(&x["bcs"]), &read_of::<Drive>(&x["drive"]));
            json!({"gate": g.word()})
        }
        "heat_stop" => {
            let past_cap = x["past_cap"] == true;
            let h = park::heat_stop(s(x, "how"), &read_of::<Bcs>(&x["bcs"]), &read_of::<Drive>(&x["drive"]), past_cap);
            json!({"stop": h.word()})
        }
        "fresh" => {
            let drive =
                (!x["drive_started_ms"].is_null()).then(|| (u(x, "drive_started_ms"), u(x, "drive_finished_ms")));
            json!({"result": park::reads_fresh(u(x, "accepted_ms"), u(x, "send_ms"), u(x, "bcs_finished_ms"), drive).word()})
        }
        // cc.json
        "totp" => {
            let step = u(x, "unix_s") / 30;
            json!({"step": step, "code": carcode::code_for_step(&enc::hex_decode(s(x, "secret")).unwrap(), step)})
        }
        "car_code" => {
            let mut slot = slot_of(&x["slot"]);
            let r = carcode::check(slot.as_mut(), s(x, "code"), u(x, "now_ms"));
            json!({"result": r.code(), "slot_after": slot})
        }
        "cc_rule" => {
            let t = u(x, "tier") as u8;
            json!({"rule": carcode::cc_rule(t, x["cc"].as_bool().unwrap(), x["pi_switch"].as_bool().unwrap()).word()})
        }
        // sched.json
        "sched_message" => match json::parse_object(s(x, "payload").as_bytes()) {
            Err(e) => json!({"result": "refused", "field": "", "why": e.code()}),
            Ok(m) => match sched::check_sched(&m) {
                Ok(()) => json!({"result": "ok"}),
                Err(e) => json!({"result": "refused", "field": e.field, "why": e.why}),
            },
        },
        "car_name" => json!({"name": sched::normalise_car_name(s(x, "name"))}),
        "days_active" => {
            json!({"active": sched::days_active(u(x, "days") as u8, u(x, "start") as u16, u(x, "end") as u16,
                                                           u(x, "weekday") as u8, u(x, "minute") as u16)})
        }
        "days_to_protocol" => json!({"days_of_week": sched::days_to_protocol(u(x, "days") as u8)}),
        "f_from_dc" => json!({"f": sched::f_from_dc(i(x, "dc"))}),
        "dc_from_f" => json!({"dc": sched::dc_from_f(i(x, "f"))}),
        "micro_degrees" => {
            let bits = u32::from_str_radix(s(x, "f32_bits"), 16).unwrap();
            let f = f32::from_bits(bits);
            json!({"f32_exact_as_f64": format!("{:.17e}", f64::from(f)), "micro": sched::micro_degrees(f)})
        }
        "latlon_equal" => json!({"equal": sched::latlon_equal(i(x, "a"), i(x, "b"))}),
        "mirror" => {
            let st = &x["mirror"];
            let m = Mirror {
                last_n: u(st, "last_n"),
                last_ver: u(st, "last_ver"),
                stored: st["stored"].as_object().map(|o| {
                    (
                        o["shared"].as_bool().unwrap(),
                        o["tz"].as_str().unwrap().to_string(),
                        o["items"].as_array().unwrap().clone(),
                    )
                }),
            };
            let g = &x["msg"];
            let a = sched::mirror_action(
                &m,
                u(g, "n"),
                u(g, "ver"),
                g["shared"].as_bool().unwrap(),
                s(g, "tz"),
                g["items"].as_array().unwrap(),
            );
            json!({"action": a.word()})
        }
        // log.json
        "entry_hash" => json!({"hash": log::entry_hash(s(x, "line").as_bytes())}),
        "log_batch" => {
            let entries: Vec<String> =
                x["entries"].as_array().unwrap().iter().map(|e| e.as_str().unwrap().to_string()).collect();
            match log::check_batch(u(x, "first_n"), &entries, x["prev_hash"].as_str()) {
                Ok(h) => json!({"result": "ok", "last_hash": h}),
                Err(e) => json!({"result": e.word()}),
            }
        }
        // checks.json
        "i3" => {
            let st = merged(base_state(), x.get("state"));
            let lk = merged(base_lookups(), x.get("lookups"));
            let pk: [u8; 32] = enc::hex_decode(s(&st, "sm_pub")).unwrap().try_into().unwrap();
            let vk = VerifyingKey::from_bytes(&pk).unwrap();
            let allow = group_list(&st["allow"]);
            let supported: Option<Vec<&str>> =
                st["supported"].as_array().map(|a| a.iter().map(|v| v.as_str().unwrap()).collect());
            let pi = Pi {
                sm_kid: s(&st, "sm_kid"),
                sm_pub: &vk,
                car: s(&st, "car"),
                vin_h: s(&st, "vin_h"),
                last_seq: u(&st, "last_seq"),
                now_ms: u(&st, "now_ms"),
                clock_synced: st["clock_synced"].as_bool().unwrap(),
                control_on: st["control_on"].as_bool().unwrap(),
                allow: &allow,
                supported: supported.as_deref(),
                car_code_switch: st["car_code_switch"].as_bool().unwrap(),
            };
            let mut fake = Fake { l: lk };
            let o = checks::check_req(&pi, &mut fake, &bytes_of(&x["envelope"]));
            let persists = o.persists_seq();
            let mut out = match o {
                Outcome::Drop(w) => json!({"result": "drop", "check": w}),
                Outcome::Republish => json!({"result": "republish_cached"}),
                Outcome::Restarted => json!({"result": "final", "status": "failed", "code": "internal",
                                             "msg": "Pi restarted during the command; it may have happened"}),
                Outcome::Final { status, code } => json!({"result": "final", "status": status, "code": code}),
                Outcome::Accept { tier, pi_only } => json!({"result": "accept", "tier": tier, "pi_only": pi_only}),
            };
            out["persist_seq"] = json!(persists);
            out
        }
        // pi-logs.json
        "files_name" => json!({"ok": pilogs::valid_name(s(x, "text"))}),
        "files_seal" => {
            let payload = bytes_of(&x["payload"]);
            let line = pilogs::seal(&key(s(x, "signer")), &payload);
            json!({"message_hex": enc::hex_lower(&pilogs::signed_message(&payload)),
                   "envelope": String::from_utf8(line.clone()).unwrap(), "envelope_len": line.len()})
        }
        "files_kid" => json!({"kid": pilogs::kid_of(&bytes_of(&x["envelope"]))}),
        "files_open" => {
            let pinned = s(x, "pinned");
            match pilogs::open(&bytes_of(&x["envelope"]), &kid_of(pinned), &key(pinned).verifying_key()) {
                Ok(up) => {
                    let pairings = x["pairings"].as_array().unwrap();
                    if pairings.iter().any(|p| up.is_for(s(p, "car"), s(p, "sm_kid"))) {
                        json!({"result": "ok", "upload": up})
                    } else {
                        json!({"result": "not_paired"})
                    }
                }
                Err(e) => files_refused(e),
            }
        }
        "files_payload" => {
            let k = key("pi");
            let line = pilogs::seal(&k, s(x, "payload").as_bytes());
            match pilogs::open(&line, &kid_of("pi"), &k.verifying_key()) {
                Ok(_) => json!({"result": "ok"}),
                Err(e) => files_refused(e),
            }
        }
        "files_body" => {
            let mut body = pilogs::seal(&key(s(x, "signer")), &bytes_of(&x["payload"]));
            body.push(b'\n');
            for part in x["packed"].as_array().unwrap() {
                body.extend(enc::hex_decode(part.as_str().unwrap()).unwrap());
            }
            json!({"body_hex": enc::hex_lower(&body), "body_len": body.len(), "body_sha256": sha256_hex(&body)})
        }
        "files_answers" => {
            let mut marks = Marks::default();
            let answers: Vec<Value> = x["uploads"]
                .as_array()
                .unwrap()
                .iter()
                .map(|up| {
                    let n = u(up, "n");
                    if let Err(old) = marks.begin(n) {
                        return json!({"status": 409, "code": "old_upload", "last_n": old.last_n, "gens": old.gens});
                    }
                    let heads: Vec<PartHead> = up["files"].as_array().unwrap().iter().map(part_head).collect();
                    let took: Vec<Verdict> = heads.iter().map(|h| marks.take(h)).collect();
                    let answer = |(h, v): (&PartHead, &Verdict)| {
                        let confirmed = marks.confirmed(&h.name, h.gen_no);
                        let mut a = json!({"name": h.name, "gen": h.gen_no, "confirmed": confirmed, "code": v.code()});
                        if let Verdict::OldGen { newest } = v {
                            a["newest_gen"] = json!(newest);
                        }
                        a
                    };
                    json!({"status": 200, "n": n, "files": heads.iter().zip(&took).map(answer).collect::<Vec<_>>()})
                })
                .collect();
            json!({"answers": answers})
        }
        _ => panic!("unknown op {op}"),
    }
}

/// SHA-256 hex, for the README-style notes.
pub fn sha256_hex(b: &[u8]) -> String {
    enc::hex_lower(&Sha256::digest(b))
}
