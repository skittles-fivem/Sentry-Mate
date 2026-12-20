//! The normative test vectors of `docs/car-control.md` B.1a and of `docs/sentry-usb-logs.md`, in
//! `crates/carlink/vectors/`.
//!
//! Each file is built here: every case's `in`, and its `out` computed by `common::run` (this crate). Where the
//! spec states the answer, the case also carries a hand-written expectation that the computed `out` must meet, so
//! a file can't be regenerated with a wrong answer in it.
//!
//! - `vectors_are_current`: the files equal what is built here, byte for byte.
//! - `every_vector_passes`: every case in the files, run again from its `in` (what the Pi's test does).
//! - `regenerate` (ignored, and a no-op unless `CARLINK_REGEN=1`): writes the files:
//!   `CARLINK_REGEN=1 cargo test -p carlink -- --ignored regenerate`, and `SHA256SUMS` over them and `README.md`
//!   (so run it after editing the README too).
#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use carlink::enc::{self, b64url};
use carlink::envelope::{self, Kind};
use carlink::{keys, pilogs, registry};
use common::*;
use ed25519_dalek::Signer;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::PathBuf;

const CONTRACT: &str = "docs/car-control.md v1.3 2026-12-11";

struct File {
    name: &'static str,
    /// The document it belongs to.
    contract: &'static str,
    sections: &'static str,
    about: &'static str,
    fixtures: Value,
    cases: Vec<Value>,
}

impl File {
    fn new(name: &'static str, sections: &'static str, about: &'static str) -> File {
        File { name, contract: CONTRACT, sections, about, fixtures: json!({}), cases: Vec::new() }
    }

    /// One case. `expect`: keys the computed `out` must have with these values (`null`: no expectation).
    fn case(&mut self, name: &str, op: &str, input: Value, expect: Value) {
        assert!(!self.cases.iter().any(|c| c["name"] == name), "{}: case name {name} twice", self.name);
        let out = run(op, &input);
        if let Some(e) = expect.as_object() {
            for (k, v) in e {
                assert_eq!(&out[k], v, "{} / {name}: `{k}` (whole out: {out})", self.name);
            }
        }
        self.cases.push(json!({"name": name, "op": op, "in": input, "out": out}));
    }

    fn text(&self) -> String {
        let v = json!({"file": self.name, "contract": self.contract, "sections": self.sections, "about": self.about,
                       "fixtures": self.fixtures, "cases": self.cases});
        let mut t = serde_json::to_string_pretty(&v).unwrap();
        t.push('\n');
        t
    }
}

fn ok() -> Value {
    json!({"result": "ok"})
}
fn res(r: &str) -> Value {
    json!({"result": r})
}

fn keys_fixture() -> Value {
    json!({
        "sm": {"seed": SM_SEED, "pub": enc::hex_lower(&pub_of("sm")), "kid": kid_of("sm")},
        "pi": {"seed": PI_SEED, "pub": enc::hex_lower(&pub_of("pi")), "kid": kid_of("pi")},
        "sm2": {"seed": SM2_SEED, "pub": enc::hex_lower(&pub_of("sm2")), "kid": kid_of("sm2")},
        "vin": VIN, "vin_h": vin_h(), "car": "c1"
    })
}

/// The 8 small-order Ed25519 points (canonical encodings).
const SMALL_ORDER: [(&str, &str); 8] = [
    ("identity (order 1)", "0100000000000000000000000000000000000000000000000000000000000000"),
    ("order 2 (y = -1)", "ecffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f"),
    ("order 4 (y = 0, x positive)", "0000000000000000000000000000000000000000000000000000000000000000"),
    ("order 4 (y = 0, x negative)", "0000000000000000000000000000000000000000000000000000000000000080"),
    ("order 8 (a)", "26e8958fc2b227b045c3f489f2ef98f0d5dfac05d3c63339b13802886d53fc05"),
    ("order 8 (b)", "26e8958fc2b227b045c3f489f2ef98f0d5dfac05d3c63339b13802886d53fc85"),
    ("order 8 (c)", "c7176a703d4dd84fba3c0b760d10670f2a2053fa2c39ccc64ec7fd7792ac037a"),
    ("order 8 (d)", "c7176a703d4dd84fba3c0b760d10670f2a2053fa2c39ccc64ec7fd7792ac03fa"),
];

/// p + k as a little-endian encoding with the sign bit `sign` (a non-canonical y when it decodes).
fn p_plus(k: u8, sign: bool) -> [u8; 32] {
    let mut b = [0xffu8; 32];
    b[0] = 0xed + k; // p = 2^255 - 19: ed ff .. ff 7f
    b[31] = if sign { 0xff } else { 0x7f };
    b
}

fn fp_file() -> File {
    let mut f = File::new(
        "fp.json",
        "B.1, B.1a",
        "Key text (smk1:/spk1:), kid, fingerprint, and the refusals of a pasted key text. parse_key_text takes the \
         text exactly (a UI trims surrounding whitespace before). A key both sides pin must be a canonical \
         encoding of a point that is not of small order (check_public).",
    );
    f.fixtures = keys_fixture();
    for (side, name) in [("sm", "sm"), ("pi", "pi"), ("sm", "sm2")] {
        let seed = match name {
            "sm" => SM_SEED,
            "pi" => PI_SEED,
            _ => SM2_SEED,
        };
        f.case(
            &format!("{name} key text, kid and fingerprint"),
            "key_text",
            json!({"side": side, "seed": seed}),
            Value::Null,
        );
    }
    let sm_text = keys::key_text(keys::Side::Sm, &pub_of("sm"));
    let pi_text = keys::key_text(keys::Side::Pi, &pub_of("pi"));
    let fp = run("key_text", &json!({"side": "sm", "seed": SM_SEED}))["fingerprint"].as_str().unwrap().to_string();
    assert_eq!(fp.len(), 39);
    assert!(fp.split('-').count() == 8 && fp.split('-').all(|g| g.len() == 4));
    f.case("an SM key where an SM key belongs", "parse_key_text", json!({"expect": "sm", "text": sm_text}), ok());
    f.case("a Pi key where a Pi key belongs", "parse_key_text", json!({"expect": "pi", "text": pi_text}), ok());
    f.case(
        "an SM key pasted where the Pi key belongs",
        "parse_key_text",
        json!({"expect": "pi", "text": sm_text}),
        json!({"result": "is_sm_key", "message": "This is a Sentry Mate key; paste the Pi key here"}),
    );
    f.case(
        "a Pi key pasted where the SM key belongs",
        "parse_key_text",
        json!({"expect": "sm", "text": pi_text}),
        res("is_pi_key"),
    );
    let body = &sm_text[5..];
    f.case(
        "an unknown prefix",
        "parse_key_text",
        json!({"expect": "sm", "text": format!("smk2:{body}")}),
        res("bad_prefix"),
    );
    f.case(
        "an upper-case prefix",
        "parse_key_text",
        json!({"expect": "sm", "text": format!("SMK1:{body}")}),
        res("bad_prefix"),
    );
    f.case("no prefix", "parse_key_text", json!({"expect": "sm", "text": body}), res("bad_prefix"));
    f.case(
        "with = padding",
        "parse_key_text",
        json!({"expect": "sm", "text": format!("{sm_text}=")}),
        res("bad_base64"),
    );
    f.case(
        "with a trailing newline",
        "parse_key_text",
        json!({"expect": "sm", "text": format!("{sm_text}\n")}),
        res("bad_base64"),
    );
    f.case(
        "with a space inside",
        "parse_key_text",
        json!({"expect": "sm", "text": format!("smk1:{} {}", &body[..10], &body[10..])}),
        res("bad_base64"),
    );
    f.case(
        "standard base64 alphabet (+/)",
        "parse_key_text",
        json!({"expect": "sm", "text": "smk1:+/+/+/+/+/+/+/+/+/+/+/+/+/+/+/+/+/+/+/+/+/+"}),
        res("bad_base64"),
    );
    f.case(
        "31 bytes",
        "parse_key_text",
        json!({"expect": "sm", "text": format!("smk1:{}", b64url(&pub_of("sm")[..31]))}),
        res("bad_length"),
    );
    let mut b33 = pub_of("sm").to_vec();
    b33.push(0);
    f.case(
        "33 bytes",
        "parse_key_text",
        json!({"expect": "sm", "text": format!("smk1:{}", b64url(&b33))}),
        res("bad_length"),
    );
    // the last character of 32 bytes carries 2 unused bits; set one
    let mut chars: Vec<char> = body.chars().collect();
    let last = chars.pop().unwrap();
    let alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let idx = alphabet.find(last).unwrap();
    let flipped = alphabet.chars().nth(idx ^ 1).unwrap();
    let noncanon: String = chars.iter().collect::<String>() + &flipped.to_string();
    f.case(
        "non-zero trailing bits in the last character",
        "parse_key_text",
        json!({"expect": "sm", "text": format!("smk1:{noncanon}")}),
        res("bad_base64"),
    );
    for (label, hex) in SMALL_ORDER {
        let pk = enc::hex_decode(hex).unwrap();
        f.case(&format!("weak key: {label}"), "check_public", json!({"pub": hex}), res("weak_key"));
        f.case(
            &format!("weak key as spk1 text: {label}"),
            "parse_key_text",
            json!({"expect": "pi", "text": format!("spk1:{}", b64url(&pk))}),
            res("weak_key"),
        );
    }
    // non-canonical encodings: y = p + k (k = 0..18) with either sign bit, and y = 1 / y = p - 1 with the sign bit
    for k in 0..19u8 {
        for sign in [false, true] {
            let b = p_plus(k, sign);
            let hex = enc::hex_lower(&b);
            let out = run("check_public", &json!({"pub": hex}));
            let r = out["result"].as_str().unwrap();
            assert!(r == "non_canonical_key" || r == "not_a_point", "y = p + {k}: {r}");
            f.case(
                &format!("y = p + {k}{}", if sign { ", sign bit set" } else { "" }),
                "check_public",
                json!({"pub": hex}),
                Value::Null,
            );
        }
    }
    let mut id_neg = enc::hex_decode(SMALL_ORDER[0].1).unwrap();
    id_neg[31] |= 0x80;
    f.case(
        "identity with the sign bit set (x = 0; dalek decodes it, so non_canonical_key, see the README)",
        "check_public",
        json!({"pub": enc::hex_lower(&id_neg)}),
        res("non_canonical_key"),
    );
    // a y that is not on the curve
    let mut y = [0u8; 32];
    let mut found = false;
    for k in 2..64u8 {
        y[0] = k;
        if ed25519_dalek::VerifyingKey::from_bytes(&y).is_err() {
            found = true;
            break;
        }
    }
    assert!(found);
    f.case("not a point (no x for this y)", "check_public", json!({"pub": enc::hex_lower(&y)}), res("not_a_point"));
    f.case("the SM test key", "check_public", json!({"pub": enc::hex_lower(&pub_of("sm"))}), ok());
    f
}

fn hash_file() -> File {
    let mut f = File::new(
        "hash.json",
        "B.1, B.1a",
        "vin_h, actor and idem. hashed_hex / hmac_msg_hex are the exact bytes hashed (or HMAC'd), for debugging. \
         vin_h takes the VIN trimmed of ASCII whitespace and upper-cased; anything but 17 ASCII letters and digits \
         then is refused (bad_vin).",
    );
    f.fixtures = json!({"actor_secret": ACTOR_SECRET, "vin": VIN});
    f.case("vin_h", "vin_h", json!({"vin": VIN}), json!({"vin_h": vin_h()}));
    f.case(
        "vin_h of a lower-case VIN with whitespace",
        "vin_h",
        json!({"vin": format!(" {}\n", VIN.to_lowercase())}),
        json!({"vin_h": vin_h()}),
    );
    f.case("a 16-character VIN", "vin_h", json!({"vin": &VIN[..16]}), res("bad_vin"));
    f.case("an 18-character VIN", "vin_h", json!({"vin": format!("{VIN}1")}), res("bad_vin"));
    f.case("a VIN with punctuation", "vin_h", json!({"vin": format!("{}!", &VIN[..16])}), res("bad_vin"));
    f.case(
        "a VIN with an inner space",
        "vin_h",
        json!({"vin": format!("{} {}", &VIN[..8], &VIN[9..])}),
        res("bad_vin"),
    );
    for a in [1u64, 42, 1000, u64::MAX] {
        f.case(&format!("actor of account {a}"), "actor", json!({"secret": ACTOR_SECRET, "account": a}), Value::Null);
    }
    for (a, car, k) in [
        (1u64, "c1", "k3VgV0bM9yq2T8wZ"),
        (42, "c7", "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"),
        (42, "c7", "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAB"),
        (7, "c1", &keys::scheduler_key(12, 1_765_390_000_000)),
    ] {
        f.case(
            &format!("idem of account {a}, {car}, key {k}"),
            "idem",
            json!({"account": a, "car": car, "key": k}),
            json!({"key_format_ok": true}),
        );
    }
    f.case(
        "an Idempotency-Key of 15 characters (refused by SM's HTTP check)",
        "idem",
        json!({"account": 1, "car": "c1", "key": "k3VgV0bM9yq2T8w"}),
        json!({"key_format_ok": false}),
    );
    f.case(
        "an Idempotency-Key with a dot",
        "idem",
        json!({"account": 1, "car": "c1", "key": "k3VgV0bM9yq2T8w.z"}),
        json!({"key_format_ok": false}),
    );
    f
}

/// A valid status payload (D.7) for the vectors.
fn status_payload(extra: &[(&str, Value)]) -> Value {
    let mut v = json!({"v":1,"car":"c1","vin_h": vin_h(),"pi_kid": kid_of("pi"),"sm_kid": kid_of("sm"),
        "conn":"AAECAwQFBgcICQoL","prev_conn":"DA0ODxAREhMUFRYX","n":88,"pi_ms":1765390000000u64,
        "clock_synced":true,"control_on":true,"allow":["charging","comfort","security"],
        "ble":"connected","rssi":-58,"session":{"vcsec":true,"infotainment":false},
        "vehicle":{"asleep":true,"user_present":false,"gear":"P","gear_age_ms":42000,
            "bcs":{"locked":true,"doors_open":0,"frunk_open":false,"trunk_open":false,"charge_port_open":false,"age_ms":4000}},
        "last_seq":1043,"access_used_hour":0,"car_code_slots":2,"car_code_required":false,
        "verbs":["wake","lock","set-charge-limit"],
        "warmup":{"state":"heating","test":false,"how":"manual","pack_min_dc":-82,"pack_max_dc":-40,
                  "in_window":true,"plugged_in":true,"since_ms":1765389000000u64,"age_ms":12000},
        "sched_ver":412,"version":"1.4.0","log_n":5512});
    for (k, x) in extra {
        v[*k] = x.clone();
    }
    v
}

fn items() -> Vec<Value> {
    vec![
        json!({"id":"ch-1765300000","type":"charge","ver":410,"origin":"car","at_ms":1765380000000u64,
               "name":"Home","days":62,"start":120,"end":360,"one_time":false,"enabled":true,"lat":37774899,"lon":-122419403}),
        json!({"id":"ch-18446744073709551615","type":"charge","ver":411,"origin":"app","at_ms":1765381000000u64,
               "days":1,"end":300,"one_time":true,"enabled":false,"lat":-33868800,"lon":151209300}),
        json!({"id":"pc-1765300500","type":"precond","ver":398,"origin":"sm","at_ms":1765370000000u64,
               "days":62,"precondition_time":450,"one_time":false,"enabled":true,"lat":37774899,"lon":-122419403}),
        json!({"id":"ld","type":"legacy_departure","ver":12,"origin":"car","at_ms":1765000000000u64,
               "enabled":false,"minutes":420,"precond":"off","off_peak":"off","off_peak_end":360}),
        json!({"id":"bh-1765380000","type":"battery_heat","ver":405,"origin":"pi","at_ms":1765375000000u64,
               "days":127,"start":1380,"max_minutes":60,"one_time":false,"times":{"sat":420,"sun":420},
               "target_dc":100,"start_below_dc":0,"enabled":true,"name":"Night"}),
        json!({"id":"wu","type":"warmup","ver":412,"origin":"pi","at_ms":1765389990000u64,"on":true,"mode":"range",
               "low_dc":-50,"high_dc":50,"target_dc":156,"how":"manual","start":240,"end":420,"days":127}),
    ]
}

fn sched_payload(extra: &[(&str, Value)]) -> Value {
    let mut v = json!({"v":1,"car":"c1","vin_h": vin_h(),"pi_kid": kid_of("pi"),"n":231,"ver":412,"pi_ms":1765390000000u64,
        "origin":"car","at_ms":1765389990000u64,"shared":true,"tz":"Europe/Amsterdam",
        "car_read":{"state":"asleep","ok_ms":1765386400000u64},"items": items()});
    for (k, x) in extra {
        v[*k] = x.clone();
    }
    v
}

fn req_payload(extra: &[(&str, Value)]) -> Value {
    let mut v = json!({"v":1,"car":"c1","vin_h": vin_h(),"id":"01JF3Q8V7Y5K2M9N4P6R8T0W2X","seq":1043,
        "verb":"set-charge-limit","args":{"pct":80},"tier":0,"issued_ms":1765390000000u64,
        "exec_deadline_ms":1765390040000u64,"actor": keys::actor(&seed(ACTOR_SECRET), 42),
        "idem": keys::idem(42, "c1", "k3VgV0bM9yq2T8wZ")});
    for (k, x) in extra {
        if x.is_null() {
            v.as_object_mut().unwrap().remove(*k);
        } else {
            v[*k] = x.clone();
        }
    }
    v
}

fn res_payload() -> Value {
    json!({"v":1,"car":"c1","id":"01JF3Q8V7Y5K2M9N4P6R8T0W2X","seq":1043,"status":"done","code":"ok","msg":"",
        "at_ms":1765390003100u64,"took_ms":3100,"woke":false,"attempts":1,
        "before":{"limit_pct":90},"after":{"limit_pct":80},"log_n":5512})
}

fn will_payload() -> Value {
    json!({"v":1,"car":"c1","conn":"AAECAwQFBgcICQoL","online":false})
}

/// The log lines of log.json: entries 1..=9 (one of each D.8 kind), each `prev` the hash of the one
/// before. Optional fields are omitted, never `null` (D.1).
fn log_lines() -> Vec<String> {
    let mut prev = carlink::log::GENESIS.to_string();
    let mut lines = Vec::new();
    let bodies = [
        r#""kind":"pair","what":"paired","sm_kid":"KID","pi_kid":"PIKID""#
            .replace("KID", &kid_of("sm"))
            .replace("PIKID", &kid_of("pi")),
        r#""kind":"boot","version":"1.4.0""#.to_string(),
        r#""kind":"cmd","id":"01JF3Q8V7Y5K2M9N4P6R8T0W2X","verb":"set-charge-limit","actor":"ACTOR","seq":1043,"status":"done","code":"ok""#
            .replace("ACTOR", &keys::actor(&seed(ACTOR_SECRET), 42)),
        r#""kind":"sched","ver":412,"origin":"pi","items_changed":["bh-1765380000"]"#.to_string(),
        r#""kind":"relock","id":"01JF3Q8V7Y5K2M9N4P6R8T0W2Y","why":"no_door","status":"done","code":"ok","attempts":1"#
            .to_string(),
        r#""kind":"dropped","count":3,"from_ms":1765389000000,"to_ms":1765389060000,"reasons":{"bad_signature":2,"old_seq":1}"#
            .to_string(),
        r#""kind":"kill","what":"cancel","ids":["01JF3Q8V7Y5K2M9N4P6R8T0W2Z"]"#.to_string(),
        r#""kind":"rotate","old_kid":"OLD","new_kid":"NEW","id":"01JF3Q8V7Y5K2M9N4P6R8T0W30""#
            .replace("OLD", &kid_of("sm"))
            .replace("NEW", &kid_of("sm2")),
        r#""kind":"car_code","what":"slot_added","slot":"cc-0a1b2c3d""#.to_string(),
    ];
    for (n, body) in bodies.iter().enumerate() {
        let line =
            format!(r#"{{"n":{},"prev":"{prev}","at_ms":{},{body}}}"#, n + 1, 1_765_390_000_000u64 + n as u64 * 1000);
        prev = carlink::log::entry_hash(line.as_bytes());
        lines.push(line);
    }
    lines
}

fn log_payload() -> Value {
    json!({"v":1,"car":"c1","first_n":1,"entries": log_lines().iter().map(|l| b64url(l.as_bytes())).collect::<Vec<_>>()})
}

fn text(v: &Value) -> String {
    serde_json::to_string(v).unwrap()
}

fn encoding_file() -> File {
    let mut f = File::new(
        "encoding.json",
        "B.1a, D.1, D.6, D.7, S.5",
        "Canonical encodings: strict base64url, lowercase hex, upper-case ULIDs, car slugs, schedule item ids, car \
         schedule ids above 2^53, the D.1 number and JSON rules (json: strict parse of a payload's bytes, given as \
         text or hex), which fields may be negative (schema: a payload's schema check by type), the result and status \
         schema edges, login_car (the car slug in a carlink broker login name, or null), spki_pin (a pasted TLS \
         pin as stored: 64 lowercase hex, or null when refused), and res_kept: for a result that passed schema, the \
         sched SM keeps (null: dropped) and \
         before/after after the D.6 filter, given the verb of the command it answers.",
    );
    f.fixtures = keys_fixture();
    for (name, t, e) in [
        ("empty", "", "ok"),
        ("one byte", "_w", "ok"),
        ("two bytes", "__8", "ok"),
        ("three bytes", "____", "ok"),
        ("padding", "_w==", "bad_base64"),
        ("one = of padding", "__8=", "bad_base64"),
        ("a space", "__ 8", "bad_base64"),
        ("a newline", "____\n", "bad_base64"),
        ("standard alphabet +", "+w", "bad_base64"),
        ("standard alphabet /", "/w", "bad_base64"),
        ("a character outside base64", "_*", "bad_base64"),
        ("non-zero trailing bits (one byte, last char x)", "_x", "bad_base64"),
        ("non-zero trailing bits (two bytes, last char 9)", "__9", "bad_base64"),
        ("an impossible length (1 mod 4)", "_____", "bad_base64"),
    ] {
        f.case(&format!("b64url: {name}"), "b64url_decode", json!({"text": t}), res(e));
    }
    f.case(
        "b64url: encode 12 bytes (a conn)",
        "b64url_encode",
        json!({"hex": "000102030405060708090a0b"}),
        json!({"text": "AAECAwQFBgcICQoL"}),
    );
    f.case("b64url: encode ff fb", "b64url_encode", json!({"hex": "fffb"}), json!({"text": "__s"}));
    f.case("hex: lower case", "hex_decode", json!({"text": "00ff9a"}), ok());
    f.case("hex: upper case refused", "hex_decode", json!({"text": "00FF9A"}), res("bad_hex"));
    f.case("hex: odd length", "hex_decode", json!({"text": "0ff"}), res("bad_hex"));
    for (name, t, e) in [
        ("upper case", "01JF3Q8V7Y5K2M9N4P6R8T0W2X", "ok"),
        ("lower case", "01jf3q8v7y5k2m9n4p6r8t0w2x", "bad_ulid"),
        ("one lower-case letter", "01JF3Q8V7Y5K2M9N4P6R8T0W2x", "bad_ulid"),
        ("25 characters", "01JF3Q8V7Y5K2M9N4P6R8T0W2", "bad_ulid"),
        ("27 characters", "01JF3Q8V7Y5K2M9N4P6R8T0W2XA", "bad_ulid"),
        ("letter I", "01JF3Q8V7Y5K2M9N4P6R8T0W2I", "bad_ulid"),
        ("letter L", "01JF3Q8V7Y5K2M9N4P6R8T0W2L", "bad_ulid"),
        ("letter O", "01JF3Q8V7Y5K2M9N4P6R8T0W2O", "bad_ulid"),
        ("letter U", "01JF3Q8V7Y5K2M9N4P6R8T0W2U", "bad_ulid"),
        ("first character above 7 (still the D.5 regex)", "8ZZZZZZZZZZZZZZZZZZZZZZZZZ", "ok"),
    ] {
        f.case(&format!("ulid: {name}"), "ulid", json!({"text": t}), res(e));
    }
    for (t, e) in [
        ("c1", "ok"),
        ("c9999999999", "ok"),
        ("c10000000000", "bad_slug"),
        ("c0", "bad_slug"),
        ("c01", "bad_slug"),
        ("C1", "bad_slug"),
        ("c", "bad_slug"),
        ("c1/", "bad_slug"),
        ("c+", "bad_slug"),
        ("c#", "bad_slug"),
        ("c-1", "bad_slug"),
    ] {
        f.case(&format!("car slug {t:?}"), "car_slug", json!({"text": t}), res(e));
    }
    f.case("car slug of id 1", "car_slug_of_id", json!({"id": 1}), json!({"text": "c1"}));
    f.case("car slug of id 1234567", "car_slug_of_id", json!({"id": 1234567}), json!({"text": "c1234567"}));
    f.case("car slug of id 0", "car_slug_of_id", json!({"id": 0}), res("bad_id"));
    for (t, e) in [
        ("ch-1765300000", "ok"),
        ("pc-1765300500", "ok"),
        ("ch-18446744073709551615", "ok"),
        ("ch-18446744073709551616", "bad_item_id"),
        ("ch-9007199254740993", "ok"),
        ("ch-0", "bad_item_id"),
        ("ch-01", "bad_item_id"),
        ("ch-", "bad_item_id"),
        ("pc-1a", "bad_item_id"),
        ("lc", "ok"),
        ("ld", "ok"),
        ("wu", "ok"),
        ("LC", "bad_item_id"),
        ("bh-1765380000", "ok"),
        ("bh-18446744073709551615", "ok"),
        ("bh-9007199254740993", "ok"),
        ("bh-18446744073709551616", "bad_item_id"),
        ("bh-0", "bad_item_id"),
        ("bh-01", "bad_item_id"),
        ("bh-", "bad_item_id"),
        ("bh-1a2b3c4d", "bad_item_id"),
        ("bh-1A2B3C4D", "bad_item_id"),
        ("cc-1a2b3c4d", "bad_item_id"),
        ("xx-1", "bad_item_id"),
    ] {
        f.case(&format!("item id {t:?}"), "item_id", json!({"text": t}), res(e));
    }
    for (t, z, e) in [
        ("0", true, "ok"),
        ("0", false, "bad_sched_id"),
        ("1", false, "ok"),
        ("9007199254740992", false, "ok"),
        ("9007199254740993", false, "ok"),
        ("18446744073709551615", false, "ok"),
        ("18446744073709551616", false, "bad_sched_id"),
        ("99999999999999999999", false, "bad_sched_id"),
        ("123456789012345678901", false, "bad_sched_id"),
        ("01", true, "bad_sched_id"),
        ("00", true, "bad_sched_id"),
        ("-1", true, "bad_sched_id"),
        ("+1", true, "bad_sched_id"),
        (" 1", true, "bad_sched_id"),
        ("", true, "bad_sched_id"),
    ] {
        f.case(&format!("sched_id {t:?} (zero_ok {z})"), "sched_id", json!({"text": t, "zero_ok": z}), res(e));
    }
    // B.1a "Carlink login name": the car slug inside a broker login name
    for (t, car) in [
        ("carlink-c1-0a1b2c3d", json!("c1")),
        ("carlink-c1234567890-ffffffff", json!("c1234567890")),
        ("carlink-c01-0a1b2c3d", Value::Null),
        ("carlink-c1-0A1B2C3D", Value::Null),
        ("carlink-c1-0a1b2c3", Value::Null),
        ("carlink-c1-0a1b2c3d4", Value::Null),
        ("carlink-c0-0a1b2c3d", Value::Null),
        ("carlink-c1", Value::Null),
        ("xcarlink-c1-0a1b2c3d", Value::Null),
        ("carlink-c1-0a1b2c3d ", Value::Null),
        ("carlink-c12345678901-0a1b2c3d", Value::Null),
    ] {
        f.case(&format!("login name {t:?}"), "login_car", json!({"text": t}), json!({"car": car}));
    }
    // B.2, I.2: the TLS pin (SHA-256 of the leaf certificate's SubjectPublicKeyInfo, 64 hex characters)
    let pin = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
    let pairs: Vec<String> = (0..32).map(|i| pin[i * 2..i * 2 + 2].to_uppercase()).collect();
    for (name, t, want) in [
        ("colon-separated upper-case pairs", pairs.join(":"), json!(pin)),
        ("64 lowercase hex characters", pin.to_string(), json!(pin)),
        ("pairs separated by spaces", pairs.join(" "), json!(pin)),
        ("with a trailing newline", format!("{pin}\n"), json!(pin)),
        ("63 hex characters", pin[..63].to_string(), Value::Null),
        ("65 hex characters", format!("{pin}0"), Value::Null),
        ("a g", format!("g{}", &pin[1..]), Value::Null),
        ("base64 text", "n4bQgYhMfWWaL-qgxVrQFaO_TxsrC4Is0V1sFbDwCgg".to_string(), Value::Null),
        ("empty", String::new(), Value::Null),
    ] {
        f.case(&format!("spki pin: {name}"), "spki_pin", json!({"text": t}), json!({"pin": want}));
    }
    f.case(
        "sched_id 2^53 + 1 stays exact",
        "sched_id",
        json!({"text": "9007199254740993", "zero_ok": false}),
        json!({"value": "9007199254740993", "above_2_53": true}),
    );
    let refused = |c: &str| json!({"result": "refused", "code": c});
    for (name, t, e) in [
        ("an integer", r#"{"pct":80}"#, ok()),
        ("80.0", r#"{"pct":80.0}"#, refused("bad_number")),
        ("8e1", r#"{"pct":8e1}"#, refused("bad_number")),
        ("8E1", r#"{"pct":8E1}"#, refused("bad_number")),
        ("1e2 in an array", r#"{"a":[1e2]}"#, refused("bad_number")),
        ("080", r#"{"pct":080}"#, refused("bad_number")),
        ("00", r#"{"pct":00}"#, refused("bad_number")),
        ("-0", r#"{"delta":-0}"#, refused("bad_number")),
        ("-0.0", r#"{"delta":-0.0}"#, refused("bad_number")),
        ("0", r#"{"pct":0}"#, ok()),
        ("-1", r#"{"delta":-1}"#, ok()),
        ("2^53-1", r#"{"n":9007199254740991}"#, ok()),
        ("-(2^53-1)", r#"{"n":-9007199254740991}"#, ok()),
        ("2^53", r#"{"n":9007199254740992}"#, refused("number_out_of_range")),
        ("-(2^53)", r#"{"n":-9007199254740992}"#, refused("number_out_of_range")),
        ("20 digits", r#"{"n":12345678901234567890}"#, refused("number_out_of_range")),
        ("+1", r#"{"n":+1}"#, refused("bad_json")),
        ("a bare minus", r#"{"n":-}"#, refused("bad_json")),
        ("NaN", r#"{"n":NaN}"#, refused("bad_json")),
        ("Infinity", r#"{"n":Infinity}"#, refused("bad_json")),
        ("a duplicate key", r#"{"a":1,"a":1}"#, refused("duplicate_key")),
        ("a duplicate key in a nested object", r#"{"args":{"pct":80,"pct":90}}"#, refused("duplicate_key")),
        ("a duplicate key in an object in an array", r#"{"items":[{"id":"wu","id":"wu"}]}"#, refused("duplicate_key")),
        ("a duplicate key spelled with an escape", r#"{"car":"c1","\u0063ar":"c2"}"#, refused("duplicate_key")),
        (
            "two car keys (status car + vehicle as car)",
            r#"{"v":1,"car":"c1","car":{"asleep":true}}"#,
            refused("duplicate_key"),
        ),
        ("the same key in two objects", r#"{"a":{"k":1},"b":{"k":1}}"#, ok()),
        ("a lone high surrogate", r#"{"msg":"\ud800"}"#, refused("lone_surrogate")),
        ("a lone low surrogate", r#"{"msg":"\udc00"}"#, refused("lone_surrogate")),
        ("a high surrogate then a non-surrogate escape", r#"{"msg":"\ud800\u0041"}"#, refused("lone_surrogate")),
        ("a surrogate pair in the wrong order", r#"{"msg":"\ude00\ud83d"}"#, refused("lone_surrogate")),
        ("a surrogate pair", r#"{"msg":"\ud83d\ude00"}"#, ok()),
        ("an array at the top", r#"[1]"#, refused("not_object")),
        ("a string at the top", r#""x""#, refused("not_object")),
        ("a trailing comma", r#"{"a":1,}"#, refused("bad_json")),
        ("text after the object", r#"{"a":1}x"#, refused("bad_json")),
        ("whitespace around", " \t\r\n{ \"a\" : 1 } \n", ok()),
        ("a raw control character in a string", "{\"msg\":\"a\u{1}b\"}", refused("bad_json")),
        ("a raw tab in a string", "{\"msg\":\"a\tb\"}", refused("bad_json")),
        ("a single-quoted string", r#"{'a':1}"#, refused("bad_json")),
        ("an unknown escape", r#"{"msg":"\q"}"#, refused("bad_json")),
        ("a non-ASCII key and value", r#"{"name":"Zuhause Süd"}"#, ok()),
        ("U+FEFF inside a string (not a BOM)", "{\"msg\":\"\u{feff}x\"}", ok()),
    ] {
        f.case(&format!("json: {name}"), "json", json!({"text": t}), e);
    }
    f.case("json: a UTF-8 BOM", "json", json!({"hex": "efbbbf7b2261223a317d"}), refused("bom"));
    f.case("json: invalid UTF-8", "json", json!({"hex": "7b226d7367223a22ff227d"}), refused("bad_utf8"));
    f.case("json: an overlong UTF-8 encoding", "json", json!({"hex": "7b226d7367223a22c0af227d"}), refused("bad_utf8"));
    f.case(
        "json: a UTF-8 encoded surrogate",
        "json",
        json!({"hex": "7b226d7367223a22eda080227d"}),
        refused("bad_utf8"),
    );
    // depth = the top object plus the nested arrays; serde_json's default recursion limit refuses 128 levels, and
    // the generator checks that it agrees on every edge
    let nest = |levels: usize| format!("{{\"a\":{}1{}}}", "[".repeat(levels - 1), "]".repeat(levels - 1));
    for (levels, accepted) in [(127, true), (128, false), (129, false)] {
        let t = nest(levels);
        assert_eq!(serde_json::from_str::<Value>(&t).is_ok(), accepted, "serde_json disagrees at depth {levels}");
        let (name, want) = if accepted {
            (format!("json: nesting of {levels}"), ok())
        } else {
            (format!("json: nesting of {levels} (too deep)"), refused("too_deep"))
        };
        f.case(&name, "json", json!({"text": t}), want);
    }
    // which fields may be negative (D.1)
    let schema = |t: &str, p: &Value| json!({"t": t, "payload": text(p)});
    let rf = |field: &str| json!({"result": "refused", "field": field});
    f.case("negative: status rssi -58", "schema", schema("status", &status_payload(&[])), ok());
    f.case("negative: status warmup pack temperatures", "schema", schema("status", &status_payload(&[])), ok());
    f.case(
        "negative: status last_seq -1 refused",
        "schema",
        schema("status", &status_payload(&[("last_seq", json!(-1))])),
        rf("last_seq"),
    );
    f.case("negative: status n -1 refused", "schema", schema("status", &status_payload(&[("n", json!(-1))])), rf("n"));
    f.case(
        "negative: status pi_ms -1 refused",
        "schema",
        schema("status", &status_payload(&[("pi_ms", json!(-1))])),
        rf("pi_ms"),
    );
    f.case("negative: sched lat/lon and warm-up temperatures", "schema", schema("sched", &sched_payload(&[])), ok());
    f.case(
        "negative: sched ver -1 refused",
        "schema",
        schema("sched", &sched_payload(&[("ver", json!(-1))])),
        rf("ver"),
    );
    f.case(
        "negative: res took_ms -1 refused",
        "schema",
        schema("res", &{
            let mut r = res_payload();
            r["took_ms"] = json!(-1);
            r
        }),
        rf("took_ms"),
    );
    f.case(
        "negative: res before value -3 (the result passes; the value is dropped by the D.6 filter)",
        "res_kept",
        json!({"verb": "set-charge-limit", "payload": text(&{
            let mut r = res_payload();
            r["before"] = json!({"limit_pct": -3});
            r
        })}),
        json!({"result": "ok", "before": {}, "after": {"limit_pct": 80}}),
    );
    f.case("negative: req seq -1 refused", "schema", schema("req", &req_payload(&[("seq", json!(-1))])), rf("seq"));
    f.case("negative: req tier -1 refused", "schema", schema("req", &req_payload(&[("tier", json!(-1))])), rf("tier"));
    f.case(
        "negative: req issued_ms -1 refused",
        "schema",
        schema("req", &req_payload(&[("issued_ms", json!(-1))])),
        rf("issued_ms"),
    );
    f.case(
        "unknown top-level keys are ignored (status)",
        "schema",
        schema("status", &status_payload(&[("future_key", json!({"x":1}))])),
        ok(),
    );
    f.case(
        "unknown top-level keys are ignored (req)",
        "schema",
        schema("req", &req_payload(&[("future_key", json!(1))])),
        ok(),
    );
    f.case(
        "negative: an unknown status key holding [-1] is ignored",
        "schema",
        schema("status", &status_payload(&[("x", json!([-1]))])),
        ok(),
    );
    f.case(
        "negative: status vehicle.bcs.doors_open -1 refused",
        "schema",
        schema("status", &{
            let mut s = status_payload(&[]);
            s["vehicle"]["bcs"]["doors_open"] = json!(-1);
            s
        }),
        rf("vehicle.bcs.doors_open"),
    );
    f.case(
        "negative: a sched item with days -1 refused",
        "schema",
        schema("sched", &{
            let mut s = sched_payload(&[]);
            s["items"][0]["days"] = json!(-1);
            s
        }),
        rf("items[0].days"),
    );
    f.case(
        "negative: a wu item with low_dc -289 (the lowest)",
        "schema",
        schema("sched", &{
            let mut s = sched_payload(&[]);
            s["items"][5]["low_dc"] = json!(-289);
            s
        }),
        ok(),
    );
    f.case(
        "null equals absent: status prev_conn null",
        "schema",
        schema("status", &status_payload(&[("prev_conn", Value::Null)])),
        ok(),
    );
    res_and_status_cases(&mut f);
    f
}

/// D.6 result and D.7 status schema edges, and what SM keeps of a result (`res_kept`).
fn res_and_status_cases(f: &mut File) {
    let schema = |t: &str, p: &Value| json!({"t": t, "payload": text(p)});
    let rf = |field: &str, why: &str| json!({"result": "refused", "field": field, "why": why});
    let res = |set: &[(&str, Value)], drop: &[&str]| {
        let mut r = res_payload();
        for (k, x) in set {
            r[*k] = x.clone();
        }
        for k in drop {
            r.as_object_mut().unwrap().remove(*k);
        }
        r
    };
    let accepted = json!({"v":1,"car":"c1","id":"01JF3Q8V7Y5K2M9N4P6R8T0W2X","seq":1043,"status":"accepted",
        "code":"ok","at_ms":1765390000100u64});
    let with = |base: &Value, k: &str, x: Value| {
        let mut r = base.clone();
        r[k] = x;
        r
    };
    f.case("res: accepted", "schema", schema("res", &accepted), ok());
    for k in ["took_ms", "log_n"] {
        f.case(
            &format!("res: accepted with the final-only key {k}"),
            "schema",
            schema("res", &with(&accepted, k, json!(1))),
            rf(k, "not_on_accepted"),
        );
    }
    f.case(
        "res: accepted with before",
        "schema",
        schema("res", &with(&accepted, "before", json!({}))),
        rf("before", "not_on_accepted"),
    );
    f.case(
        "res: final without log_n",
        "schema",
        schema("res", &res(&[], &["log_n"])),
        rf("log_n", "missing_or_not_a_non_negative_integer"),
    );
    f.case(
        "res: final with log_n 0",
        "schema",
        schema("res", &res(&[("log_n", json!(0))], &[])),
        rf("log_n", "out_of_range"),
    );
    f.case(
        "res: final without after",
        "schema",
        schema("res", &res(&[], &["after"])),
        rf("after", "missing_or_not_an_object"),
    );
    // sched on results (D.6): checked and kept only on done / refused changed_on_pi of an S verb, else ignored
    let sched = json!({"ver": 413, "item": "bh-1765380000"});
    let s_done = res(&[("sched", sched.clone()), ("before", json!({})), ("after", json!({}))], &[]);
    let rk = |name: &str, f: &mut File, verb: &str, p: &Value, e: Value| {
        f.case(&format!("res_kept: {name}"), "res_kept", json!({"verb": verb, "payload": text(p)}), e);
    };
    rk(
        "sched on done of sched-edit is kept",
        f,
        "sched-edit",
        &s_done,
        json!({"result": "ok", "sched": sched, "before": {}, "after": {}}),
    );
    rk(
        "sched on done of a non-S verb is dropped",
        f,
        "set-charge-limit",
        &s_done,
        json!({"result": "ok", "sched": null}),
    );
    rk(
        "sched on done of warmup-test-start is dropped (only the four D.6 verbs)",
        f,
        "warmup-test-start",
        &s_done,
        json!({"result": "ok", "sched": null}),
    );
    let conflict = with(&with(&s_done, "status", json!("refused")), "code", json!("changed_on_pi"));
    rk(
        "sched on refused changed_on_pi of sched-delete is kept",
        f,
        "sched-delete",
        &conflict,
        json!({"result": "ok", "sched": sched}),
    );
    let failed = with(&with(&s_done, "status", json!("failed")), "code", json!("timeout"));
    rk("sched on failed is dropped", f, "sched-edit", &failed, json!({"result": "ok", "sched": null}));
    let bad_failed = with(&failed, "sched", json!({"ver": 0, "item": "nope"}));
    rk(
        "a malformed sched on failed is ignored, not a refusal",
        f,
        "sched-edit",
        &bad_failed,
        json!({"result": "ok", "sched": null}),
    );
    rk(
        "sched on accepted is ignored, not a refusal",
        f,
        "sched-edit",
        &with(&accepted, "sched", sched.clone()),
        json!({"result": "ok", "sched": null}),
    );
    f.case(
        "res: sched ver 0 on done refused (S.2: ver >= 1)",
        "schema",
        schema("res", &with(&s_done, "sched", json!({"ver": 0, "item": "bh-1765380000"}))),
        rf("sched.ver", "out_of_range"),
    );
    f.case(
        "res: sched read_back false on a car-item done",
        "schema",
        schema("res", &with(&s_done, "sched", json!({"ver": 412, "item": "ch-1765300000", "read_back": false}))),
        ok(),
    );
    f.case(
        "res: sched read_back true refused",
        "schema",
        schema("res", &with(&s_done, "sched", json!({"ver": 412, "item": "ch-1765300000", "read_back": true}))),
        rf("sched.read_back", "only_false"),
    );
    f.case(
        "res: sched read_back on changed_on_pi refused",
        "schema",
        schema("res", &with(&conflict, "sched", json!({"ver": 412, "item": "ch-1765300000", "read_back": false}))),
        rf("sched.read_back", "only_on_done"),
    );
    rk(
        "before/after keys outside the verb's whitelist are dropped",
        f,
        "set-charge-limit",
        &res(&[("before", json!({"limit_pct": 90, "locked": true})), ("after", json!({"limit_pct": "x-y"}))], &[]),
        json!({"result": "ok", "before": {"limit_pct": 90}, "after": {}}),
    );
    rk(
        "a before/after null is kept (the Pi could not read it)",
        f,
        "set-charge-limit",
        &res(&[("after", json!({"limit_pct": null}))], &[]),
        json!({"result": "ok", "before": {"limit_pct": 90}, "after": {"limit_pct": null}}),
    );
    // status (D.7, S.5)
    let st = |k: &str, x: Value| status_payload(&[(k, x)]);
    f.case(
        "status: allow with internal refused (only the I.7 group names)",
        "schema",
        schema("status", &st("allow", json!(["comfort", "internal"]))),
        rf("allow", "unknown_group"),
    );
    for g in ["basic", "system"] {
        f.case(
            &format!("status: allow with {g} refused (not a Pi switch)"),
            "schema",
            schema("status", &st("allow", json!([g]))),
            rf("allow", "unknown_group"),
        );
    }
    f.case(
        "status: allow with every switchable group",
        "schema",
        schema(
            "status",
            &st(
                "allow",
                json!([
                    "security",
                    "access",
                    "charging",
                    "comfort",
                    "schedules",
                    "alerts",
                    "media",
                    "software",
                    "admin"
                ]),
            ),
        ),
        ok(),
    );
    let wu = |state: &str, how: Option<&str>| {
        let mut w = status_payload(&[])["warmup"].clone();
        w["state"] = json!(state);
        match how {
            Some(h) => w["how"] = json!(h),
            None => {
                w.as_object_mut().unwrap().remove("how");
            }
        }
        st("warmup", w)
    };
    f.case("status: warmup waiting without how", "schema", schema("status", &wu("waiting", None)), ok());
    f.case(
        "status: warmup waiting with how refused (S.5: only while heating)",
        "schema",
        schema("status", &wu("waiting", Some("manual"))),
        rf("warmup.how", "only_while_heating"),
    );
    f.case(
        "status: warmup off with how refused",
        "schema",
        schema("status", &wu("off", Some("climate"))),
        rf("warmup.how", "only_while_heating"),
    );
    f.case(
        "status: warmup heating without how refused",
        "schema",
        schema("status", &wu("heating", None)),
        rf("warmup.how", "missing_while_heating"),
    );
    f.case(
        "status: warmup heating with how heat refused",
        "schema",
        schema("status", &wu("heating", Some("heat"))),
        rf("warmup.how", "not_in_list"),
    );
    f.case(
        "status: warmup heating with how defrost refused (v1.2: manual, climate, max)",
        "schema",
        schema("status", &wu("heating", Some("defrost"))),
        rf("warmup.how", "not_in_list"),
    );
    f.case("status: warmup heating with how max", "schema", schema("status", &wu("heating", Some("max"))), ok());
    for state in carlink::msg::WARMUP_STATES {
        let how = (*state == "heating").then_some("manual");
        f.case(&format!("status: warmup state {state}"), "schema", schema("status", &wu(state, how)), ok());
    }
    f.case(
        "status: warmup state cool refused",
        "schema",
        schema("status", &wu("cool", None)),
        rf("warmup.state", "not_in_list"),
    );
    f.case(
        "status: warmup cooldown with how refused",
        "schema",
        schema("status", &wu("cooldown", Some("manual"))),
        rf("warmup.how", "only_while_heating"),
    );
    // S.5 `held`: a Stop holds automatic heating back until the next window, in any state
    let wu_held = |state: &str, how: Option<&str>, held: Value| {
        let mut s = wu(state, how);
        s["warmup"]["held"] = held;
        s
    };
    f.case("status: warmup waiting, held", "schema", schema("status", &wu_held("waiting", None, json!(true))), ok());
    f.case(
        "status: warmup heating, held (the off of the Stop failed)",
        "schema",
        schema("status", &wu_held("heating", Some("manual"), json!(true))),
        ok(),
    );
    f.case(
        "status: warmup held null (as absent)",
        "schema",
        schema("status", &wu_held("waiting", None, Value::Null)),
        ok(),
    );
    f.case(
        "status: warmup held 1 refused (not a bool)",
        "schema",
        schema("status", &wu_held("waiting", None, json!(1))),
        rf("held", "not_a_bool"),
    );
    let wu_msg = |state: &str, msg: String| {
        let mut s = wu(state, None);
        s["warmup"]["msg"] = json!(msg);
        s
    };
    f.case(
        "status: warmup error with a msg of 200 characters",
        "schema",
        schema("status", &wu_msg("error", "\u{e9}".repeat(200))),
        ok(),
    );
    f.case(
        "status: warmup error with a msg of 201 characters refused",
        "schema",
        schema("status", &wu_msg("error", "\u{e9}".repeat(201))),
        rf("warmup.msg", "too_long"),
    );
    f.case(
        "status: warmup waiting with a msg refused (only on error)",
        "schema",
        schema("status", &wu_msg("waiting", "x".to_string())),
        rf("warmup.msg", "only_on_error"),
    );
    // D.1: senders omit empty optional fields; a receiver takes null as absent
    f.case("status: busy null (as absent)", "schema", schema("status", &st("busy", Value::Null)), ok());
    f.case(
        "status: busy with id and verb",
        "schema",
        schema("status", &st("busy", json!({"id": "01JF3Q8V7Y5K2M9N4P6R8T0W2X", "verb": "lock"}))),
        ok(),
    );
    f.case(
        "status: vehicle gear null and no gear_age_ms",
        "schema",
        schema("status", &{
            let mut s = status_payload(&[]);
            s["vehicle"]["gear"] = Value::Null;
            s["vehicle"].as_object_mut().unwrap().remove("gear_age_ms");
            s
        }),
        ok(),
    );
    // D.7: a member of vehicle the Pi has not read is absent (a build with no BLE executor)
    f.case(
        "status: from a system-verbs-only Pi",
        "schema",
        schema("status", &{
            let mut s = status_payload(&[]);
            s["session"] = json!({"vcsec": false, "infotainment": false});
            s.as_object_mut().unwrap().remove("rssi");
            s["vehicle"] = json!({"gear": "P", "gear_age_ms": 1000});
            s["verbs"] = json!(["ping", "cancel", "log-sync", "rotate-key"]);
            s
        }),
        ok(),
    );
    f.case("status: vehicle {}", "schema", schema("status", &st("vehicle", json!({}))), ok());
    f.case("status: allow empty", "schema", schema("status", &st("allow", json!([]))), ok());
    // D.7 relock_s (I.6): the Pi's auto-relock window
    for (r, want) in
        [(30, ok()), (300, ok()), (29, rf("relock_s", "out_of_range")), (301, rf("relock_s", "out_of_range"))]
    {
        f.case(&format!("status: relock_s {r}"), "schema", schema("status", &st("relock_s", json!(r))), want);
    }
}

/// The P-256 point of a fixed made-up scalar, base64url uncompressed (for `key-add`).
fn p256_pub(scalar: u8) -> (String, String) {
    use p256::elliptic_curve::sec1::ToSec1Point;
    let sk = p256::SecretKey::from_slice(&[scalar; 32]).unwrap();
    let pt = sk.public_key().to_sec1_point(false);
    let cpt = sk.public_key().to_sec1_point(true);
    (b64url(pt.as_bytes()), b64url(cpt.as_bytes()))
}

fn envelope_file() -> File {
    let mut f = File::new(
        "envelope.json",
        "D.1, D.2, D.6 to D.9, I.3, G.6",
        "seal: the signed message bytes (tag, 0x00, payload) and the signature (Ed25519, deterministic) for a \
         payload; envelope is how this crate writes the outer object (any key order and whitespace is accepted). \
         open: what a receiver does with an MQTT payload that arrived on the topic of type t, with the pinned key \
         of `pinned` (or pinned_pub/pinned_kid): drop codes, checked in this order: too_large, bad_outer (detail: \
         json, keys, v, type), wrong_type, wrong_kid, bad_outer (detail: p, sig, sig_length), bad_signature, \
         bad_payload (detail: the json code), \
         bad_version. legacy_verify_accepts (only on the crafted Ed25519 cases) says what a non-strict verify \
         would have answered: informative, it is why verify_strict is the rule.",
    );
    f.fixtures = keys_fixture();
    let payloads = [
        ("req", "sm", text(&req_payload(&[]))),
        ("res", "pi", text(&res_payload())),
        ("status", "pi", text(&status_payload(&[]))),
        ("log", "pi", text(&log_payload())),
        ("sched", "pi", text(&sched_payload(&[]))),
        ("will", "pi", text(&will_payload())),
    ];
    for (t, signer, p) in &payloads {
        f.case(&format!("schema of the {t} payload"), "schema", json!({"t": t, "payload": p}), ok());
        f.case(&format!("seal {t}"), "seal", json!({"signer": signer, "t": t, "payload": {"text": p}}), Value::Null);
        let env = run("seal", &json!({"signer": signer, "t": t, "payload": {"text": p}}))["envelope"].clone();
        f.case(
            &format!("open {t}"),
            "open",
            json!({"t": t, "pinned": signer, "envelope": {"text": env}}),
            json!({"result": "ok", "payload": p}),
        );
    }
    let sm = key("sm");
    let pi = key("pi");
    let res_p = text(&res_payload()).into_bytes();
    let res_env = envelope::seal(Kind::Res, &pi, &res_p);
    let o = envelope::read_outer(&res_env).ok().unwrap();
    let drop = |code: &str| json!({"result": "drop", "code": code});
    let dropd = |code: &str, d: &str| json!({"result": "drop", "code": code, "detail": d});
    let env_text = |b: &[u8]| json!({"text": String::from_utf8(b.to_vec()).unwrap()});
    // the type is bound to the signature
    let retag = envelope::outer("status", &o.kid, &o.p, &o.sig);
    f.case(
        "res bytes and signature presented as a status (t changed)",
        "open",
        json!({"t": "status", "pinned": "pi", "envelope": env_text(&retag)}),
        drop("bad_signature"),
    );
    f.case(
        "a res on the status topic",
        "open",
        json!({"t": "status", "pinned": "pi", "envelope": env_text(&res_env)}),
        drop("wrong_type"),
    );
    let unknown_t = envelope::outer("pair", &o.kid, &o.p, &o.sig);
    f.case(
        "an unknown t",
        "open",
        json!({"t": "res", "pinned": "pi", "envelope": env_text(&unknown_t)}),
        drop("wrong_type"),
    );
    f.case(
        "a res verified with the SM key (wrong kid)",
        "open",
        json!({"t": "res", "pinned": "sm", "envelope": env_text(&res_env)}),
        drop("wrong_kid"),
    );
    let forged_kid =
        envelope::outer("res", &kid_of("pi"), &b64url(&res_p), &b64url(&envelope::sign(Kind::Res, &sm, &res_p)));
    f.case(
        "signed by another key under the pinned kid",
        "open",
        json!({"t": "res", "pinned": "pi", "envelope": env_text(&forged_kid)}),
        drop("bad_signature"),
    );
    // outer object
    let (k, p, sg) = (&o.kid, &o.p, &o.sig);
    let outer_cases: Vec<(&str, String, Value)> = vec![
        (
            "keys in another order with whitespace",
            format!("{{ \"sig\" : \"{sg}\",\n \"p\":\"{p}\", \"kid\":\"{k}\", \"t\":\"res\", \"v\":1 }}"),
            ok(),
        ),
        (
            "an extra outer key",
            format!(r#"{{"v":1,"t":"res","kid":"{k}","p":"{p}","sig":"{sg}","x":1}}"#),
            dropd("bad_outer", "keys"),
        ),
        (
            "a missing outer key (sig)",
            format!(r#"{{"v":1,"t":"res","kid":"{k}","p":"{p}"}}"#),
            dropd("bad_outer", "keys"),
        ),
        (
            "a missing outer key (v)",
            format!(r#"{{"t":"res","kid":"{k}","p":"{p}","sig":"{sg}"}}"#),
            dropd("bad_outer", "keys"),
        ),
        (
            "a duplicate outer key",
            format!(r#"{{"v":1,"t":"res","t":"res","kid":"{k}","p":"{p}","sig":"{sg}"}}"#),
            dropd("bad_outer", "json"),
        ),
        (
            "a duplicate outer key replacing a missing one",
            format!(r#"{{"v":1,"t":"res","kid":"{k}","p":"{p}","p":"{p}"}}"#),
            dropd("bad_outer", "json"),
        ),
        ("v 2", format!(r#"{{"v":2,"t":"res","kid":"{k}","p":"{p}","sig":"{sg}"}}"#), dropd("bad_outer", "v")),
        (
            "v as a string",
            format!(r#"{{"v":"1","t":"res","kid":"{k}","p":"{p}","sig":"{sg}"}}"#),
            dropd("bad_outer", "v"),
        ),
        ("v 1.0", format!(r#"{{"v":1.0,"t":"res","kid":"{k}","p":"{p}","sig":"{sg}"}}"#), dropd("bad_outer", "json")),
        ("t as a number", format!(r#"{{"v":1,"t":1,"kid":"{k}","p":"{p}","sig":"{sg}"}}"#), dropd("bad_outer", "type")),
        ("sig null", format!(r#"{{"v":1,"t":"res","kid":"{k}","p":"{p}","sig":null}}"#), dropd("bad_outer", "type")),
        (
            "p with = padding",
            format!(r#"{{"v":1,"t":"res","kid":"{k}","p":"{p}=","sig":"{sg}"}}"#),
            dropd("bad_outer", "p"),
        ),
        (
            "p with a standard-alphabet character (+)",
            format!(r#"{{"v":1,"t":"res","kid":"{k}","p":"+{}","sig":"{sg}"}}"#, &p[1..]),
            dropd("bad_outer", "p"),
        ),
        (
            "sig with whitespace",
            format!(r#"{{"v":1,"t":"res","kid":"{k}","p":"{p}","sig":"{} {}"}}"#, &sg[..40], &sg[40..]),
            dropd("bad_outer", "sig"),
        ),
        (
            "sig of 63 bytes",
            format!(
                r#"{{"v":1,"t":"res","kid":"{k}","p":"{p}","sig":"{}"}}"#,
                b64url(&enc::b64url_decode(sg).unwrap()[..63])
            ),
            dropd("bad_outer", "sig_length"),
        ),
        (
            "sig of 65 bytes",
            format!(
                r#"{{"v":1,"t":"res","kid":"{k}","p":"{p}","sig":"{}"}}"#,
                b64url(&[enc::b64url_decode(sg).unwrap(), vec![0]].concat())
            ),
            dropd("bad_outer", "sig_length"),
        ),
        ("an array outer", format!(r#"[1,"res","{k}","{p}","{sg}"]"#), dropd("bad_outer", "json")),
        (
            "kid in upper case",
            format!(r#"{{"v":1,"t":"res","kid":"{}","p":"{p}","sig":"{sg}"}}"#, k.to_uppercase()),
            drop("wrong_kid"),
        ),
    ];
    for (name, t, e) in outer_cases {
        f.case(&format!("outer: {name}"), "open", json!({"t": "res", "pinned": "pi", "envelope": {"text": t}}), e);
    }
    // the payload (signed correctly, refused after the signature)
    let signed_bad = |bytes: &[u8]| {
        let env = envelope::seal(Kind::Res, &pi, bytes);
        json!({"t": "res", "pinned": "pi", "envelope": {"text": String::from_utf8(env).unwrap()}})
    };
    let base = text(&res_payload());
    f.case(
        "payload: a duplicate inner key",
        "open",
        signed_bad(base.replacen("\"code\":\"ok\"", "\"code\":\"ok\",\"code\":\"ok\"", 1).as_bytes()),
        dropd("bad_payload", "duplicate_key"),
    );
    f.case(
        "payload: a duplicate key inside before",
        "open",
        signed_bad(base.replacen("{\"limit_pct\":90}", "{\"limit_pct\":90,\"limit_pct\":91}", 1).as_bytes()),
        dropd("bad_payload", "duplicate_key"),
    );
    let mut bom = vec![0xEF, 0xBB, 0xBF];
    bom.extend_from_slice(base.as_bytes());
    f.case("payload: a BOM", "open", signed_bad(&bom), dropd("bad_payload", "bom"));
    f.case(
        "payload: an unpaired surrogate",
        "open",
        signed_bad(base.replacen("\"msg\":\"\"", "\"msg\":\"\\ud83d\"", 1).as_bytes()),
        dropd("bad_payload", "lone_surrogate"),
    );
    f.case(
        "payload: a float",
        "open",
        signed_bad(base.replacen("\"attempts\":1", "\"attempts\":1.0", 1).as_bytes()),
        dropd("bad_payload", "bad_number"),
    );
    f.case("payload: v 2", "open", signed_bad(base.replacen("\"v\":1", "\"v\":2", 1).as_bytes()), drop("bad_version"));
    f.case("payload: v missing", "open", signed_bad(base.replacen("\"v\":1,", "", 1).as_bytes()), drop("bad_version"));
    f.case(
        "payload: invalid UTF-8",
        "open",
        signed_bad(&[b"{\"v\":1,\"msg\":\"".as_slice(), &[0xff], b"\"}"].concat()),
        dropd("bad_payload", "bad_utf8"),
    );
    f.case("payload: not an object", "open", signed_bad(b"[1]"), dropd("bad_payload", "not_object"));
    f.case(
        "payload: an unknown top-level key (accepted)",
        "open",
        signed_bad(base.replacen("\"v\":1", "\"v\":1,\"future\":[1,2]", 1).as_bytes()),
        ok(),
    );
    // size caps: each type at its cap and one byte over
    for (t, signer, p) in &payloads {
        let kind = Kind::from_name(t).unwrap();
        let k = key(signer);
        let mut pv: Value = serde_json::from_str(p).unwrap();
        let fit = |pv: &Value| envelope::seal(kind, &k, text(pv).as_bytes()).len();
        pv["pad"] = json!("");
        let mut pad = (kind.cap() - fit(&pv)) * 3 / 4 + 3;
        pv["pad"] = json!("x".repeat(pad));
        while fit(&pv) > kind.cap() {
            pad -= 1;
            pv["pad"] = json!("x".repeat(pad));
        }
        let env = envelope::seal(kind, &k, text(&pv).as_bytes());
        let spaces = kind.cap() - env.len();
        let at_cap = format!("{{{}{}", " ".repeat(spaces), &String::from_utf8(env).unwrap()[1..]);
        assert_eq!(at_cap.len(), kind.cap());
        let over = format!("{{ {}", &at_cap[1..]);
        f.case(
            &format!("size: {t} at its cap ({} bytes)", kind.cap()),
            "open",
            json!({"t": t, "pinned": signer, "envelope": {"text": at_cap}}),
            ok(),
        );
        f.case(
            &format!("size: {t} one byte over its cap"),
            "open",
            json!({"t": t, "pinned": signer, "envelope": {"text": over}}),
            drop("too_large"),
        );
    }
    // the largest sched (S.2, K.1): 43 charge items, 20 battery_heat items with every field at its longest and all 7
    // `times`, and `wu`, every name 40 x U+1F600; it fits 64 KiB with raw UTF-8 and with every character escaped
    let name: String = "\u{1F600}".repeat(40);
    let mut big = Vec::new();
    for n in 0..43u64 {
        big.push(
            json!({"id": format!("ch-{}", 18_446_744_073_709_551_572u64 + n), "type":"charge","ver":9007199254740991u64,
            "origin":"car","at_ms":9007199254740991u64,"name": name,
            "days":127,"start":1438,"end":1439,"one_time":false,"enabled":true,"lat":-89999999,"lon":-179999999}),
        );
    }
    for n in 0..20u64 {
        big.push(json!({"id": format!("bh-{}", 18_446_744_073_709_551_596u64 + n), "type":"battery_heat",
            "ver":9007199254740991u64,"origin":"app","at_ms":9007199254740991u64,"name": name,"days":127,"start":1439,
            "max_minutes":120,"one_time":false,
            "times":{"sun":1438,"mon":1438,"tue":1438,"wed":1438,"thu":1438,"fri":1438,"sat":1438},
            "target_dc":378,"start_below_dc":378,"enabled":false}));
    }
    big.push(json!({"id":"wu","type":"warmup","ver":9007199254740991u64,"origin":"app","at_ms":9007199254740991u64,
        "on":false,"mode":"range","low_dc":-289,"high_dc":-262,"target_dc":378,"how":"climate","start":1438,"end":1439,"days":127}));
    let big_v = sched_payload(&[("items", json!(big)), ("ver", json!(9007199254740991u64))]);
    let big_raw = text(&big_v);
    let big_esc = big_raw.replace('\u{1F600}', "\\ud83d\\ude00");
    for (label, big_p) in [("raw UTF-8", &big_raw), ("every name character escaped", &big_esc)] {
        let big_env = envelope::seal(Kind::Sched, &pi, big_p.as_bytes());
        assert!(big_env.len() <= Kind::Sched.cap(), "{label}: {}", big_env.len());
        f.case(
            &format!("size: the largest sched ({label}, {} bytes)", big_env.len()),
            "open",
            json!({"t": "sched", "pinned": "pi", "envelope": {"text": String::from_utf8(big_env).unwrap()}}),
            ok(),
        );
        f.case(
            &format!("schema: the largest sched ({label})"),
            "schema",
            json!({"t": "sched", "payload": big_p}),
            ok(),
        );
    }
    // Ed25519 edge cases (on a req signed by the SM key, verified with the pinned SM key)
    let req_p = text(&req_payload(&[])).into_bytes();
    let msg = envelope::signed_message(Kind::Req, &req_p);
    let good = envelope::sign(Kind::Req, &sm, &req_p);
    let with_sig =
        |sig: &[u8]| String::from_utf8(envelope::outer("req", &kid_of("sm"), &b64url(&req_p), &b64url(sig))).unwrap();
    let ed = |name: &str, f: &mut File, env: String, pin: Option<&str>, e: Value| {
        let mut input = json!({"t": "req", "pinned": "sm", "envelope": {"text": env}, "show_legacy": true});
        if let Some(pk) = pin {
            input["pinned_pub"] = json!(pk);
            input["pinned_kid"] = json!(kid_of("sm"));
        }
        f.case(&format!("ed25519: {name}"), "open", input, e);
    };
    ed("the good signature", &mut f, with_sig(&good), None, json!({"result": "ok", "legacy_verify_accepts": true}));
    for (label, byte, bitn) in [("R", 0usize, 0u8), ("R", 31, 7), ("S", 32, 0), ("S", 63, 4)] {
        let mut b = good;
        b[byte] ^= 1 << bitn;
        ed(
            &format!("one bit flipped in {label} (byte {byte}, bit {bitn})"),
            &mut f,
            with_sig(&b),
            None,
            json!({"result": "drop", "code": "bad_signature", "legacy_verify_accepts": false}),
        );
    }
    let mut flipped_p = req_p.clone();
    let at = flipped_p.len() - 3;
    flipped_p[at] ^= 1;
    let env = String::from_utf8(envelope::outer("req", &kid_of("sm"), &b64url(&flipped_p), &b64url(&good))).unwrap();
    ed(
        "one bit flipped in the payload",
        &mut f,
        env,
        None,
        json!({"result": "drop", "code": "bad_signature", "legacy_verify_accepts": false}),
    );
    let ver_tag_sig = sm.sign(&envelope::signed_message(Kind::Res, &req_p)).to_bytes();
    ed(
        "the payload signed under the res tag, sent as req",
        &mut f,
        with_sig(&ver_tag_sig),
        None,
        json!({"result": "drop", "code": "bad_signature"}),
    );
    let no_tag = sm.sign(&req_p).to_bytes();
    ed(
        "the bare payload signed (no tag)",
        &mut f,
        with_sig(&no_tag),
        None,
        json!({"result": "drop", "code": "bad_signature"}),
    );
    ed(
        "non-canonical S (S + L)",
        &mut f,
        with_sig(&s_plus_l(&good)),
        None,
        json!({"result": "drop", "code": "bad_signature"}),
    );
    let mut high = good;
    high[63] |= 0xe0;
    ed("S with the top 3 bits set", &mut f, with_sig(&high), None, json!({"result": "drop", "code": "bad_signature"}));
    let identity = enc::hex_decode(SMALL_ORDER[0].1).unwrap().try_into().unwrap();
    let small_r = sig_with_r(&seed(SM_SEED), &identity, &msg);
    ed(
        "small-order R (identity) satisfying the cofactorless equation",
        &mut f,
        with_sig(&small_r),
        None,
        json!({"result": "drop", "code": "bad_signature", "legacy_verify_accepts": true}),
    );
    let nc_identity = p_plus(1, false);
    let nc_r = sig_with_r(&seed(SM_SEED), &nc_identity, &msg);
    ed(
        "non-canonical R (identity encoded as y = p + 1; also small order, so it overlaps the small-order R case)",
        &mut f,
        with_sig(&nc_r),
        None,
        json!({"result": "drop", "code": "bad_signature"}),
    );
    // weak pinned keys, isolated: R = [r]B (large order, canonical) and S = r, with k = H(R ‖ A ‖ M) a multiple of
    // the key's order, so [k]A is the identity and the cofactorless equation holds. Only the check on A refuses
    // these: `legacy_verify_accepts: true` proves it (the generator asserts it).
    for ((label, hex), order) in SMALL_ORDER.iter().zip([1u64, 2, 4, 4, 8, 8, 8, 8]) {
        let a: [u8; 32] = enc::hex_decode(hex).unwrap().try_into().unwrap();
        ed(
            &format!("weak pinned key ({label}), R = [r]B, S = r, k = 0 mod {order}"),
            &mut f,
            with_sig(&sig_for_weak_key(&a, order, &msg)),
            Some(hex),
            json!({"result": "drop", "code": "bad_signature", "legacy_verify_accepts": true}),
        );
    }
    ed(
        "non-canonical pinned key (identity as y = p + 1), R = [r]B, S = r",
        &mut f,
        with_sig(&sig_for_weak_key(&nc_identity, 1, &msg)),
        Some(&enc::hex_lower(&nc_identity)),
        json!({"result": "drop", "code": "bad_signature", "legacy_verify_accepts": true}),
    );
    let zero_sig = [0u8; 64];
    ed(
        "an all-zero signature",
        &mut f,
        with_sig(&zero_sig),
        None,
        json!({"result": "drop", "code": "bad_signature", "legacy_verify_accepts": false}),
    );
    f
}

/// Valid args per wire verb (the base case), for the registry.
fn base_args(verb: &str) -> Value {
    let (p256, _) = p256_pub(7);
    match verb {
        "door-open" | "door-close" => json!({"door": "driver_front"}),
        "tonneau" => json!({"action": "close"}),
        "set-charge-limit" => json!({"pct": 80}),
        "set-charging-amps" => json!({"amps": 16}),
        "climate-set-temp" => json!({"driver_dc": 215}),
        "defrost-max"
        | "battery-precondition"
        | "steering-heater"
        | "bioweapon-mode"
        | "guest-mode"
        | "keep-accessory"
        | "low-power-mode" => json!({"on": true}),
        "seat-heater" => json!({"seat": "fl", "level": 2}),
        "seat-cooler" => json!({"seat": "fr", "level": 1}),
        "auto-seat-climate" => json!({"seat": "fl", "on": true}),
        "climate-keeper" => json!({"mode": "keep"}),
        "cabin-overheat" => json!({"on": true, "fan_only": false}),
        "cop-temp" => json!({"level": "medium"}),
        "sunroof" => json!({"action": "close"}),
        "volume" => json!({"abs_x10": 55}),
        "speed-limit-set" => json!({"mph": 65}),
        "speed-limit-activate" | "speed-limit-deactivate" | "speed-limit-clear-pin" => json!({"pin": "0420"}),
        "valet-mode" => json!({"on": true, "pin": "0420"}),
        "pin-to-drive" => json!({"on": true, "pin": "0420"}),
        "sw-update-schedule" => json!({"offset_s": 3600}),
        "set-vehicle-name" => json!({"name": "Test car"}),
        "key-add" => json!({"pub": p256, "role": "driver", "form": "ios_device"}),
        "key-remove" => json!({"pub": p256}),
        "key-temporary" => json!({"pub": p256, "seconds": 3600, "role": "driver", "form": "android_device"}),
        "sched-add" => {
            json!({"base_version": 412, "type": "charge", "name": "Home", "days": 62, "start": 120, "end": 360,
                              "one_time": false, "enabled": true, "lat": 37774899, "lon": -122419403})
        }
        "sched-edit" => {
            json!({"base_version": 412, "item": "ch-1765300000", "type": "charge", "days": 62, "start": 120,
                               "one_time": false, "enabled": true, "lat": 37774899, "lon": -122419403})
        }
        "sched-delete" => json!({"base_version": 412, "item": "ch-1765300000"}),
        "warmup-set" => json!({"base_version": 412, "on": true, "mode": "range", "low_dc": -50, "high_dc": 50,
                               "target_dc": 156, "how": "manual", "start": 240, "end": 420, "days": 127}),
        "cancel" => json!({"all": true}),
        "log-sync" => json!({"from_n": 5500}),
        "rotate-key" => json!({"new_pub": keys::key_text(keys::Side::Sm, &pub_of("sm2")), "new_kid": kid_of("sm2")}),
        "scheduled-charging" => json!({"enabled": true, "minutes": 120}),
        "scheduled-departure" => {
            json!({"enabled": true, "minutes": 420, "precond": "weekdays", "off_peak": "off", "off_peak_end": 360})
        }
        "charge-schedule-add" => {
            json!({"sched_id": "1765300000", "name": "Home", "days": 62, "start": 120, "lat": 37774899, "lon": -122419403, "enabled": true, "one_time": false})
        }
        "precondition-schedule-add" => {
            json!({"sched_id": "1765300500", "days": 62, "precondition_time": 450, "lat": 37774899, "lon": -122419403, "enabled": true, "one_time": false})
        }
        "charge-schedule-remove" | "precondition-schedule-remove" => json!({"sched_id": "1765300000"}),
        "charge-schedule-remove-batch" | "precondition-schedule-remove-batch" => {
            json!({"home": true, "work": false, "other": false})
        }
        _ => json!({}),
    }
}

fn with(base: &Value, k: &str, v: Value) -> Value {
    let mut b = base.clone();
    if v.is_null() {
        b.as_object_mut().unwrap().remove(k);
    } else {
        b[k] = v;
    }
    b
}

fn registry_file() -> File {
    let mut f = File::new(
        "registry.json",
        "E.1 to E.4, S.3, S.7, L, D.3",
        "verb: every registry row (wire verbs and internal rows): group, tier, wake, window, state keys, CAN \
         signals, evidence, phase, backend, admin_only_verb. For verbs whose tier, group or wake depends on args, \
         the row's tier is the highest and args cases give each value. name: how an envelope's verb name is \
         classified (blocked_verb, unknown_verb for reserved, internal and unknown names). args: the args \
         validator and, when valid, tier(), group(), wake(), the Pi-only, Park-exempt and opening flags, and \
         est_ms (D.3: 3000 VCSEC, 5000 infotainment, null when no BLE send; see the README), and resend (I.5: \
         safe or once; a send with no usable answer is sent again only for safe; powered motions are once). \
         cable_check: the GVD.Charge charging_state check of charge-port-open and charge-cable-unlatch (null = \
         absent or unreadable): ok or precondition. On \
         bad_args, field and why are informative (SM's 400 names the field; the Pi sends only bad_args).",
    );
    for v in registry::VERBS {
        f.case(&format!("verb {}", v.name), "verb", json!({"verb": v.name}), Value::Null);
    }
    for (n, class) in registry::BLOCKED
        .iter()
        .map(|n| (*n, "blocked_verb"))
        .chain(registry::RESERVED.iter().map(|n| (*n, "reserved (unknown_verb)")))
    {
        f.case(&format!("name {n}"), "name", json!({"verb": n}), json!({"class": class}));
    }
    for n in ["charge-schedule-add", "scheduled-charging", "precondition-schedule-remove-batch"] {
        f.case(
            &format!("name {n}"),
            "name",
            json!({"verb": n}),
            json!({"class": "internal (unknown_verb on the wire)"}),
        );
    }
    for n in ["key-add-owner", "Lock", "lock ", "navigation_share", ""] {
        f.case(&format!("name {n:?}"), "name", json!({"verb": n}), json!({"class": "unknown_verb"}));
    }
    f.case("name lock", "name", json!({"verb": "lock"}), json!({"class": "verb"}));
    // every verb's base args
    for v in registry::VERBS {
        f.case(&format!("{} base args", v.name), "args", json!({"verb": v.name, "args": base_args(v.name)}), ok());
        if v.custom.is_none() {
            let extra = with(&base_args(v.name), "zz_unknown", json!(1));
            f.case(
                &format!("{} unknown arg key", v.name),
                "args",
                json!({"verb": v.name, "args": extra}),
                json!({"result": "bad_args", "field": "zz_unknown"}),
            );
        }
    }
    let bad = |field: &str| json!({"result": "bad_args", "field": field});
    let okt = |tier: u8, group: &str| json!({"result": "ok", "tier": tier, "group": group});
    let mut a = |name: &str, verb: &str, args: Value, e: Value| {
        f.case(name, "args", json!({"verb": verb, "args": args}), e);
    };
    // ranges (K.1)
    for (pct, e) in [(49, bad("pct")), (50, ok()), (100, ok()), (101, bad("pct")), (-1, bad("pct"))] {
        a(&format!("set-charge-limit pct {pct}"), "set-charge-limit", json!({"pct": pct}), e);
    }
    a("set-charge-limit pct as a string", "set-charge-limit", json!({"pct": "80"}), bad("pct"));
    a("set-charge-limit pct true", "set-charge-limit", json!({"pct": true}), bad("pct"));
    a("set-charge-limit pct null (absent)", "set-charge-limit", json!({"pct": null}), bad("pct"));
    for (amps, e) in [(0, bad("amps")), (1, ok()), (80, ok()), (81, bad("amps"))] {
        a(&format!("set-charging-amps {amps}"), "set-charging-amps", json!({"amps": amps}), e);
    }
    for (d, e) in [(149, bad("driver_dc")), (150, ok()), (280, ok()), (281, bad("driver_dc"))] {
        a(&format!("climate-set-temp driver_dc {d}"), "climate-set-temp", json!({"driver_dc": d}), e);
    }
    a(
        "climate-set-temp passenger_dc 149",
        "climate-set-temp",
        json!({"driver_dc": 200, "passenger_dc": 149}),
        bad("passenger_dc"),
    );
    a(
        "climate-set-temp passenger_dc 281",
        "climate-set-temp",
        json!({"driver_dc": 200, "passenger_dc": 281}),
        bad("passenger_dc"),
    );
    a("climate-set-temp passenger_dc 280", "climate-set-temp", json!({"driver_dc": 200, "passenger_dc": 280}), ok());
    a("climate-set-temp passenger_dc null", "climate-set-temp", json!({"driver_dc": 200, "passenger_dc": null}), ok());
    a("defrost-max on 1 (not a bool)", "defrost-max", json!({"on": 1}), bad("on"));
    a("defrost-max on missing", "defrost-max", json!({}), bad("on"));
    a("seat-heater 3r level 3", "seat-heater", json!({"seat": "3r", "level": 3}), ok());
    a("seat-heater rc level 0", "seat-heater", json!({"seat": "rc", "level": 0}), ok());
    a("seat-heater level 4", "seat-heater", json!({"seat": "fl", "level": 4}), bad("level"));
    a("seat-heater seat xx", "seat-heater", json!({"seat": "xx", "level": 1}), bad("seat"));
    a("seat-heater seat FL (case)", "seat-heater", json!({"seat": "FL", "level": 1}), bad("seat"));
    a("seat-cooler rl", "seat-cooler", json!({"seat": "rl", "level": 1}), bad("seat"));
    a("cabin-overheat without fan_only", "cabin-overheat", json!({"on": true}), bad("fan_only"));
    a("cop-temp max", "cop-temp", json!({"level": "max"}), bad("level"));
    for (m, t) in [("off", 0), ("keep", 0), ("dog", 1), ("camp", 0)] {
        a(&format!("climate-keeper {m}"), "climate-keeper", json!({"mode": m}), okt(t, "comfort"));
    }
    a("climate-keeper dogs", "climate-keeper", json!({"mode": "dogs"}), bad("mode"));
    for (act, t) in [("open", 2), ("close", 1), ("stop", 0)] {
        a(&format!("tonneau {act}"), "tonneau", json!({"action": act}), okt(t, "access"));
    }
    a("tonneau vent", "tonneau", json!({"action": "vent"}), bad("action"));
    for (act, t, g) in [("vent", 2, "access"), ("open", 2, "access"), ("close", 0, "comfort")] {
        a(&format!("sunroof {act}"), "sunroof", json!({"action": act}), okt(t, g));
    }
    a("sunroof tilt", "sunroof", json!({"action": "tilt"}), bad("action"));
    a("door-open rc", "door-open", json!({"door": "rc"}), bad("door"));
    for d in ["driver_front", "passenger_front", "driver_rear", "passenger_rear"] {
        a(&format!("door-close {d}"), "door-close", json!({"door": d}), okt(1, "access"));
    }
    a("door-open fl (v1.1 name, refused)", "door-open", json!({"door": "fl"}), bad("door"));
    a("door-close rr (v1.1 name, refused)", "door-close", json!({"door": "rr"}), bad("door"));
    a("door-open DRIVER_FRONT (case)", "door-open", json!({"door": "DRIVER_FRONT"}), bad("door"));
    for (v, e) in [
        (json!({"abs_x10": 0}), ok()),
        (json!({"abs_x10": 110}), ok()),
        (json!({"abs_x10": 111}), bad("abs_x10")),
        (json!({"delta": -1}), ok()),
        (json!({"delta": 1}), ok()),
        (json!({"delta": 0}), bad("delta")),
        (json!({"delta": 2}), bad("delta")),
        (json!({"delta": -2}), bad("delta")),
        (json!({"abs_x10": 50, "delta": 1}), bad("")),
        (json!({}), bad("")),
        (json!({"abs_x10": null, "delta": -1}), ok()),
    ] {
        a(&format!("volume {v}"), "volume", v, e);
    }
    for (mph, e) in [(49, bad("mph")), (50, ok()), (120, ok()), (121, bad("mph"))] {
        a(&format!("speed-limit-set mph {mph}"), "speed-limit-set", json!({"mph": mph}), e);
    }
    for (pin, e) in [
        (json!("0000"), ok()),
        (json!("123"), bad("pin")),
        (json!("12345"), bad("pin")),
        (json!(1234), bad("pin")),
        (json!("12a4"), bad("pin")),
        (json!("１２３４"), bad("pin")),
    ] {
        a(&format!("speed-limit-activate pin {pin}"), "speed-limit-activate", json!({"pin": pin}), e);
    }
    a("valet-mode on without pin", "valet-mode", json!({"on": true}), bad("pin"));
    a("valet-mode off without pin", "valet-mode", json!({"on": false}), okt(2, "admin"));
    a("valet-mode off with pin", "valet-mode", json!({"on": false, "pin": "0420"}), ok());
    a("pin-to-drive off without pin", "pin-to-drive", json!({"on": false}), bad("pin"));
    for (s, e) in [(0, ok()), (86400, ok()), (86401, bad("offset_s"))] {
        a(&format!("sw-update-schedule offset_s {s}"), "sw-update-schedule", json!({"offset_s": s}), e);
    }
    for (name, n, e) in [
        ("20 characters", "A".repeat(20), ok()),
        ("21 characters", "A".repeat(21), bad("name")),
        ("empty", String::new(), bad("name")),
        ("all spaces", "   ".into(), bad("name")),
        ("a no-break space only", "\u{a0}".into(), bad("name")),
        ("a newline", "Blue\ncar".into(), bad("name")),
        ("a bidi override U+202E", "Blue\u{202e}rac".into(), bad("name")),
        ("a bidi isolate U+2066", "Blue\u{2066}car".into(), bad("name")),
        ("a zero-width space U+200B (Cf)", "Blue\u{200b}car".into(), bad("name")),
        ("a soft hyphen U+00AD (Cf)", "Blue\u{ad}car".into(), bad("name")),
        ("a line separator U+2028", "Blue\u{2028}car".into(), bad("name")),
        ("DEL (Cc)", "Blue\u{7f}car".into(), bad("name")),
        ("a C1 control U+0085", "Blue\u{85}car".into(), bad("name")),
        ("20 precomposed Å (20 scalar values)", "Å".repeat(20), ok()),
        ("21 precomposed Å (21 scalar values)", "Å".repeat(21), bad("name")),
        // B.1a counts scalar values as received (no NFC); SM sends NFC. This one is 20 as sent.
        ("10 decomposed Å (A + U+030A: 20 scalar values as sent)", "A\u{30a}".repeat(10), ok()),
        ("11 decomposed Å (22 scalar values as sent)", "A\u{30a}".repeat(11), bad("name")),
        ("an emoji (one scalar value)", "Car 🚗".into(), ok()),
        ("leading and trailing spaces", " Car ".into(), ok()),
    ] {
        a(&format!("set-vehicle-name {name}"), "set-vehicle-name", json!({"name": n}), e);
    }
    let (p256, p256c) = p256_pub(7);
    let mut off_curve = enc::b64url_decode(&p256).unwrap();
    off_curve[64] ^= 1;
    let ka = |role: &str, form: &str| json!({"pub": p256, "role": role, "form": form});
    for (name, args, e) in [
        ("role owner", ka("owner", "ios_device"), bad("role")),
        ("role fm", ka("fm", "ios_device"), bad("role")),
        ("role ROLE_OWNER", ka("ROLE_OWNER", "ios_device"), bad("role")),
        ("role charging_manager", ka("charging_manager", "ios_device"), ok()),
        ("role vehicle_monitor", ka("vehicle_monitor", "ios_device"), ok()),
        ("form android_device", ka("driver", "android_device"), ok()),
        ("form cloud_key", ka("driver", "cloud_key"), ok()),
        ("form nfc_card", ka("driver", "nfc_card"), bad("form")),
        ("form unknown", ka("driver", "unknown"), bad("form")),
        ("without form", json!({"pub": p256, "role": "driver"}), bad("form")),
        ("a compressed point", json!({"pub": p256c, "role": "driver", "form": "ios_device"}), bad("pub")),
        (
            "a point off the curve",
            json!({"pub": b64url(&off_curve), "role": "driver", "form": "ios_device"}),
            bad("pub"),
        ),
        ("padded base64url", json!({"pub": format!("{p256}="), "role": "driver", "form": "ios_device"}), bad("pub")),
        (
            "an Ed25519 key text",
            json!({"pub": keys::key_text(keys::Side::Sm, &pub_of("sm")), "role": "driver", "form": "ios_device"}),
            bad("pub"),
        ),
    ] {
        a(&format!("key-add {name}"), "key-add", args, e);
    }
    let kt = |s: i64, role: &str, form: &str| json!({"pub": p256, "seconds": s, "role": role, "form": form});
    for (s, e) in [(59, bad("seconds")), (60, ok()), (604800, ok()), (604801, bad("seconds"))] {
        a(&format!("key-temporary seconds {s}"), "key-temporary", kt(s, "driver", "ios_device"), e);
    }
    for (name, args, e) in [
        ("role charging_manager", kt(3600, "charging_manager", "cloud_key"), ok()),
        ("role vehicle_monitor", kt(3600, "vehicle_monitor", "ios_device"), ok()),
        ("role owner", kt(3600, "owner", "ios_device"), bad("role")),
        ("role fm", kt(3600, "fm", "ios_device"), bad("role")),
        ("form nfc_card", kt(3600, "driver", "nfc_card"), bad("form")),
        ("without role", json!({"pub": p256, "seconds": 3600, "form": "ios_device"}), bad("role")),
        ("without form", json!({"pub": p256, "seconds": 3600, "role": "driver"}), bad("form")),
    ] {
        a(&format!("key-temporary {name}"), "key-temporary", args, e);
    }
    // resend class (I.5): a send with no usable answer is sent again only for `safe` verbs
    let rs = |r: &str| json!({"result": "ok", "resend": r});
    a("resend: volume delta 1 is once", "volume", json!({"delta": 1}), rs("once"));
    a("resend: volume abs_x10 50 is safe", "volume", json!({"abs_x10": 50}), rs("safe"));
    a("resend: honk is once", "honk", json!({}), rs("once"));
    a("resend: lock is safe", "lock", json!({}), rs("safe"));
    a("resend: remote-start is once", "remote-start", json!({}), rs("once"));
    a("resend: unlock is safe", "unlock", json!({}), rs("safe"));
    a("resend: media-next is once", "media-next", json!({}), rs("once"));
    a("resend: set-charge-limit is safe", "set-charge-limit", json!({"pct": 80}), rs("safe"));
    a("resend: key-add is once", "key-add", base_args("key-add"), rs("once"));
    // powered motions are once (a resend after a lost answer could restart a motion a person or the pinch
    // protection stopped); latch releases and stops stay safe
    for (verb, args, r) in [
        ("trunk-open", json!({}), "once"),
        ("trunk-close", json!({}), "once"),
        ("trunk-stop", json!({}), "safe"),
        ("door-open", json!({"door": "driver_front"}), "once"),
        ("door-close", json!({"door": "passenger_rear"}), "once"),
        ("tonneau", json!({"action": "open"}), "once"),
        ("tonneau", json!({"action": "close"}), "once"),
        ("tonneau", json!({"action": "stop"}), "safe"),
        ("sunroof", json!({"action": "vent"}), "once"),
        ("sunroof", json!({"action": "close"}), "once"),
        ("windows-vent", json!({}), "once"),
        ("windows-close", json!({}), "once"),
        ("charge-port-close", json!({}), "once"),
        ("charge-port-open", json!({}), "safe"),
        ("charge-cable-unlatch", json!({}), "safe"),
        ("frunk-open", json!({}), "safe"),
    ] {
        let action = args.get("action").and_then(Value::as_str).map(|x| format!(" {x}")).unwrap_or_default();
        a(&format!("resend: {verb}{action} is {r}"), verb, args, rs(r));
    }
    // the cable check of the two verbs that send ChargePortDoorOpen (E.3): fail closed on an unknown state
    for (verb, state, want) in [
        ("charge-port-open", json!("Disconnected"), "ok"),
        ("charge-port-open", json!("Charging"), "precondition"),
        ("charge-port-open", json!("Complete"), "precondition"),
        ("charge-port-open", json!("NoPower"), "precondition"),
        ("charge-port-open", json!("Unknown"), "precondition"),
        ("charge-port-open", Value::Null, "precondition"),
        ("charge-cable-unlatch", json!("Charging"), "ok"),
        ("charge-cable-unlatch", json!("Stopped"), "ok"),
        ("charge-cable-unlatch", json!("Calibrating"), "ok"),
        ("charge-cable-unlatch", json!("Disconnected"), "precondition"),
        ("charge-cable-unlatch", json!("Unknown"), "precondition"),
        ("charge-cable-unlatch", Value::Null, "precondition"),
        ("charge-port-close", json!("Charging"), "ok"),
    ] {
        let st = state.as_str().unwrap_or("unreadable");
        f.case(
            &format!("cable_check: {verb}, {st}"),
            "cable_check",
            json!({"verb": verb, "charging_state": state}),
            res(want),
        );
    }
    let mut a = |name: &str, verb: &str, args: Value, e: Value| {
        f.case(name, "args", json!({"verb": verb, "args": args}), e);
    };
    // system verbs
    a("ping with an arg", "ping", json!({"x": 1}), bad("x"));
    let ulid = "01JF3Q8V7Y5K2M9N4P6R8T0W2X";
    let ids = |n: usize| json!(vec![ulid; n]);
    for (name, args, e) in [
        ("ids 1", json!({"ids": ids(1)}), ok()),
        ("ids 32", json!({"ids": ids(32)}), ok()),
        ("ids 33", json!({"ids": ids(33)}), bad("ids")),
        ("ids empty", json!({"ids": []}), bad("ids")),
        ("ids lower case", json!({"ids": ["01jf3q8v7y5k2m9n4p6r8t0w2x"]}), bad("ids")),
        ("all false", json!({"all": false}), bad("all")),
        ("ids and all", json!({"ids": ids(1), "all": true}), bad("")),
        ("neither", json!({}), bad("")),
    ] {
        a(&format!("cancel {name}"), "cancel", args, e);
    }
    for (n, e) in [(0, bad("from_n")), (1, ok()), (9007199254740991i64, ok())] {
        a(&format!("log-sync from_n {n}"), "log-sync", json!({"from_n": n}), e);
    }
    a("log-push-now with an arg", "log-push-now", json!({"from_n": 1}), bad("from_n"));
    a(
        "rotate-key with a kid that does not match",
        "rotate-key",
        json!({"new_pub": keys::key_text(keys::Side::Sm, &pub_of("sm2")), "new_kid": kid_of("sm")}),
        bad("new_kid"),
    );
    a(
        "rotate-key with a Pi key text",
        "rotate-key",
        json!({"new_pub": keys::key_text(keys::Side::Pi, &pub_of("sm2")), "new_kid": kid_of("sm2")}),
        bad("new_pub"),
    );
    a(
        "rotate-key with a weak key",
        "rotate-key",
        json!({"new_pub": format!("smk1:{}", b64url(&[0u8; 32])), "new_kid": "0000000000000000"}),
        bad("new_pub"),
    );
    a(
        "rotate-key with an upper-case kid",
        "rotate-key",
        json!({"new_pub": keys::key_text(keys::Side::Sm, &pub_of("sm2")), "new_kid": kid_of("sm2").to_uppercase()}),
        bad("new_kid"),
    );
    // S verbs (S.3)
    let add = base_args("sched-add");
    let heat = json!({"base_version": 412, "type": "battery_heat", "days": 127, "start": 1380, "one_time": false, "enabled": true});
    let bad_why = |field: &str, why: &str| json!({"result": "bad_args", "field": field, "why": why});
    let pre = json!({"base_version": 412, "type": "precond", "days": 62, "precondition_time": 450, "one_time": false, "enabled": true, "lat": 1, "lon": -1});
    let wu = base_args("warmup-set");
    for (name, args, e) in [
        (
            "charge",
            add.clone(),
            json!({"result": "ok", "tier": 0, "wake": "if_asleep", "pi_only": false, "park_exempt": false}),
        ),
        ("charge with only start", with(&add, "end", Value::Null), ok()),
        ("charge with only end", with(&add, "start", Value::Null), ok()),
        ("charge with neither start nor end", with(&with(&add, "start", Value::Null), "end", Value::Null), bad("")),
        ("charge start == end", with(&add, "end", json!(120)), bad("end")),
        ("charge days 0", with(&add, "days", json!(0)), bad_why("days", "zero_needs_one_time")),
        ("charge days 0 one_time", with(&with(&add, "days", json!(0)), "one_time", json!(true)), ok()),
        ("charge days -1", with(&add, "days", json!(-1)), bad_why("days", "out_of_range")),
        ("charge days 1", with(&add, "days", json!(1)), ok()),
        ("charge days 127", with(&add, "days", json!(127)), ok()),
        ("charge days 128", with(&add, "days", json!(128)), bad("days")),
        ("charge minutes 1439", with(&add, "end", json!(1439)), ok()),
        ("charge minutes 1440", with(&add, "end", json!(1440)), bad("end")),
        ("charge name 40", with(&add, "name", json!("N".repeat(40))), ok()),
        ("charge name 41", with(&add, "name", json!("N".repeat(41))), bad("name")),
        ("charge name empty", with(&add, "name", json!("")), bad("name")),
        ("charge without name", with(&add, "name", Value::Null), ok()),
        ("charge lat 90000000", with(&add, "lat", json!(90000000)), ok()),
        ("charge lat 90000001", with(&add, "lat", json!(90000001)), bad("lat")),
        ("charge lat -90000001", with(&add, "lat", json!(-90000001)), bad("lat")),
        ("charge lon -180000000", with(&add, "lon", json!(-180000000)), ok()),
        ("charge lon 180000001", with(&add, "lon", json!(180000001)), bad("lon")),
        ("charge with an unknown field", with(&add, "color", json!("red")), bad("color")),
        ("charge with a field of another type (how)", with(&add, "how", json!("manual")), bad("how")),
        ("charge with item", with(&add, "item", json!("ch-1")), bad("item")),
        ("type legacy_charge", with(&add, "type", json!("legacy_charge")), bad("type")),
        ("type warmup", with(&add, "type", json!("warmup")), bad("type")),
        ("base_version -1", with(&add, "base_version", json!(-1)), bad("base_version")),
        ("base_version 0", with(&add, "base_version", json!(0)), ok()),
        ("base_version 2^53-1", with(&add, "base_version", json!(9007199254740991i64)), ok()),
        ("base_version missing", with(&add, "base_version", Value::Null), bad("base_version")),
        ("precond", pre.clone(), ok()),
        ("precond without precondition_time", with(&pre, "precondition_time", Value::Null), bad("precondition_time")),
        ("precond days 0", with(&pre, "days", json!(0)), bad_why("days", "zero_needs_one_time")),
        ("precond days 0 one_time", with(&with(&pre, "days", json!(0)), "one_time", json!(true)), ok()),
        ("precond name 40", with(&pre, "name", json!("N".repeat(40))), ok()),
        ("precond with start", with(&pre, "start", json!(60)), bad_why("start", "unknown_field")),
        (
            "battery_heat (Pi-only)",
            heat.clone(),
            json!({"result": "ok", "tier": 0, "wake": "none", "pi_only": true, "park_exempt": true}),
        ),
        ("battery_heat with end (v1.2: no end)", with(&heat, "end", json!(60)), bad_why("end", "unknown_field")),
        ("battery_heat with how (v1.2: no how)", with(&heat, "how", json!("manual")), bad_why("how", "unknown_field")),
        ("battery_heat without start", with(&heat, "start", Value::Null), bad_why("start", "missing")),
        ("battery_heat without one_time", with(&heat, "one_time", Value::Null), bad_why("one_time", "missing")),
        ("battery_heat one_time true", with(&heat, "one_time", json!(true)), ok()),
        ("battery_heat with lat", with(&heat, "lat", json!(1)), bad("lat")),
        ("battery_heat max_minutes 5", with(&heat, "max_minutes", json!(5)), ok()),
        ("battery_heat max_minutes 120", with(&heat, "max_minutes", json!(120)), ok()),
        ("battery_heat max_minutes null (absent)", with(&heat, "max_minutes", json!(null)), ok()),
        ("battery_heat max_minutes 4", with(&heat, "max_minutes", json!(4)), bad_why("max_minutes", "out_of_range")),
        (
            "battery_heat max_minutes 121",
            with(&heat, "max_minutes", json!(121)),
            bad_why("max_minutes", "out_of_range"),
        ),
        (
            "battery_heat times for all 7 days",
            with(&heat, "times", json!({"sun": 1, "mon": 2, "tue": 3, "wed": 4, "thu": 5, "fri": 6, "sat": 7})),
            ok(),
        ),
        ("battery_heat times mon 1440", with(&heat, "times", json!({"mon": 1440})), bad_why("times", "out_of_range")),
        ("battery_heat times monday", with(&heat, "times", json!({"monday": 300})), bad_why("times", "unknown_day")),
        (
            "battery_heat times for a day not in days",
            with(&with(&heat, "days", json!(2)), "times", json!({"tue": 300})),
            bad_why("times", "not_normalized"),
        ),
        (
            "battery_heat times value equal to start",
            with(&heat, "times", json!({"mon": 1380})),
            bad_why("times", "not_normalized"),
        ),
        ("battery_heat times {}", with(&heat, "times", json!({})), bad_why("times", "not_normalized")),
        ("battery_heat times not an object", with(&heat, "times", json!([300])), bad_why("times", "not_an_object")),
        ("battery_heat target_dc 0", with(&heat, "target_dc", json!(0)), ok()),
        ("battery_heat target_dc 378", with(&heat, "target_dc", json!(378)), ok()),
        ("battery_heat target_dc -1", with(&heat, "target_dc", json!(-1)), bad_why("target_dc", "out_of_range")),
        ("battery_heat target_dc 379", with(&heat, "target_dc", json!(379)), bad_why("target_dc", "out_of_range")),
        ("battery_heat start_below_dc 0", with(&heat, "start_below_dc", json!(0)), ok()),
        ("battery_heat start_below_dc 378", with(&heat, "start_below_dc", json!(378)), ok()),
        (
            "battery_heat start_below_dc -1",
            with(&heat, "start_below_dc", json!(-1)),
            bad_why("start_below_dc", "out_of_range"),
        ),
        (
            "battery_heat start_below_dc 379",
            with(&heat, "start_below_dc", json!(379)),
            bad_why("start_below_dc", "out_of_range"),
        ),
        (
            "battery_heat target_dc = start_below_dc",
            with(&with(&heat, "target_dc", json!(100)), "start_below_dc", json!(100)),
            ok(),
        ),
        (
            "battery_heat target_dc < start_below_dc",
            with(&with(&heat, "target_dc", json!(99)), "start_below_dc", json!(100)),
            bad_why("target_dc", "below_start_below"),
        ),
        ("battery_heat name 40", with(&heat, "name", json!("N".repeat(40))), ok()),
        ("battery_heat name 41", with(&heat, "name", json!("N".repeat(41))), bad("name")),
        ("battery_heat name 40 emoji", with(&heat, "name", json!("\u{1F600}".repeat(40))), ok()),
        ("battery_heat name 41 emoji", with(&heat, "name", json!("\u{1F600}".repeat(41))), bad("name")),
        ("battery_heat name empty", with(&heat, "name", json!("")), bad("name")),
    ] {
        a(&format!("sched-add {name}"), "sched-add", args, e);
    }
    let edit = base_args("sched-edit");
    for (name, args, e) in [
        ("charge enabled", edit.clone(), json!({"result": "ok", "tier": 0, "wake": "if_asleep"})),
        ("charge disabled (T1)", with(&edit, "enabled", json!(false)), json!({"result": "ok", "tier": 1})),
        ("item wu", with(&edit, "item", json!("wu")), bad("item")),
        ("item ch-0", with(&edit, "item", json!("ch-0")), bad("item")),
        ("item ch-01", with(&edit, "item", json!("ch-01")), bad("item")),
        ("item bh-1A2B3C4D", with(&edit, "item", json!("bh-1A2B3C4D")), bad("item")),
        ("item missing", with(&edit, "item", Value::Null), bad("item")),
        ("type precond for a ch- item", with(&edit, "type", json!("precond")), bad("type")),
        ("type missing", with(&edit, "type", Value::Null), bad("type")),
        ("a partial edit (no days)", with(&edit, "days", Value::Null), bad("days")),
        (
            "battery_heat item",
            json!({"base_version": 412, "item": "bh-1765380000", "type": "battery_heat", "days": 127, "start": 1380, "one_time": false, "enabled": true}),
            json!({"result": "ok", "tier": 0, "wake": "none", "pi_only": true}),
        ),
        (
            "battery_heat item disabled (T1)",
            json!({"base_version": 412, "item": "bh-1765380000", "type": "battery_heat", "days": 127, "start": 1380, "one_time": false, "enabled": false}),
            json!({"result": "ok", "tier": 1, "pi_only": true}),
        ),
        (
            "lc",
            json!({"base_version": 412, "item": "lc", "type": "legacy_charge", "enabled": true, "minutes": 1439}),
            json!({"result": "ok", "tier": 0}),
        ),
        (
            "lc minutes 1440",
            json!({"base_version": 412, "item": "lc", "type": "legacy_charge", "enabled": true, "minutes": 1440}),
            bad("minutes"),
        ),
        (
            "ld",
            json!({"base_version": 412, "item": "ld", "type": "legacy_departure", "enabled": false, "minutes": 420, "precond": "all", "off_peak": "weekdays", "off_peak_end": 360}),
            json!({"result": "ok", "tier": 1}),
        ),
        (
            "ld precond sometimes",
            json!({"base_version": 412, "item": "ld", "type": "legacy_departure", "enabled": true, "minutes": 420, "precond": "sometimes", "off_peak": "off", "off_peak_end": 360}),
            bad("precond"),
        ),
        (
            "pc item",
            json!({"base_version": 412, "item": "pc-1765300500", "type": "precond", "days": 62, "precondition_time": 450, "one_time": false, "enabled": true, "lat": 1, "lon": 1}),
            ok(),
        ),
    ] {
        a(&format!("sched-edit {name}"), "sched-edit", args, e);
    }
    for (name, item, e) in [
        ("ch-", "ch-1765300000", json!({"result": "ok", "tier": 1, "wake": "if_asleep", "pi_only": false})),
        ("pc-", "pc-1765300500", json!({"result": "ok", "tier": 1, "wake": "if_asleep"})),
        (
            "bh-",
            "bh-1765380000",
            json!({"result": "ok", "tier": 1, "wake": "none", "pi_only": true, "park_exempt": true}),
        ),
        ("lc", "lc", bad("item")),
        ("ld", "ld", bad("item")),
        ("wu", "wu", bad("item")),
        ("ch-0", "ch-0", bad("item")),
    ] {
        a(&format!("sched-delete {name}"), "sched-delete", json!({"base_version": 412, "item": item}), e);
    }
    a(
        "sched-delete with type",
        "sched-delete",
        json!({"base_version": 412, "item": "ch-1", "type": "charge"}),
        bad("type"),
    );
    for (name, args, e) in [
        (
            "on (T0, Pi-only)",
            wu.clone(),
            json!({"result": "ok", "tier": 0, "group": "schedules", "wake": "none", "pi_only": true, "park_exempt": true}),
        ),
        ("off (T1)", with(&wu, "on", json!(false)), json!({"result": "ok", "tier": 1})),
        ("mode once", with(&wu, "mode", json!("once")), ok()),
        ("mode missing", with(&wu, "mode", Value::Null), bad_why("mode", "missing")),
        ("mode twice", with(&wu, "mode", json!("twice")), bad_why("mode", "not_in_list")),
        ("low_dc -290", with(&wu, "low_dc", json!(-290)), bad_why("low_dc", "out_of_range")),
        ("low_dc -289", with(&wu, "low_dc", json!(-289)), ok()),
        ("low_dc 267 (high 378)", with(&with(&wu, "low_dc", json!(267)), "high_dc", json!(378)), ok()),
        (
            "low_dc 268",
            with(&with(&wu, "low_dc", json!(268)), "high_dc", json!(378)),
            bad_why("low_dc", "out_of_range"),
        ),
        ("high_dc 378", with(&wu, "high_dc", json!(378)), ok()),
        ("high_dc 379", with(&wu, "high_dc", json!(379)), bad_why("high_dc", "out_of_range")),
        (
            "high_dc = low_dc + 26",
            with(&with(&wu, "low_dc", json!(-50)), "high_dc", json!(-24)),
            bad_why("high_dc", "below_plus_27"),
        ),
        ("high_dc = low_dc + 27", with(&with(&wu, "low_dc", json!(-50)), "high_dc", json!(-23)), ok()),
        ("33 F to 38 F (6 to 33 dc, a gap of 27)", with(&with(&wu, "low_dc", json!(6)), "high_dc", json!(33)), ok()),
        ("target_dc -1", with(&wu, "target_dc", json!(-1)), bad_why("target_dc", "out_of_range")),
        ("target_dc 0", with(&wu, "target_dc", json!(0)), ok()),
        ("target_dc 378", with(&wu, "target_dc", json!(378)), ok()),
        ("target_dc 379", with(&wu, "target_dc", json!(379)), bad_why("target_dc", "out_of_range")),
        ("target_dc missing", with(&wu, "target_dc", Value::Null), bad_why("target_dc", "missing")),
        ("with below_dc (v1.1 name)", with(&wu, "below_dc", json!(-50)), bad_why("below_dc", "unknown_field")),
        ("start == end", with(&wu, "end", json!(240)), bad("end")),
        ("crossing midnight", with(&with(&wu, "start", json!(1380)), "end", json!(60)), ok()),
        ("how climate", with(&wu, "how", json!("climate")), ok()),
        ("how max", with(&wu, "how", json!("max")), ok()),
        ("how battery (v1.1 name)", with(&wu, "how", json!("battery")), bad_why("how", "not_in_list")),
        ("how defrost (v1.1 name)", with(&wu, "how", json!("defrost")), bad_why("how", "not_in_list")),
        ("days 0", with(&wu, "days", json!(0)), bad("days")),
        ("without base_version", with(&wu, "base_version", Value::Null), bad("base_version")),
        ("with item", with(&wu, "item", json!("wu")), bad("item")),
    ] {
        a(&format!("warmup-set {name}"), "warmup-set", args, e);
    }
    a("warmup-test-start with how", "warmup-test-start", json!({"how": "manual"}), bad("how"));
    a(
        "warmup-test-start",
        "warmup-test-start",
        json!({}),
        json!({"result": "ok", "tier": 0, "group": "comfort", "wake": "if_asleep", "park_exempt": false}),
    );
    // internal rows: the S.3 field set of their type plus sched_id (E.3); the Pi always chooses the id first
    let csa = base_args("charge-schedule-add");
    let psa = base_args("precondition-schedule-add");
    for (name, verb, args, e) in [
        ("charge-schedule-add with name", "charge-schedule-add", csa.clone(), ok()),
        ("charge-schedule-add without name", "charge-schedule-add", with(&csa, "name", Value::Null), ok()),
        (
            "charge-schedule-add name 41",
            "charge-schedule-add",
            with(&csa, "name", json!("N".repeat(41))),
            bad_why("name", "bad_name"),
        ),
        (
            "charge-schedule-add sched_id 0",
            "charge-schedule-add",
            with(&csa, "sched_id", json!("0")),
            bad_why("sched_id", "bad_sched_id"),
        ),
        (
            "charge-schedule-add start == end",
            "charge-schedule-add",
            with(&csa, "end", json!(120)),
            bad_why("end", "equals_start"),
        ),
        (
            "charge-schedule-add days 0 one_time",
            "charge-schedule-add",
            with(&with(&csa, "days", json!(0)), "one_time", json!(true)),
            ok(),
        ),
        (
            "charge-schedule-add days 0 not one_time",
            "charge-schedule-add",
            with(&csa, "days", json!(0)),
            bad_why("days", "zero_needs_one_time"),
        ),
        (
            "precondition-schedule-add with start",
            "precondition-schedule-add",
            with(&psa, "start", json!(60)),
            bad_why("start", "unknown_field"),
        ),
        ("precondition-schedule-add with name", "precondition-schedule-add", with(&psa, "name", json!("Work")), ok()),
        (
            "precondition-schedule-add days 0 one_time",
            "precondition-schedule-add",
            with(&with(&psa, "days", json!(0)), "one_time", json!(true)),
            ok(),
        ),
        (
            "precondition-schedule-add days 0 not one_time",
            "precondition-schedule-add",
            with(&psa, "days", json!(0)),
            bad_why("days", "zero_needs_one_time"),
        ),
    ] {
        a(name, verb, args, e);
    }
    // internal rows keep their arg rules (S.3 reuses them)
    a("charge-schedule-remove sched_id 0", "charge-schedule-remove", json!({"sched_id": "0"}), bad("sched_id"));
    a(
        "charge-schedule-remove sched_id above 2^53",
        "charge-schedule-remove",
        json!({"sched_id": "9007199254740993"}),
        ok(),
    );
    a(
        "charge-schedule-remove sched_id as a number",
        "charge-schedule-remove",
        json!({"sched_id": 1765300000}),
        bad("sched_id"),
    );
    a(
        "charge-schedule-remove-batch all false",
        "charge-schedule-remove-batch",
        json!({"home": false, "work": false, "other": false}),
        bad(""),
    );
    a(
        "scheduled-departure off_peak sometimes",
        "scheduled-departure",
        json!({"enabled": true, "minutes": 1, "precond": "off", "off_peak": "sometimes", "off_peak_end": 1}),
        bad("off_peak"),
    );
    // opening verbs (I.4)
    a(
        "unlock is an opening verb",
        "unlock",
        json!({}),
        json!({"result": "ok", "tier": 2, "opening": true, "wake": "none"}),
    );
    a("lock is not", "lock", json!({}), json!({"result": "ok", "tier": 0, "opening": false}));
    a(
        "sentry-off never wakes (none_already_if_asleep)",
        "sentry-off",
        json!({}),
        json!({"result": "ok", "tier": 2, "wake": "none_already_if_asleep", "est_ms": 5000, "park_exempt": false}),
    );
    a(
        "wake is Park-exempt",
        "wake",
        json!({}),
        json!({"result": "ok", "park_exempt": true, "wake": "is_wake", "group": "basic"}),
    );
    a("media-next never wakes", "media-next", json!({}), json!({"result": "ok", "wake": "none_refused_if_asleep"}));
    f
}

fn park_file() -> File {
    let mut f = File::new(
        "park.json",
        "E.2, S.7",
        "The Park gate on the reads the caller took (after any wake). bcs/drive: {read: ok, value} | {read: \
         failed} | {read: not_taken}. gate: exempt (no read needed), pass_asleep (step 1), pass (step 2), or the \
         refusal code. Remote start also needs BCS locked and nobody in the car (precondition). Media verbs never \
         wake and are refused precondition while the car sleeps. sentry-off and warmup-test-stop never wake; asleep they \
         pass step 1 (the Pi answers done/already with nothing sent). speed is max(|speed|, |speed_float|); only exactly 0 is still. \
         fresh: E.2's freshness rule at a send (Pi monotonic ms): ok, need_bcs or need_drive (take that read again). \
         heat_stop: E.2's stop rule for heating the Pi started: send, release (nothing sent, no longer the \
         Pi's; climate/max on a good drive read that is not P), retry (climate/max without a good drive read: nothing \
         sent, still on record, tried again in 60 s), give_up (the same with past_cap, the 2-hour cap from the real \
         start being over: nothing sent, ended as an error), or nothing (BCS asleep: nothing sent, recorded as ended). \
         past_cap absent means false.",
    );
    let bcs = |asleep: bool, up: Value, locked: Value| json!({"read": "ok", "value": {"asleep": asleep, "user_present": up, "locked": locked}});
    let awake = bcs(false, json!(false), json!(true));
    let asleep = bcs(true, json!(false), json!(true));
    let drv = |shift: Value, speed: Value| json!({"read": "ok", "value": {"shift_state": shift, "speed": speed}});
    let failed = json!({"read": "failed"});
    let none = json!({"read": "not_taken"});
    let mut p = |name: &str, verb: &str, args: Value, b: Value, d: Value, gate: &str| {
        f.case(name, "park", json!({"verb": verb, "args": args, "bcs": b, "drive": d}), json!({"gate": gate}));
    };
    p("lock, car asleep", "lock", json!({}), asleep.clone(), none.clone(), "pass_asleep");
    p("lock, awake, P", "lock", json!({}), awake.clone(), drv(json!("P"), json!(0)), "pass");
    p("lock, awake, D", "lock", json!({}), awake.clone(), drv(json!("D"), json!(0)), "not_in_park");
    p("lock, awake, R", "lock", json!({}), awake.clone(), drv(json!("R"), json!(3)), "not_in_park");
    p("lock, awake, N", "lock", json!({}), awake.clone(), drv(json!("N"), json!(0)), "not_in_park");
    p(
        "lock, awake, SNA, speed 0, nobody in the car",
        "lock",
        json!({}),
        awake.clone(),
        drv(json!("SNA"), json!(0)),
        "pass",
    );
    p(
        "lock, awake, SNA, speed absent, nobody in the car",
        "lock",
        json!({}),
        awake.clone(),
        drv(json!("SNA"), Value::Null),
        "pass",
    );
    p(
        "lock, awake, SNA, speed 0, someone in the car",
        "lock",
        json!({}),
        bcs(false, json!(true), json!(true)),
        drv(json!("SNA"), json!(0)),
        "gear_unknown",
    );
    p(
        "lock, awake, SNA, speed 0, user_present unknown",
        "lock",
        json!({}),
        bcs(false, Value::Null, json!(true)),
        drv(json!("SNA"), json!(0)),
        "gear_unknown",
    );
    p("lock, awake, SNA, speed 5", "lock", json!({}), awake.clone(), drv(json!("SNA"), json!(5)), "gear_unknown");
    p("lock, awake, SNA, speed 0.4", "lock", json!({}), awake.clone(), drv(json!("SNA"), json!(0.4)), "gear_unknown");
    p("lock, awake, SNA, speed -0.4", "lock", json!({}), awake.clone(), drv(json!("SNA"), json!(-0.4)), "gear_unknown");
    p("lock, awake, Invalid, speed 0", "lock", json!({}), awake.clone(), drv(json!("Invalid"), json!(0)), "pass");
    p(
        "lock, awake, shift_state absent, speed absent",
        "lock",
        json!({}),
        awake.clone(),
        drv(Value::Null, Value::Null),
        "pass",
    );
    p("lock, awake, P, speed 12 (P wins)", "lock", json!({}), awake.clone(), drv(json!("P"), json!(12)), "pass");
    p("lock, awake, GVD read failed", "lock", json!({}), awake.clone(), failed.clone(), "gear_unknown");
    p("lock, awake, GVD not read", "lock", json!({}), awake.clone(), none.clone(), "gear_unknown");
    p("lock, BCS read failed", "lock", json!({}), failed.clone(), drv(json!("P"), json!(0)), "gear_unknown");
    p("lock, BCS not read", "lock", json!({}), none.clone(), drv(json!("P"), json!(0)), "gear_unknown");
    p("climate-on (wakes), awake, P", "climate-on", json!({}), awake.clone(), drv(json!("P"), json!(0)), "pass");
    p(
        "climate-on (wakes), still asleep after the wake, GVD failed",
        "climate-on",
        json!({}),
        asleep.clone(),
        failed.clone(),
        "gear_unknown",
    );
    p(
        "climate-on (wakes), BCS says asleep but GVD reads P",
        "climate-on",
        json!({}),
        asleep.clone(),
        drv(json!("P"), json!(0)),
        "pass",
    );
    p(
        "charge-port-open, awake, D",
        "charge-port-open",
        json!({}),
        awake.clone(),
        drv(json!("D"), json!(30)),
        "not_in_park",
    );
    p("unlock, asleep", "unlock", json!({}), asleep.clone(), none.clone(), "pass_asleep");
    p("wake: exempt, in D", "wake", json!({}), awake.clone(), drv(json!("D"), json!(50)), "exempt");
    p("ping: exempt", "ping", json!({}), failed.clone(), failed.clone(), "exempt");
    p("cancel: exempt", "cancel", json!({"all": true}), none.clone(), none.clone(), "exempt");
    p("log-sync: exempt", "log-sync", json!({"from_n": 1}), none.clone(), none.clone(), "exempt");
    p("log-push-now: exempt", "log-push-now", json!({}), none.clone(), none.clone(), "exempt");
    p("rotate-key: exempt", "rotate-key", base_args("rotate-key"), none.clone(), none.clone(), "exempt");
    p(
        "warmup-set while driving: exempt (Pi-only)",
        "warmup-set",
        base_args("warmup-set"),
        awake.clone(),
        drv(json!("D"), json!(80)),
        "exempt",
    );
    let heat = json!({"base_version": 412, "type": "battery_heat", "days": 127, "start": 1380, "one_time": false, "enabled": true});
    p(
        "sched-add battery_heat while driving: exempt",
        "sched-add",
        heat,
        awake.clone(),
        drv(json!("D"), json!(80)),
        "exempt",
    );
    p(
        "sched-edit bh- while driving: exempt",
        "sched-edit",
        json!({"base_version": 412, "item": "bh-1765380000", "type": "battery_heat", "days": 127, "start": 1380, "one_time": false, "enabled": true}),
        awake.clone(),
        drv(json!("D"), json!(80)),
        "exempt",
    );
    p(
        "sched-delete bh- while driving: exempt",
        "sched-delete",
        json!({"base_version": 412, "item": "bh-1765380000"}),
        awake.clone(),
        drv(json!("D"), json!(80)),
        "exempt",
    );
    p(
        "sched-add charge while driving: not_in_park",
        "sched-add",
        base_args("sched-add"),
        awake.clone(),
        drv(json!("D"), json!(80)),
        "not_in_park",
    );
    p(
        "sched-delete ch- in P",
        "sched-delete",
        base_args("sched-delete"),
        awake.clone(),
        drv(json!("P"), json!(0)),
        "pass",
    );
    p(
        "warmup-test-start while driving: not_in_park",
        "warmup-test-start",
        json!({}),
        awake.clone(),
        drv(json!("D"), json!(80)),
        "not_in_park",
    );
    p("warmup-test-stop in P", "warmup-test-stop", json!({}), awake.clone(), drv(json!("P"), json!(0)), "pass");
    // (never wakes: asleep, the Pi answers done/already with nothing sent)
    p("warmup-test-stop, asleep", "warmup-test-stop", json!({}), asleep.clone(), none.clone(), "pass_asleep");
    p("warmup-test-stop, D", "warmup-test-stop", json!({}), awake.clone(), drv(json!("D"), json!(30)), "not_in_park");
    p(
        "remote-start, P, locked, nobody in the car",
        "remote-start",
        json!({}),
        awake.clone(),
        drv(json!("P"), json!(0)),
        "pass",
    );
    p("remote-start, asleep, locked", "remote-start", json!({}), asleep.clone(), none.clone(), "pass_asleep");
    p(
        "remote-start, P, unlocked",
        "remote-start",
        json!({}),
        bcs(false, json!(false), json!(false)),
        drv(json!("P"), json!(0)),
        "precondition",
    );
    p(
        "remote-start, P, someone in the car",
        "remote-start",
        json!({}),
        bcs(false, json!(true), json!(true)),
        drv(json!("P"), json!(0)),
        "precondition",
    );
    p(
        "remote-start, P, lock state unknown",
        "remote-start",
        json!({}),
        bcs(false, json!(false), Value::Null),
        drv(json!("P"), json!(0)),
        "precondition",
    );
    p(
        "remote-start, D (gate first)",
        "remote-start",
        json!({}),
        bcs(false, json!(false), json!(false)),
        drv(json!("D"), json!(0)),
        "not_in_park",
    );
    p("media-next, asleep", "media-next", json!({}), asleep.clone(), none.clone(), "precondition");
    p("media-next, awake, P", "media-next", json!({}), awake.clone(), drv(json!("P"), json!(0)), "pass");
    p("volume, awake, D", "volume", json!({"delta": 1}), awake.clone(), drv(json!("D"), json!(40)), "not_in_park");
    p("key-add (VCSEC), asleep", "key-add", base_args("key-add"), asleep.clone(), none.clone(), "pass_asleep");
    p(
        "sentry-off, asleep (answered already, nothing sent)",
        "sentry-off",
        json!({}),
        asleep.clone(),
        none.clone(),
        "pass_asleep",
    );
    p("sentry-off, awake, D", "sentry-off", json!({}), awake.clone(), drv(json!("D"), json!(0)), "not_in_park");
    p("sentry-off, awake, P", "sentry-off", json!({}), awake.clone(), drv(json!("P"), json!(0)), "pass");
    // E.2 "Freshness at send" (Pi ms): every read used finished at most 2000 ms before the send; GVD.Drive
    // started strictly after `accepted` was published
    let mut fr = |name: &str, bcs_fin: u64, drive: Option<(u64, u64)>, want: &str| {
        let (ds, df) = drive.map_or((Value::Null, Value::Null), |(s, e)| (json!(s), json!(e)));
        f.case(
            &format!("fresh: {name}"),
            "fresh",
            json!({"accepted_ms": 100_000, "send_ms": 110_000, "bcs_finished_ms": bcs_fin, "drive_started_ms": ds,
                   "drive_finished_ms": df}),
            json!({"result": want}),
        );
    };
    fr("BCS 2000 ms old", 108_000, Some((105_000, 109_000)), "ok");
    fr("BCS 2001 ms old", 107_999, Some((105_000, 109_000)), "need_bcs");
    fr("drive started at accepted", 109_000, Some((100_000, 109_000)), "need_drive");
    fr("drive started 1 ms after accepted", 109_000, Some((100_001, 109_000)), "ok");
    fr("drive 2001 ms old", 109_000, Some((105_000, 107_999)), "need_drive");
    fr("drive 2000 ms old", 109_000, Some((105_000, 108_000)), "ok");
    fr("asleep, no drive read (step 1)", 109_500, None, "ok");
    fr("stale BCS and stale drive (BCS first)", 100_000, Some((99_000, 100_000)), "need_bcs");
    // E.2 stop rule for heating the Pi started: asleep, nothing to stop; else manual always stopped, climate/max only
    // on a positive P, released on another good read, and tried again (until the cap) when nothing could be read
    let mut heat = |name: &str, how: &str, b: Value, d: Value, past_cap: bool, want: &str| {
        let mut input = json!({"how": how, "bcs": b, "drive": d});
        if past_cap {
            input["past_cap"] = json!(true);
        }
        f.case(&format!("heat_stop: {how}, {name}"), "heat_stop", input, json!({"stop": want}));
    };
    let mut hs = |name: &str, how: &str, b: Value, d: Value, want: &str| heat(name, how, b, d, false, want);
    for how in ["manual", "climate", "max"] {
        let parked = if how == "manual" { "send" } else { "release" };
        hs("P", how, awake.clone(), drv(json!("P"), json!(0)), "send");
        hs("asleep", how, asleep.clone(), none.clone(), "nothing");
        hs("asleep, an older P read", how, asleep.clone(), drv(json!("P"), json!(0)), "nothing");
        hs("D", how, awake.clone(), drv(json!("D"), json!(30)), parked);
        hs("SNA at standstill", how, awake.clone(), drv(json!("SNA"), json!(0)), parked);
        hs("gear absent", how, awake.clone(), drv(Value::Null, Value::Null), parked);
        let unread = if how == "manual" { "send" } else { "retry" };
        hs("drive read failed", how, awake.clone(), failed.clone(), unread);
        hs("BCS failed, P", how, failed.clone(), drv(json!("P"), json!(0)), "send");
        hs("no reads", how, failed.clone(), none.clone(), unread);
    }
    for how in ["manual", "climate", "max"] {
        let (parked, unread) = if how == "manual" { ("send", "send") } else { ("release", "give_up") };
        heat("past the cap, P", how, awake.clone(), drv(json!("P"), json!(0)), true, "send");
        heat("past the cap, asleep", how, asleep.clone(), none.clone(), true, "nothing");
        heat("past the cap, D", how, awake.clone(), drv(json!("D"), json!(30)), true, parked);
        heat("past the cap, BCS failed, D", how, failed.clone(), drv(json!("D"), json!(30)), true, parked);
        heat("past the cap, drive read failed", how, awake.clone(), failed.clone(), true, unread);
        heat("past the cap, no reads", how, failed.clone(), none.clone(), true, unread);
    }
    f
}

fn cc_file() -> File {
    let mut f = File::new(
        "cc.json",
        "B.5, D.2, I.3",
        "totp: RFC 6238 (HMAC-SHA-1, 6 digits, 30 s) codes for the RFC's own SHA-1 secret, cut to 6 digits. \
         car_code: one check of a slot at Pi time now_ms (slot null: an unknown slot) and the slot after it: \
         locked first; else the greatest of the steps now+1, now, now-1 above last_step whose code matches is \
         accepted; else a failure, kept with the failures of the last 15 min (a failure at t counts while t + \
         900000 > now), and the fifth locks the slot until now + 900000 (that answer is still car_code_wrong; the \
         failures are cleared). A slot is locked while now < locked_until_ms. Before all that, the clock-step clamp \
         (B.5 rule 4): a failure stamped more than 900000 ms after now is re-stamped to now, and locked_until_ms is \
         cut to at most now + 900000; last_step is never moved back. A verified step is used up at once (it stays \
         in last_step even when a later I.3 step refuses the envelope). cc_rule: the D.2 presence rule.",
    );
    f.fixtures = json!({"secret": CC_SECRET});
    for (t, code) in [
        (59u64, "287082"),
        (1111111109, "081804"),
        (1111111111, "050471"),
        (1234567890, "005924"),
        (2000000000, "279037"),
        (20000000000, "353130"),
    ] {
        f.case(&format!("totp at {t} s"), "totp", json!({"secret": CC_SECRET, "unix_s": t}), json!({"code": code}));
    }
    let now: u64 = 1_765_390_000_000; // step 58846333
    let step = now / 1000 / 30;
    let sec = enc::hex_decode(CC_SECRET).unwrap();
    let code = |st: u64| carlink::carcode::code_for_step(&sec, st);
    let slot = |last: Value, failures: Value, locked: Value| json!({"secret": CC_SECRET, "last_step": last, "failures": failures, "locked_until_ms": locked});
    let fresh = slot(Value::Null, json!([]), Value::Null);
    let mut c = |name: &str, slot: Value, code: String, now: u64, e: &str| {
        f.case(name, "car_code", json!({"slot": slot, "code": code, "now_ms": now}), json!({"result": e}));
    };
    c("the current step", fresh.clone(), code(step), now, "ok");
    c("the step before", fresh.clone(), code(step - 1), now, "ok");
    c("the step after", fresh.clone(), code(step + 1), now, "ok");
    c("two steps before", fresh.clone(), code(step - 2), now, "car_code_wrong");
    c("two steps after", fresh.clone(), code(step + 2), now, "car_code_wrong");
    c(
        "a step already used (reused code)",
        slot(json!(step), json!([]), Value::Null),
        code(step),
        now,
        "car_code_wrong",
    );
    c(
        "a step older than the last used",
        slot(json!(step), json!([]), Value::Null),
        code(step - 1),
        now,
        "car_code_wrong",
    );
    c("the next step after the last used", slot(json!(step), json!([]), Value::Null), code(step + 1), now, "ok");
    c("an unknown slot", Value::Null, code(step), now, "car_code_wrong");
    c("a wrong code, first failure", fresh.clone(), "000000".into(), now, "car_code_wrong");
    let four = json!([now - 600_000, now - 300_000, now - 120_000, now - 1000]);
    c(
        "the fifth failure in 15 min locks the slot",
        slot(Value::Null, four.clone(), Value::Null),
        "000000".into(),
        now,
        "car_code_wrong",
    );
    let four_old = json!([now - 900_000, now - 300_000, now - 120_000, now - 1000]);
    c(
        "a failure exactly 15 min old no longer counts",
        slot(Value::Null, four_old, Value::Null),
        "000000".into(),
        now,
        "car_code_wrong",
    );
    c("the right code while locked", slot(Value::Null, json!([]), json!(now + 1)), code(step), now, "car_code_locked");
    c(
        "a wrong code while locked (not counted)",
        slot(Value::Null, json!([]), json!(now + 600_000)),
        "000000".into(),
        now,
        "car_code_locked",
    );
    c("the lock has just ended", slot(Value::Null, json!([]), json!(now)), code(step), now, "ok");
    c(
        "the right code after four failures (failures kept)",
        slot(Value::Null, four, Value::Null),
        code(step),
        now,
        "ok",
    );
    // B.5 rule 4, I.4: after the Pi's clock stepped back, stored times more than their window ahead are brought
    // back (failures to now, a lock to at most now + 900000); last_step is never moved back
    let mut c2 = |name: &str, slot: Value, code: String, e: Value| {
        f.case(name, "car_code", json!({"slot": slot, "code": code, "now_ms": now}), e);
    };
    c2(
        "clock stepped back: a failure stamped now + 1 h is re-stamped to now",
        slot(Value::Null, json!([now + 3_600_000]), Value::Null),
        "000000".into(),
        json!({"result": "car_code_wrong", "slot_after": {"secret": CC_SECRET, "last_step": null,
               "failures": [now, now], "locked_until_ms": null}}),
    );
    c2(
        "clock stepped back: a failure 10 min ahead is kept as stamped",
        slot(Value::Null, json!([now + 600_000]), Value::Null),
        "000000".into(),
        json!({"result": "car_code_wrong", "slot_after": {"secret": CC_SECRET, "last_step": null,
               "failures": [now + 600_000, now], "locked_until_ms": null}}),
    );
    c2(
        "clock stepped back: a lock until now + 1 h is cut to now + 900000",
        slot(Value::Null, json!([]), json!(now + 3_600_000)),
        code(step),
        json!({"result": "car_code_locked", "slot_after": {"secret": CC_SECRET, "last_step": null,
               "failures": [], "locked_until_ms": now + 900_000}}),
    );
    c2(
        "clock stepped back: last_step 100 steps ahead is kept (the current code is refused)",
        slot(json!(step + 100), json!([]), Value::Null),
        code(step),
        json!({"result": "car_code_wrong"}),
    );
    for tier in 0..=2u8 {
        for cc in [false, true] {
            for sw in [false, true] {
                let e = match (tier, cc, sw) {
                    (2, true, _) => "verify",
                    (2, false, true) => "car_code_needed",
                    (_, true, _) => "bad_args",
                    _ => "none",
                };
                f.case(
                    &format!("cc_rule tier {tier}, cc {cc}, Pi switch {sw}"),
                    "cc_rule",
                    json!({"tier": tier, "cc": cc, "pi_switch": sw}),
                    json!({"rule": e}),
                );
            }
        }
    }
    f
}

fn sched_file() -> File {
    let mut f = File::new(
        "sched.json",
        "S.2 to S.4, B.1a",
        "sched_message: the S.2 schema of a sched payload (after D.1); any invalid item drops the whole message \
         (the Pi leaves its own invalid items out and counts them in pi_invalid). \
         days_active: whether a window is active at a weekday (0 = Sunday) and minute in the item's zone; the day \
         bit names the day the window starts, start is inside, end is not. days_to_protocol: the protocol's \
         days_of_week. f_from_dc / dc_from_f: round half away from zero (JS: Math.sign(x) * \
         Math.round(Math.abs(x))). micro_degrees: the car's f32 (given by its bits) widened to f64, x 1e6, rounded \
         half away. latlon_equal: within 20 micro-degrees (inclusive). mirror: SM's S.4 action. car_name: the \
         Pi's normalisation of a car schedule name (S.2): Cc, Cf, U+2028, U+2029 removed, cut to 40, null (no name \
         key) when nothing or only White_Space is left.",
    );
    let p = |extra: &[(&str, Value)]| json!({"payload": text(&sched_payload(extra))});
    let rf = |field: &str| json!({"result": "refused", "field": field});
    f.case("a full sched", "sched_message", p(&[]), ok());
    f.case(
        "sharing off",
        "sched_message",
        json!({"payload": text(&{
            let mut v = sched_payload(&[("shared", json!(false)), ("items", json!([])), ("origin", json!("pi"))]);
            v.as_object_mut().unwrap().remove("car_read");
            v
        })}),
        ok(),
    );
    f.case("sharing off with items", "sched_message", p(&[("shared", json!(false))]), rf("items"));
    f.case("car_read never, no ok_ms", "sched_message", p(&[("car_read", json!({"state": "never"}))]), ok());
    f.case(
        "car_read never with ok_ms",
        "sched_message",
        p(&[("car_read", json!({"state": "never", "ok_ms": 1}))]),
        rf("car_read.ok_ms"),
    );
    f.case(
        "car_read ok without ok_ms",
        "sched_message",
        p(&[("car_read", json!({"state": "ok"}))]),
        rf("car_read.ok_ms"),
    );
    f.case(
        "car_read unaddressable 2, truncated",
        "sched_message",
        p(&[("car_read", json!({"state": "ok", "ok_ms": 1765386400000u64, "unaddressable": 2, "truncated": true}))]),
        ok(),
    );
    f.case(
        "car_read unaddressable 0 (must be absent)",
        "sched_message",
        p(&[("car_read", json!({"state": "ok", "ok_ms": 1, "unaddressable": 0}))]),
        rf("car_read.unaddressable"),
    );
    f.case("pi_invalid 2 (Pi schedules left out of items)", "sched_message", p(&[("pi_invalid", json!(2))]), ok());
    f.case("pi_invalid null is absent", "sched_message", p(&[("pi_invalid", Value::Null)]), ok());
    f.case("pi_invalid 0 (must be absent)", "sched_message", p(&[("pi_invalid", json!(0))]), rf("pi_invalid"));
    f.case("pi_invalid negative", "sched_message", p(&[("pi_invalid", json!(-1))]), rf("pi_invalid"));
    f.case("pi_invalid not an integer", "sched_message", p(&[("pi_invalid", json!("2"))]), rf("pi_invalid"));
    f.case(
        "sharing off with pi_invalid",
        "sched_message",
        p(&[("shared", json!(false)), ("items", json!([])), ("car_read", Value::Null), ("pi_invalid", json!(1))]),
        rf("pi_invalid"),
    );
    f.case("tz with a space", "sched_message", p(&[("tz", json!("Europe/Amster dam"))]), rf("tz"));
    f.case("origin unknown", "sched_message", p(&[("origin", json!("user"))]), rf("origin"));
    let mut it = items();
    it[4]["ver"] = json!(413);
    f.case("an item ver above the list ver", "sched_message", p(&[("items", json!(it))]), rf("items[4]"));
    let mut it = items();
    it.swap(0, 2);
    f.case("items out of order (precond before charge)", "sched_message", p(&[("items", json!(it))]), rf("items[1]"));
    let mut it = items();
    it.swap(0, 1);
    f.case("charge ids not ascending numerically", "sched_message", p(&[("items", json!(it))]), rf("items[1]"));
    let mut it = items();
    it.insert(1, it[0].clone());
    f.case("a duplicate id", "sched_message", p(&[("items", json!(it))]), rf("items[1]"));
    let mut it = items();
    it[4]["id"] = json!("bh-1A2B3C4D");
    f.case("an upper-case bh- id", "sched_message", p(&[("items", json!(it))]), rf("items[4]"));
    let mut it = items();
    it[0]["type"] = json!("precond");
    f.case("a type that does not match the id", "sched_message", p(&[("items", json!(it))]), rf("items[0]"));
    let mut it = items();
    it.pop();
    f.case("wu missing", "sched_message", p(&[("items", json!(it))]), rf("items"));
    let mut it = items();
    it[0].as_object_mut().unwrap().remove("start");
    it[0].as_object_mut().unwrap().remove("end");
    f.case("a charge item with neither start nor end", "sched_message", p(&[("items", json!(it))]), rf("items[0]."));
    let mut it = items();
    it[0]["color"] = json!("red");
    f.case("an item with an unknown key", "sched_message", p(&[("items", json!(it))]), rf("items[0].color"));
    let mut it = items();
    it[0]["name"] = json!("N".repeat(41));
    f.case("an item name of 41", "sched_message", p(&[("items", json!(it))]), rf("items[0].name"));
    let mut it = items();
    it[5]["below_dc"] = json!(-50);
    f.case(
        "wu with below_dc (v1.1 field) refused",
        "sched_message",
        p(&[("items", json!(it))]),
        rf("items[5].below_dc"),
    );
    let mut it = items();
    it[5]["high_dc"] = json!(-24);
    f.case(
        "wu high_dc = low_dc + 26 refused",
        "sched_message",
        p(&[("items", json!(it))]),
        json!({"result": "refused", "field": "items[5].high_dc", "why": "below_plus_27"}),
    );
    let mut it = items();
    it[5]["low_dc"] = json!(-289);
    f.case("wu with a negative low_dc", "sched_message", p(&[("items", json!(it))]), ok());
    let mut it = items();
    it[0]["lat"] = json!(37774899.0);
    f.case(
        "a float lat",
        "sched_message",
        json!({"payload": text(&sched_payload(&[("items", json!(it))]))}),
        json!({"result": "refused", "why": "bad_number"}),
    );
    let heat = |n: u64| json!({"id": format!("bh-{}", n + 1), "type": "battery_heat", "ver": 1, "origin": "pi", "at_ms": 1, "days": 1, "start": 0, "one_time": false, "enabled": true});
    let mut many: Vec<Value> = (0..21).map(heat).collect();
    many.push(items().pop().unwrap());
    f.case("21 battery_heat items", "sched_message", p(&[("items", json!(many))]), rf("items"));
    let mut twenty: Vec<Value> = (0..20).map(heat).collect();
    twenty.push(items().pop().unwrap());
    f.case("20 battery_heat items", "sched_message", p(&[("items", json!(twenty))]), ok());
    // bh- ids sort numerically (S.2)
    let wu_item = items().pop().unwrap();
    f.case(
        "bh-9 before bh-10 (numeric order)",
        "sched_message",
        p(&[("items", json!([heat(8), heat(9), wu_item.clone()]))]),
        ok(),
    );
    f.case(
        "bh-10 before bh-9 refused",
        "sched_message",
        p(&[("items", json!([heat(9), heat(8), wu_item.clone()]))]),
        json!({"result": "refused", "field": "items[1]", "why": "out_of_order"}),
    );
    let mut it = items();
    it[4]["id"] = json!("bh-01765380000");
    f.case("a bh- id with a leading zero", "sched_message", p(&[("items", json!(it))]), rf("items[4]"));
    // battery_heat fields (S.3, v1.2)
    let mut it = items();
    it[4]["end"] = json!(60);
    f.case("a battery_heat item with end refused", "sched_message", p(&[("items", json!(it))]), rf("items[4].end"));
    let mut it = items();
    it[4]["how"] = json!("manual");
    f.case("a battery_heat item with how refused", "sched_message", p(&[("items", json!(it))]), rf("items[4].how"));
    let mut it = items();
    it[4]["times"] = json!({"mon": 1380, "tue": 300});
    it[4]["days"] = json!(1);
    f.case(
        "a battery_heat item with times not in canonical form (accepted; only keys and values are checked)",
        "sched_message",
        p(&[("items", json!(it))]),
        ok(),
    );
    let mut it = items();
    it[4]["times"] = json!({"monday": 300});
    f.case(
        "a battery_heat item with an unknown day in times refused",
        "sched_message",
        p(&[("items", json!(it))]),
        json!({"result": "refused", "field": "items[4].times", "why": "unknown_day"}),
    );
    let mut it = items();
    it[4]["name"] = json!("N".repeat(40));
    f.case("a battery_heat item name of 40", "sched_message", p(&[("items", json!(it))]), ok());
    // car items: days 0 only with one_time (the car's own rule)
    let mut it = items();
    it[1]["days"] = json!(0);
    f.case("a one-time charge item with days 0", "sched_message", p(&[("items", json!(it))]), ok());
    let mut it = items();
    it[0]["days"] = json!(0);
    f.case(
        "a weekly charge item with days 0 refused",
        "sched_message",
        p(&[("items", json!(it))]),
        json!({"result": "refused", "field": "items[0].days", "why": "zero_needs_one_time"}),
    );
    // S.2 "Car field values": the Pi's normalisation of a car schedule name before publishing
    let mut cn = |name: &str, input: String, want: Value| {
        f.case(&format!("car name: {name}"), "car_name", json!({"name": input}), json!({"name": want}));
    };
    cn("plain", "Home".into(), json!("Home"));
    cn("U+202E removed", "Home\u{202e}".into(), json!("Home"));
    cn("a zero-width space removed", "a\u{200b}b".into(), json!("ab"));
    cn("a ZWJ emoji sequence loses the ZWJ", "\u{1F468}\u{200D}\u{1F469}".into(), json!("\u{1F468}\u{1F469}"));
    cn("41 characters cut to 40", "N".repeat(41), json!("N".repeat(40)));
    cn("a soft hyphen only (absent)", "\u{ad}".into(), Value::Null);
    cn("spaces only (absent)", "   ".into(), Value::Null);
    cn("empty (absent)", String::new(), Value::Null);
    cn(
        "41 characters with one Cf inside: 40 after stripping",
        format!("{}\u{200b}{}", "N".repeat(20), "N".repeat(20)),
        json!("N".repeat(40)),
    );
    cn(
        "42 characters with one Cf inside: cut to 40",
        format!("{}\u{200b}{}", "N".repeat(20), "N".repeat(21)),
        json!("N".repeat(40)),
    );
    cn("a newline and a line separator removed", "Ho\nme\u{2028}".into(), json!("Home"));
    cn("leading and trailing spaces kept", " Home ".into(), json!(" Home "));
    // days
    let mut d = |name: &str, days: u64, start: u64, end: u64, wd: u64, minute: u64, e: bool| {
        f.case(
            name,
            "days_active",
            json!({"days": days, "start": start, "end": end, "weekday": wd, "minute": minute}),
            json!({"active": e}),
        );
    };
    d("weekdays 02:00-06:00, Monday 03:00", 62, 120, 360, 1, 180, true);
    d("weekdays 02:00-06:00, Sunday 03:00", 62, 120, 360, 0, 180, false);
    d("weekdays 02:00-06:00, Monday 06:00 (end excluded)", 62, 120, 360, 1, 360, false);
    d("weekdays 02:00-06:00, Monday 02:00 (start included)", 62, 120, 360, 1, 120, true);
    d("Friday 23:00-01:00, Friday 23:30", 32, 1380, 60, 5, 1410, true);
    d("Friday 23:00-01:00, Saturday 00:30 (the window started Friday)", 32, 1380, 60, 6, 30, true);
    d("Friday 23:00-01:00, Saturday 23:30 (Saturday not set)", 32, 1380, 60, 6, 1410, false);
    d("Friday 23:00-01:00, Friday 00:30 (that belongs to Thursday)", 32, 1380, 60, 5, 30, false);
    d("Saturday 23:00-01:00, Sunday 00:30 (wraps the week)", 64, 1380, 60, 0, 30, true);
    d("Sunday 23:00-01:00, Monday 00:59", 1, 1380, 60, 1, 59, true);
    d("Sunday 23:00-01:00, Monday 01:00", 1, 1380, 60, 1, 60, false);
    for days in [1u64, 2, 62, 64, 65, 127] {
        f.case(
            &format!("days {days} to days_of_week"),
            "days_to_protocol",
            json!({"days": days}),
            json!({"days_of_week": days}),
        );
    }
    // temperatures (B.1a): negative halves round away from zero
    for (dc, fv) in [
        (-225i64, -9i64),
        (-175, 1),
        (-275, -18),
        (25, 37),
        (-25, 28),
        (-400, -40),
        (-178, 0),
        (-300, -22),
        (100, 50),
        (-200, -4),
        (250, 77),
        (0, 32),
        (-50, 23),
        (50, 41),
    ] {
        f.case(&format!("f_from_dc {dc}"), "f_from_dc", json!({"dc": dc}), json!({"f": fv}));
    }
    for (fv, dc) in [
        (-40i64, -400i64),
        (0, -178),
        (32, 0),
        (-22, -300),
        (50, 100),
        (-4, -200),
        (77, 250),
        (-9, -228),
        (1, -172),
        (212, 1000),
        (33, 6),
        (31, -6),
        (38, 33),
        (40, 44),
        (70, 211),
        (60, 156),
        (100, 378),
        (-20, -289),
        (80, 267),
    ] {
        f.case(&format!("dc_from_f {fv}"), "dc_from_f", json!({"f": fv}), json!({"dc": dc}));
    }
    // a touched-then-untouched field never drifts: an untouched field is sent with its original dc (B.1a); the
    // pair below shows why: dc -225 -> -9 °F -> -228 dc
    f.case("round trip drift: dc_from_f(f_from_dc(-225))", "dc_from_f", json!({"f": -9}), json!({"dc": -228}));
    // coordinates
    for (name, v) in [
        ("37.7749", 37.7749f32),
        ("-122.4194", -122.4194f32),
        ("1/128 (an exact half after x 1e6)", 0.0078125f32),
        ("-1/128 (a negative exact half)", -0.0078125f32),
        ("90", 90.0f32),
        ("-180", -180.0f32),
        ("0", 0.0f32),
    ] {
        f.case(
            &format!("micro_degrees {name}"),
            "micro_degrees",
            json!({"f32_bits": format!("{:08x}", v.to_bits())}),
            Value::Null,
        );
    }
    assert_eq!(carlink::sched::micro_degrees(0.0078125), 7813);
    assert_eq!(carlink::sched::micro_degrees(-0.0078125), -7813);
    for (a, b, e) in [
        (37774899i64, 37774919i64, true),
        (37774899, 37774920, false),
        (37774899, 37774884, true),
        (-122419403, -122419423, true),
        (-122419403, -122419424, false),
    ] {
        f.case(&format!("latlon_equal {a} {b}"), "latlon_equal", json!({"a": a, "b": b}), json!({"equal": e}));
    }
    // S.4
    let st_items = items();
    let stored = json!({"shared": true, "tz": "Europe/Amsterdam", "items": st_items});
    let with_m = json!({"last_n": 231, "last_ver": 412, "stored": stored});
    let no_m = json!({"last_n": 231, "last_ver": 412, "stored": null});
    let m = |n: u64, ver: u64, shared: bool, tz: &str, items: Vec<Value>| json!({"n": n, "ver": ver, "shared": shared, "tz": tz, "items": items});
    let mut changed = items();
    changed[0]["start"] = json!(150);
    let mut mc = |name: &str, mirror: &Value, msg: Value, e: &str| {
        f.case(name, "mirror", json!({"mirror": mirror, "msg": msg}), json!({"action": e}));
    };
    mc("a higher ver replaces", &with_m, m(232, 413, true, "Europe/Amsterdam", changed.clone()), "accept");
    mc(
        "a higher ver with an item gone replaces (the deletion propagates)",
        &with_m,
        m(232, 413, true, "Europe/Amsterdam", items()[1..].to_vec()),
        "accept",
    );
    mc(
        "the same ver, same content, new n (heartbeat)",
        &with_m,
        m(232, 412, true, "Europe/Amsterdam", items()),
        "accept",
    );
    mc(
        "the same ver with different items",
        &with_m,
        m(232, 412, true, "Europe/Amsterdam", changed.clone()),
        "conflict",
    );
    mc("the same ver with another tz", &with_m, m(232, 412, true, "Europe/Berlin", items()), "conflict");
    mc("the same ver with shared false", &with_m, m(232, 412, false, "Europe/Amsterdam", items()), "conflict");
    mc("a lower ver", &with_m, m(232, 411, true, "Europe/Amsterdam", items()), "conflict");
    mc("n not greater (an old retained copy)", &with_m, m(231, 413, true, "Europe/Amsterdam", changed.clone()), "drop");
    mc("n lower", &with_m, m(230, 412, true, "Europe/Amsterdam", items()), "drop");
    mc(
        "no mirror: the retained copy already counted rebuilds it (n and ver equal)",
        &no_m,
        m(231, 412, true, "Europe/Amsterdam", items()),
        "accept",
    );
    mc("no mirror: higher", &no_m, m(240, 420, true, "Europe/Amsterdam", items()), "accept");
    mc("no mirror: n lower", &no_m, m(230, 412, true, "Europe/Amsterdam", items()), "drop");
    mc("no mirror: ver lower", &no_m, m(231, 411, true, "Europe/Amsterdam", items()), "conflict");
    mc(
        "never received (marks 0)",
        &json!({"last_n": 0, "last_ver": 0, "stored": null}),
        m(1, 1, true, "Europe/Amsterdam", items()),
        "accept",
    );
    f
}

fn log_file() -> File {
    let mut f = File::new(
        "log.json",
        "D.8",
        "lines: entries 1 to 9 exactly as the Pi writes them (without the newline; one of each D.8 kind, optional \
         fields omitted). An entry line is at most 2048 bytes (longer: bad_entry). entry_hash: SHA-256 of the \
         line bytes. log_batch: SM's check of a batch (first_n, entries as base64url of the line bytes, \
         prev_hash: the hash of entry first_n - 1 when known, null when not; entry 1's prev is 64 zeros): ok with \
         the last entry's hash, or the first issue as <issue>@<n> (break: prev is not the hash of entry n - 1). \
         seal: the batch as a signed t:log envelope.",
    );
    let lines = log_lines();
    f.fixtures = json!({"lines": lines, "keys": keys_fixture()});
    for (n, l) in lines.iter().enumerate() {
        f.case(&format!("hash of entry {}", n + 1), "entry_hash", json!({"line": l}), Value::Null);
    }
    let b64: Vec<String> = lines.iter().map(|l| b64url(l.as_bytes())).collect();
    f.case(
        "the batch 1..9",
        "log_batch",
        json!({"first_n": 1, "entries": b64, "prev_hash": null}),
        json!({"result": "ok", "last_hash": carlink::log::entry_hash(lines[8].as_bytes())}),
    );
    f.case(
        "entries 3..9 with the hash of entry 2",
        "log_batch",
        json!({"first_n": 3, "entries": b64[2..], "prev_hash": carlink::log::entry_hash(lines[1].as_bytes())}),
        ok(),
    );
    f.case(
        "entries 3..9 with no known prev",
        "log_batch",
        json!({"first_n": 3, "entries": b64[2..], "prev_hash": null}),
        ok(),
    );
    f.case(
        "entries 3..9 with a wrong prev (a gap)",
        "log_batch",
        json!({"first_n": 3, "entries": b64[2..], "prev_hash": carlink::log::entry_hash(lines[0].as_bytes())}),
        res("break@3"),
    );
    // entry 3 re-serialised: same content, keys in another order
    let v: Value = serde_json::from_str(&lines[2]).unwrap();
    let reser = serde_json::to_string(&v).unwrap();
    assert_ne!(reser, lines[2]);
    let mut b = b64.clone();
    b[2] = b64url(reser.as_bytes());
    f.case(
        "entry 3 re-serialised (key order changed) breaks the chain at 4",
        "log_batch",
        json!({"first_n": 1, "entries": b, "prev_hash": null}),
        res("break@4"),
    );
    let mut b = b64.clone();
    b[2] = b64url(format!("{} ", lines[2]).as_bytes());
    f.case(
        "entry 3 with a trailing space breaks the chain at 4",
        "log_batch",
        json!({"first_n": 1, "entries": b, "prev_hash": null}),
        res("break@4"),
    );
    let bad1 = lines[0].replace(carlink::log::GENESIS, &"1".repeat(64));
    let mut b = b64.clone();
    b[0] = b64url(bad1.as_bytes());
    f.case(
        "entry 1 whose prev is not 64 zeros",
        "log_batch",
        json!({"first_n": 1, "entries": b, "prev_hash": null}),
        res("break@1"),
    );
    let b: Vec<String> = vec![b64[0].clone(), b64[1].clone(), b64[3].clone()];
    f.case(
        "entries 1, 2, 4 (a missing entry)",
        "log_batch",
        json!({"first_n": 1, "entries": b, "prev_hash": null}),
        res("wrong_n@3"),
    );
    let mut b = b64.clone();
    b[1] = b64url(lines[1].replacen("\"kind\":\"boot\"", "\"kind\":\"boot\",\"kind\":\"boot\"", 1).as_bytes());
    f.case(
        "an entry with a duplicate key",
        "log_batch",
        json!({"first_n": 1, "entries": b, "prev_hash": null}),
        res("duplicate_key@2"),
    );
    let mut b = b64.clone();
    b[1] = format!("{}=", b64[1]);
    f.case(
        "an entry with base64 padding",
        "log_batch",
        json!({"first_n": 1, "entries": b, "prev_hash": null}),
        res("bad_base64@2"),
    );
    let mut b = b64.clone();
    b[1] = b64url(lines[1].replace("\"boot\"", "\"reboot\"").as_bytes());
    f.case("an unknown kind", "log_batch", json!({"first_n": 1, "entries": b, "prev_hash": null}), res("bad_entry@2"));
    // D.8: an entry line is at most 2048 bytes
    let sized = |len: usize| {
        let head =
            format!(r#"{{"n":1,"prev":"{}","at_ms":1765390000000,"kind":"boot","version":""#, carlink::log::GENESIS);
        let line = format!("{head}{}\"}}", "x".repeat(len - head.len() - 2));
        assert_eq!(line.len(), len);
        b64url(line.as_bytes())
    };
    f.case(
        "an entry line of 2048 bytes",
        "log_batch",
        json!({"first_n": 1, "entries": [sized(2048)], "prev_hash": null}),
        json!({"result": "ok"}),
    );
    f.case(
        "an entry line of 2049 bytes",
        "log_batch",
        json!({"first_n": 1, "entries": [sized(2049)], "prev_hash": null}),
        res("bad_entry@1"),
    );
    // D.1: senders omit empty optional fields, but a receiver takes `null` as absent
    let with_null = format!(
        r#"{{"n":1,"prev":"{}","at_ms":1765390000000,"kind":"cmd","id":"01JF3Q8V7Y5K2M9N4P6R8T0W2X","seq":1043,"status":"done","code":"ok","cc_slot":null}}"#,
        carlink::log::GENESIS
    );
    f.case(
        "an entry with cc_slot null (accepted as absent)",
        "log_batch",
        json!({"first_n": 1, "entries": [b64url(with_null.as_bytes())], "prev_hash": null}),
        json!({"result": "ok"}),
    );
    let b21: Vec<String> = (0..21).map(|_| b64[0].clone()).collect();
    f.case("21 entries", "log_batch", json!({"first_n": 1, "entries": b21, "prev_hash": null}), res("bad_batch"));
    f.case(
        "the batch as a signed log",
        "seal",
        json!({"signer": "pi", "t": "log", "payload": {"text": text(&log_payload())}}),
        Value::Null,
    );
    f
}

fn checks_file() -> File {
    let mut f = File::new(
        "checks.json",
        "I.3, D.2, D.3, D.5, E.3",
        "The Pi's checks of a req envelope, in the I.3 order, from the raw MQTT payload. fixtures.state is the \
         Pi's state and fixtures.lookups its stateful answers; a case's in.state / in.lookups replace keys of \
         them. lookups: id_cache (no | in_progress | accepted | final | orphaned, D.5), car_code (the answer of the \
         B.5 check of cc; a verified step is already used up in the slot), caps_ok (I.4 would allow it), \
         idem_earlier (the earlier accepted id with the same idem whose record still blocks), executor_busy, \
         store_queue_full. out: drop (silent; check names which), republish_cached, final (the only result: no \
         accepted), or accept. persist_seq: the outcome comes after the seq check, so last_seq and the received \
         entry are persisted (one fsynced write) before acting. in.payload is the signed payload, for reading.",
    );
    f.fixtures = json!({"state": base_state(), "lookups": base_lookups(), "keys": keys_fixture()});
    let sm = key("sm");
    let base = req_payload(&[]);
    let seal = |p: &str| String::from_utf8(envelope::seal(Kind::Req, &sm, p.as_bytes())).unwrap();
    let mut c = |name: &str, payload: String, env: Option<String>, state: Value, lookups: Value, e: Value| {
        let env = env.unwrap_or_else(|| seal(&payload));
        let mut input = json!({"payload": payload, "envelope": {"text": env}});
        if !state.is_null() {
            input["state"] = state;
        }
        if !lookups.is_null() {
            input["lookups"] = lookups;
        }
        f.case(name, "i3", input, e);
    };
    let p = |extra: &[(&str, Value)]| text(&req_payload(extra));
    let n = Value::Null;
    let accept = |tier: u8| json!({"result": "accept", "tier": tier, "pi_only": false, "persist_seq": true});
    let refused = |code: &str| json!({"result": "final", "status": "refused", "code": code, "persist_seq": true});
    let dropw = |w: &str| json!({"result": "drop", "check": w, "persist_seq": false});
    c("a good set-charge-limit", text(&base), None, n.clone(), n.clone(), accept(0));
    // before the signature
    let pi_signed = String::from_utf8(envelope::outer(
        "req",
        &kid_of("sm"),
        &b64url(text(&base).as_bytes()),
        &b64url(&envelope::sign(Kind::Req, &key("pi"), text(&base).as_bytes())),
    ))
    .unwrap();
    c(
        "signed by the Pi key under the SM kid",
        text(&base),
        Some(pi_signed),
        n.clone(),
        n.clone(),
        dropw("bad_signature"),
    );
    let env2 = String::from_utf8(envelope::seal(Kind::Req, &key("sm2"), text(&base).as_bytes())).unwrap();
    c(
        "signed by another SM key (its own kid)",
        text(&base),
        Some(env2.clone()),
        n.clone(),
        n.clone(),
        dropw("wrong_kid"),
    );
    c(
        "after rotate-key: the new kid pinned",
        text(&base),
        Some(env2),
        json!({"sm_kid": kid_of("sm2"), "sm_pub": enc::hex_lower(&pub_of("sm2"))}),
        n.clone(),
        accept(0),
    );
    let big = p(&[("pad", json!("x".repeat(3100)))]);
    c("over 4 KiB", big, None, n.clone(), n.clone(), dropw("too_large"));
    c(
        "a duplicate key in args",
        text(&base).replacen("{\"pct\":80}", "{\"pct\":80,\"pct\":100}", 1),
        None,
        n.clone(),
        n.clone(),
        dropw("bad_payload"),
    );
    c("v 2", p(&[("v", json!(2))]), None, n.clone(), n.clone(), dropw("bad_version"));
    // before the seq
    c("another car", p(&[("car", json!("c2"))]), None, n.clone(), n.clone(), dropw("wrong_car"));
    c("another vin_h", p(&[("vin_h", json!("0000000000000000"))]), None, n.clone(), n.clone(), dropw("wrong_vin_h"));
    c(
        "a lower-case id",
        p(&[("id", json!("01jf3q8v7y5k2m9n4p6r8t0w2x"))]),
        None,
        n.clone(),
        n.clone(),
        dropw("bad_id"),
    );
    c("seq 0", p(&[("seq", json!(0))]), None, json!({"last_seq": 0}), n.clone(), dropw("bad_seq"));
    c("seq as a string", p(&[("seq", json!("1043"))]), None, n.clone(), n.clone(), dropw("bad_seq"));
    c("seq 2^53-1", p(&[("seq", json!(9007199254740991i64))]), None, n.clone(), n.clone(), accept(0));
    c(
        "an id with a cached final: re-publish it (even with an old seq)",
        p(&[("seq", json!(5))]),
        None,
        n.clone(),
        json!({"id_cache": "final"}),
        json!({"result": "republish_cached", "persist_seq": false}),
    );
    c(
        "an id with only accepted cached (this process): re-publish accepted",
        text(&base),
        None,
        n.clone(),
        json!({"id_cache": "accepted"}),
        json!({"result": "republish_cached", "persist_seq": false}),
    );
    c(
        "an id still in progress with no signed result: silent drop",
        text(&base),
        None,
        n.clone(),
        json!({"id_cache": "in_progress"}),
        dropw("in_progress"),
    );
    c(
        "an orphaned id (received before a restart, accepted sent, no final): restart answer",
        text(&base),
        None,
        n.clone(),
        json!({"id_cache": "orphaned"}),
        json!({"result": "final", "status": "failed", "code": "internal", "persist_seq": false}),
    );
    c("seq equal to last_seq (replay)", text(&base), None, json!({"last_seq": 1043}), n.clone(), dropw("old_seq"));
    c("seq below last_seq", text(&base), None, json!({"last_seq": 2000}), n.clone(), dropw("old_seq"));
    // signed results, in order
    c("clock not synced", text(&base), None, json!({"clock_synced": false}), n.clone(), refused("clock_unsynced"));
    c(
        "clock not synced beats an expired deadline",
        text(&base),
        None,
        json!({"clock_synced": false, "now_ms": 1765390050000u64}),
        n.clone(),
        refused("clock_unsynced"),
    );
    c(
        "issued 5001 ms ahead of the Pi",
        text(&base),
        None,
        json!({"now_ms": 1765389994999u64}),
        n.clone(),
        refused("clock_skew"),
    );
    c("issued 5000 ms ahead of the Pi", text(&base), None, json!({"now_ms": 1765389995000u64}), n.clone(), accept(0));
    c("issued_ms missing", p(&[("issued_ms", n.clone())]), None, n.clone(), n.clone(), refused("bad_args"));
    c(
        "deadline passed by 1 ms",
        text(&base),
        None,
        json!({"now_ms": 1765390040001u64}),
        n.clone(),
        json!({"result": "final", "status": "expired", "code": "expired"}),
    );
    c("now equal to the deadline", text(&base), None, json!({"now_ms": 1765390040000u64}), n.clone(), accept(0));
    c(
        "expired beats a BLOCK name",
        p(&[("verb", json!("summon"))]),
        None,
        json!({"now_ms": 1765390040001u64}),
        n.clone(),
        json!({"status": "expired"}),
    );
    c(
        "BLOCK: summon",
        p(&[("verb", json!("summon")), ("args", json!({}))]),
        None,
        n.clone(),
        n.clone(),
        refused("blocked_verb"),
    );
    c(
        "BLOCK: key-remove-all",
        p(&[("verb", json!("key-remove-all")), ("args", json!({}))]),
        None,
        n.clone(),
        n.clone(),
        refused("blocked_verb"),
    );
    c(
        "reserved: navigation-share",
        p(&[("verb", json!("navigation-share")), ("args", json!({}))]),
        None,
        n.clone(),
        n.clone(),
        refused("unknown_verb"),
    );
    c(
        "internal row: charge-schedule-add",
        p(&[("verb", json!("charge-schedule-add")), ("args", base_args("charge-schedule-add"))]),
        None,
        n.clone(),
        n.clone(),
        refused("unknown_verb"),
    );
    c("an unknown name", p(&[("verb", json!("open-sesame"))]), None, n.clone(), n.clone(), refused("unknown_verb"));
    c(
        "a verb this build does not support",
        text(&base),
        None,
        json!({"supported": ["wake", "lock"]}),
        n.clone(),
        refused("unknown_verb"),
    );
    c("verb not a string", p(&[("verb", json!(7))]), None, n.clone(), n.clone(), refused("bad_args"));
    c("window 0", p(&[("exec_deadline_ms", json!(1765390000000u64))]), None, n.clone(), n.clone(), refused("bad_args"));
    c(
        "deadline before issued",
        p(&[("exec_deadline_ms", json!(1765389999999u64))]),
        None,
        json!({"now_ms": 1765389996000u64}),
        n.clone(),
        refused("bad_args"),
    );
    c(
        "window 40001 ms for a 40 s verb",
        p(&[("exec_deadline_ms", json!(1765390040001u64))]),
        None,
        n.clone(),
        n.clone(),
        refused("bad_args"),
    );
    c(
        "window 120 s for battery-precondition (75 s)",
        p(&[
            ("verb", json!("battery-precondition")),
            ("args", json!({"on": true})),
            ("exec_deadline_ms", json!(1765390120000u64)),
        ]),
        None,
        n.clone(),
        n.clone(),
        refused("bad_args"),
    );
    c(
        "window 75 s for battery-precondition",
        p(&[
            ("verb", json!("battery-precondition")),
            ("args", json!({"on": true})),
            ("exec_deadline_ms", json!(1765390075000u64)),
        ]),
        None,
        n.clone(),
        n.clone(),
        accept(0),
    );
    c(
        "an actor not matching the regex",
        p(&[("actor", json!("u-3F9A0C1D2E4B"))]),
        None,
        n.clone(),
        n.clone(),
        refused("bad_args"),
    );
    c(
        "actor sys without idem (ping)",
        text(&req_payload(&[
            ("verb", json!("ping")),
            ("args", json!({})),
            ("actor", json!("sys")),
            ("idem", n.clone()),
            ("exec_deadline_ms", json!(1765390025000u64)),
        ])),
        None,
        n.clone(),
        n.clone(),
        accept(0),
    );
    c("actor sys with idem", p(&[("actor", json!("sys"))]), None, n.clone(), n.clone(), refused("bad_args"));
    c("actor u- without idem", p(&[("idem", n.clone())]), None, n.clone(), n.clone(), refused("bad_args"));
    c("actor sched-12 with idem", p(&[("actor", json!("sched-12"))]), None, n.clone(), n.clone(), accept(0));
    c("actor sched-0", p(&[("actor", json!("sched-0"))]), None, n.clone(), n.clone(), refused("bad_args"));
    c(
        "idem in upper case",
        p(&[("idem", json!(keys::idem(42, "c1", "k3VgV0bM9yq2T8wZ").to_uppercase()))]),
        None,
        n.clone(),
        n.clone(),
        refused("bad_args"),
    );
    c("args missing", p(&[("args", n.clone())]), None, n.clone(), n.clone(), refused("bad_args"));
    c(
        "args with an unknown key",
        p(&[("args", json!({"pct": 80, "force": true}))]),
        None,
        n.clone(),
        n.clone(),
        refused("bad_args"),
    );
    c("args out of range", p(&[("args", json!({"pct": 49}))]), None, n.clone(), n.clone(), refused("bad_args"));
    c("an unknown top-level key (ignored)", p(&[("future", json!({"x": 1}))]), None, n.clone(), n.clone(), accept(0));
    c("cc null equals absent", p(&[("cc", Value::Null)]), None, n.clone(), n.clone(), accept(0));
    let unlock = |extra: &[(&str, Value)]| {
        let mut e = vec![
            ("verb", json!("unlock")),
            ("args", json!({})),
            ("tier", json!(2)),
            ("exec_deadline_ms", json!(1765390025000u64)),
        ];
        e.extend_from_slice(extra);
        text(&req_payload(&e))
    };
    c("unlock with tier 1", unlock(&[("tier", json!(1))]), None, n.clone(), n.clone(), refused("tier_too_low"));
    c("unlock with tier 0", unlock(&[("tier", json!(0))]), None, n.clone(), n.clone(), refused("tier_too_low"));
    c("set-charge-limit with tier 1", p(&[("tier", json!(1))]), None, n.clone(), n.clone(), refused("bad_args"));
    c("tier 3", unlock(&[("tier", json!(3))]), None, n.clone(), n.clone(), refused("bad_args"));
    c("tier -1", p(&[("tier", json!(-1))]), None, n.clone(), n.clone(), refused("bad_args"));
    c("tier missing", p(&[("tier", n.clone())]), None, n.clone(), n.clone(), refused("bad_args"));
    c(
        "tonneau stop tier 0",
        p(&[("verb", json!("tonneau")), ("args", json!({"action": "stop"}))]),
        None,
        n.clone(),
        n.clone(),
        accept(0),
    );
    c(
        "tonneau open tier 0 (too low)",
        p(&[("verb", json!("tonneau")), ("args", json!({"action": "open"}))]),
        None,
        n.clone(),
        n.clone(),
        refused("tier_too_low"),
    );
    let cc = json!({"slot": "cc-1a2b3c4d", "code": "123456"});
    let honk = text(&req_payload(&[
        ("verb", json!("honk")),
        ("args", json!({})),
        ("tier", json!(1)),
        ("exec_deadline_ms", json!(1765390025000u64)),
        ("cc", cc.clone()),
    ]));
    c("cc on a T1 verb", honk, None, n.clone(), n.clone(), refused("bad_args"));
    c(
        "cc with a bad slot",
        unlock(&[("cc", json!({"slot": "cc-1A2B3C4D", "code": "123456"}))]),
        None,
        n.clone(),
        n.clone(),
        refused("bad_args"),
    );
    c(
        "cc with a 5-digit code",
        unlock(&[("cc", json!({"slot": "cc-1a2b3c4d", "code": "12345"}))]),
        None,
        n.clone(),
        n.clone(),
        refused("bad_args"),
    );
    c(
        "cc with the code as a number",
        unlock(&[("cc", json!({"slot": "cc-1a2b3c4d", "code": 123456}))]),
        None,
        n.clone(),
        n.clone(),
        refused("bad_args"),
    );
    c(
        "cc with an extra key",
        unlock(&[("cc", json!({"slot": "cc-1a2b3c4d", "code": "123456", "x": 1}))]),
        None,
        n.clone(),
        n.clone(),
        refused("bad_args"),
    );
    c("control off", text(&base), None, json!({"control_on": false}), n.clone(), refused("control_off"));
    c(
        "bad args beat control off",
        p(&[("args", json!({"pct": 49}))]),
        None,
        json!({"control_on": false}),
        n.clone(),
        refused("bad_args"),
    );
    c("group off", text(&base), None, json!({"allow": ["comfort"]}), n.clone(), refused("group_off"));
    c(
        "sunroof close needs comfort, not access",
        p(&[("verb", json!("sunroof")), ("args", json!({"action": "close"}))]),
        None,
        json!({"allow": ["comfort"]}),
        n.clone(),
        accept(0),
    );
    let wake = p(&[("verb", json!("wake")), ("args", json!({}))]);
    c(
        "wake with only schedules allowed",
        wake.clone(),
        None,
        json!({"allow": ["schedules"]}),
        n.clone(),
        refused("group_off"),
    );
    c("wake with nothing allowed", wake.clone(), None, json!({"allow": []}), n.clone(), refused("group_off"));
    c("wake with comfort allowed", wake, None, json!({"allow": ["comfort"]}), n.clone(), accept(0));
    let ping = text(&req_payload(&[
        ("verb", json!("ping")),
        ("args", json!({})),
        ("actor", json!("sys")),
        ("idem", n.clone()),
        ("exec_deadline_ms", json!(1765390025000u64)),
    ]));
    c("ping with nothing allowed (system)", ping.clone(), None, json!({"allow": []}), n.clone(), accept(0));
    c("ping while the executor is busy", ping, None, n.clone(), json!({"executor_busy": true}), accept(0));
    c("unlock, T2 without cc, Pi switch off", unlock(&[]), None, n.clone(), n.clone(), accept(2));
    c(
        "unlock, T2 without cc, Pi switch on",
        unlock(&[]),
        None,
        json!({"car_code_switch": true}),
        n.clone(),
        refused("car_code_needed"),
    );
    c(
        "unlock with cc, switch off: verified anyway (wrong)",
        unlock(&[("cc", cc.clone())]),
        None,
        n.clone(),
        json!({"car_code": "car_code_wrong"}),
        refused("car_code_wrong"),
    );
    c(
        "unlock with cc, switch on: locked slot",
        unlock(&[("cc", cc.clone())]),
        None,
        json!({"car_code_switch": true}),
        json!({"car_code": "car_code_locked"}),
        refused("car_code_locked"),
    );
    c(
        "unlock with a good cc",
        unlock(&[("cc", cc.clone())]),
        None,
        json!({"car_code_switch": true}),
        n.clone(),
        accept(2),
    );
    c(
        "group off beats the car code",
        unlock(&[]),
        None,
        json!({"car_code_switch": true, "allow": ["comfort"]}),
        n.clone(),
        refused("group_off"),
    );
    c(
        "car code beats the caps",
        unlock(&[]),
        None,
        json!({"car_code_switch": true}),
        json!({"caps_ok": false}),
        refused("car_code_needed"),
    );
    c("Pi caps reached", text(&base), None, n.clone(), json!({"caps_ok": false}), refused("rate_limited"));
    c(
        "the same idem as an earlier id",
        text(&base),
        None,
        n.clone(),
        json!({"idem_earlier": "01JF3Q8V7Y5K2M9N4P6R8T0W2W"}),
        refused("duplicate_of:01JF3Q8V7Y5K2M9N4P6R8T0W2W"),
    );
    c(
        "caps beat the idem duplicate",
        text(&base),
        None,
        n.clone(),
        json!({"caps_ok": false, "idem_earlier": "01JF3Q8V7Y5K2M9N4P6R8T0W2W"}),
        refused("rate_limited"),
    );
    c("executor busy", text(&base), None, n.clone(), json!({"executor_busy": true}), refused("busy"));
    c(
        "idem duplicate beats busy",
        text(&base),
        None,
        n.clone(),
        json!({"executor_busy": true, "idem_earlier": "01JF3Q8V7Y5K2M9N4P6R8T0W2W"}),
        refused("duplicate_of:01JF3Q8V7Y5K2M9N4P6R8T0W2W"),
    );
    let wu = text(&req_payload(&[
        ("verb", json!("warmup-set")),
        ("args", base_args("warmup-set")),
        ("exec_deadline_ms", json!(1765390025000u64)),
    ]));
    c(
        "warmup-set while the executor is busy (Pi-only: queued)",
        wu.clone(),
        None,
        n.clone(),
        json!({"executor_busy": true}),
        json!({"result": "accept", "tier": 0, "pi_only": true}),
    );
    c(
        "warmup-set with the schedule-store queue full",
        wu.clone(),
        None,
        n.clone(),
        json!({"store_queue_full": true}),
        refused("busy"),
    );
    c(
        "warmup-set with schedules not allowed",
        wu,
        None,
        json!({"allow": ["comfort"]}),
        n.clone(),
        refused("group_off"),
    );
    let edit_off = text(&req_payload(&[
        ("verb", json!("sched-edit")),
        ("tier", json!(1)),
        ("exec_deadline_ms", json!(1765390075000u64)),
        (
            "args",
            json!({"base_version": 412, "item": "bh-1765380000", "type": "battery_heat", "days": 127, "start": 1380, "one_time": false, "enabled": false}),
        ),
    ]));
    c(
        "sched-edit disabling a bh- item (T1, Pi-only)",
        edit_off,
        None,
        n.clone(),
        n.clone(),
        json!({"result": "accept", "tier": 1, "pi_only": true}),
    );
    let rot = text(&req_payload(&[
        ("verb", json!("rotate-key")),
        ("args", base_args("rotate-key")),
        ("tier", json!(2)),
        ("actor", json!("u-000000000000")),
        ("exec_deadline_ms", json!(1765390060000u64)),
    ]));
    c(
        "rotate-key (T2), switch on, no cc",
        rot.clone(),
        None,
        json!({"car_code_switch": true}),
        n.clone(),
        refused("car_code_needed"),
    );
    let rot2 = rot.clone();
    c("rotate-key (T2), switch off", rot, None, n.clone(), n.clone(), accept(2));
    let rot_same = text(&req_payload(&[
        ("verb", json!("rotate-key")),
        ("args", json!({"new_pub": keys::key_text(keys::Side::Sm, &pub_of("sm")), "new_kid": kid_of("sm")})),
        ("tier", json!(2)),
        ("actor", json!("u-000000000000")),
        ("exec_deadline_ms", json!(1765390060000u64)),
    ]));
    c("rotate-key to the pinned key (the Pi answers done/already)", rot_same, None, n.clone(), n.clone(), accept(2));
    // I.3 order of the bad-field checks (D.2): clock, then issued_ms, then the deadline, then the rest
    c(
        "exec_deadline_ms missing",
        p(&[("exec_deadline_ms", n.clone())]),
        None,
        n.clone(),
        n.clone(),
        refused("bad_args"),
    );
    c(
        "clock not synced and issued_ms missing",
        p(&[("issued_ms", n.clone())]),
        None,
        json!({"clock_synced": false}),
        n.clone(),
        refused("clock_unsynced"),
    );
    let expired = json!({"result": "final", "status": "expired", "code": "expired", "persist_seq": true});
    c(
        "deadline passed and args missing",
        p(&[("args", n.clone())]),
        None,
        json!({"now_ms": 1765390040001u64}),
        n.clone(),
        expired.clone(),
    );
    c(
        "deadline passed and verb missing",
        p(&[("verb", n.clone())]),
        None,
        json!({"now_ms": 1765390040001u64}),
        n.clone(),
        expired,
    );
    // I.3 step 16: ping, cancel, log-sync and log-push-now pass the master switch; rotate-key does not
    let sys = |verb: &str, args: Value| {
        text(&req_payload(&[
            ("verb", json!(verb)),
            ("args", args),
            ("actor", json!("sys")),
            ("idem", Value::Null),
            ("exec_deadline_ms", json!(1765390025000u64)),
        ]))
    };
    let off = json!({"control_on": false});
    c("ping with the master switch off", sys("ping", json!({})), None, off.clone(), n.clone(), accept(0));
    c(
        "cancel all with the master switch off",
        sys("cancel", json!({"all": true})),
        None,
        off.clone(),
        n.clone(),
        accept(0),
    );
    c(
        "log-sync with the master switch off",
        sys("log-sync", json!({"from_n": 1})),
        None,
        off.clone(),
        n.clone(),
        accept(0),
    );
    let push = sys("log-push-now", json!({}));
    c("log-push-now with the master switch off", push.clone(), None, off.clone(), n.clone(), accept(0));
    let busy = json!({"executor_busy": true});
    c("log-push-now while the executor is busy", push.clone(), None, n.clone(), busy, accept(0));
    let unsynced = json!({"clock_synced": false});
    c("log-push-now with the clock not synced", push, None, unsynced, n.clone(), refused("clock_unsynced"));
    c("rotate-key with the master switch off", rot2.clone(), None, off.clone(), n.clone(), refused("control_off"));
    // I.3 step 14a: the actor fits the verb
    c(
        "set-charge-limit with actor sys",
        p(&[("actor", json!("sys")), ("idem", n.clone())]),
        None,
        n.clone(),
        n.clone(),
        refused("bad_args"),
    );
    let ping_u = text(&req_payload(&[
        ("verb", json!("ping")),
        ("args", json!({})),
        ("exec_deadline_ms", json!(1765390025000u64)),
    ]));
    c("ping with a u- actor and an idem", ping_u, None, n.clone(), n.clone(), refused("bad_args"));
    let push_u = text(&req_payload(&[
        ("verb", json!("log-push-now")),
        ("args", json!({})),
        ("exec_deadline_ms", json!(1765390025000u64)),
    ]));
    c("log-push-now with a u- actor and an idem", push_u, None, n.clone(), n.clone(), refused("bad_args"));
    c(
        "unlock (T2) with a sched- actor",
        unlock(&[("actor", json!("sched-12"))]),
        None,
        n.clone(),
        n.clone(),
        refused("bad_args"),
    );
    let del_sched = text(&req_payload(&[
        ("verb", json!("sched-delete")),
        ("args", json!({"base_version": 412, "item": "ch-1765300000"})),
        ("tier", json!(1)),
        ("actor", json!("sched-12")),
        ("exec_deadline_ms", json!(1765390075000u64)),
    ]));
    c("sched-delete with a sched- actor", del_sched, None, n.clone(), n.clone(), refused("bad_args"));
    let rot_sys = text(&req_payload(&[
        ("verb", json!("rotate-key")),
        ("args", base_args("rotate-key")),
        ("tier", json!(2)),
        ("actor", json!("sched-12")),
        ("exec_deadline_ms", json!(1765390060000u64)),
    ]));
    c("rotate-key with a sched- actor", rot_sys, None, n.clone(), n.clone(), refused("bad_args"));
    // I.4: a limit the owner set refuses no lock, no stop and nothing the server sends by itself
    let none = json!({"caps_ok": false});
    for (verb, args) in [
        ("cancel", json!({"all": true})),
        ("ping", json!({})),
        ("log-sync", base_args("log-sync")),
        ("log-push-now", json!({})),
    ] {
        c(&format!("{verb} with the limits reached"), sys(verb, args), None, n.clone(), none.clone(), accept(0));
    }
    for (verb, args, tier, t) in [
        ("lock", json!({}), accept(0), 0),
        ("trunk-stop", json!({}), accept(0), 0),
        ("tonneau", json!({"action": "stop"}), accept(0), 0),
        ("warmup-test-stop", json!({}), accept(0), 0),
        ("tonneau", json!({"action": "close"}), refused("rate_limited"), 1),
    ] {
        let until = json!(1765390025000u64);
        let env = p(&[("verb", json!(verb)), ("args", args.clone()), ("tier", json!(t)), ("exec_deadline_ms", until)]);
        let what = args.get("action").and_then(Value::as_str).map(|a| format!(" {a}")).unwrap_or_default();
        c(&format!("{verb}{what} with the limits reached"), env, None, n.clone(), none.clone(), tier);
    }
    // B.5: a verified code is used up at once, even when a later step refuses
    c(
        "a good car code, then the caps refuse (the step stays used)",
        unlock(&[("cc", cc.clone())]),
        None,
        json!({"car_code_switch": true}),
        json!({"caps_ok": false}),
        refused("rate_limited"),
    );
    // E.3: key-temporary has a 90 s window (time for the key card tap)
    let ktemp = |deadline: u64| {
        text(&req_payload(&[
            ("verb", json!("key-temporary")),
            ("args", base_args("key-temporary")),
            ("tier", json!(2)),
            ("exec_deadline_ms", json!(deadline)),
        ]))
    };
    c("key-temporary with a 90 s window", ktemp(1765390090000), None, n.clone(), n.clone(), accept(2));
    c("key-temporary with a 91 s window", ktemp(1765390091000), None, n.clone(), n.clone(), refused("bad_args"));
    c(
        "nearby-chargers (reserved in v1.2)",
        p(&[("verb", json!("nearby-chargers")), ("args", json!({"count": 5, "radius_km": 50}))]),
        None,
        n.clone(),
        n.clone(),
        refused("unknown_verb"),
    );
    f
}

/// Two files of a made-up Pi and their gzip streams. The streams are written down, not packed here: another version
/// of a compressor may give other bytes for the same text.
const PI_LOG: &str = "2026-12-19T18:29:04-06:00 Archiving 3 clips\n\
    2026-12-19T18:29:31-06:00 Wi-Fi \"Example Net\" dropped (192.0.2.17)\n\
    2026-12-19T18:30:02-06:00 Archive done\n";
const PI_LOG_GZ: &str = "1f8b080000000000020333323032d33534d235b40c31b4b032b2b43230d13530b3323050702c4acec82ccbcc4b57305648\
    cec92c28e63242576b6c08551b9ea9eb96a9a0e45a91985b9093aae0975aa2a49052945f50909aa2a0616869a467a067a46768ae896684b18\
    19581118a75a90a29f979a95c00cb3e236c96000000";
const PI_STATE: &str = r#"{"ok":true,"used_pct":41,"checked":"2026-12-19T18:30:00-06:00"}"#;
const PI_STATE_GZ: &str = "1f8b0800000000000203ab56cacf56b22a292a4dd5512a2d4e4d892f482e51b23231d4514ace484dce4e4d51b2523232\
    3032d33534d235b40c31b4b03236b03230d0353003924ab5004a7e05d83f000000";

/// What the parts of the `files_answers` cases are made of: over and over, counted from the start of the generation.
const PI_FILL: &str = "2026-12-19T18:29:04-06:00 one more line\n";

/// The CRC-32 a gzip stream ends with.
fn crc32(bytes: &[u8]) -> u32 {
    let mut c = !0u32;
    for b in bytes {
        c ^= u32::from(*b);
        for _ in 0..8 {
            c = if c & 1 == 1 { (c >> 1) ^ 0xedb8_8320 } else { c >> 1 };
        }
    }
    !c
}

/// A written-down gzip stream is the one of `text`: it ends with the text's CRC-32 and length.
fn gz_of(text: &str, hex: &str) -> usize {
    let gz = enc::hex_decode(hex).unwrap();
    assert!(gz.starts_with(&[0x1f, 0x8b, 8]) && gz.len() > 18);
    let mut end = crc32(text.as_bytes()).to_le_bytes().to_vec();
    end.extend_from_slice(&(text.len() as u32).to_le_bytes());
    assert!(gz.ends_with(&end), "not the stream of {text:?}");
    gz.len()
}

fn log_part(extra: &[(&str, Value)]) -> Value {
    let mut p = json!({"name": "archiveloop.log", "kind": "log", "gen": 3, "boot": "0f".repeat(16), "from": 0,
        "to": PI_LOG.len(), "sha256": sha256_hex(PI_LOG.as_bytes()), "packed": gz_of(PI_LOG, PI_LOG_GZ)});
    for (k, x) in extra {
        p = with(&p, k, x.clone());
    }
    p
}

fn state_part(extra: &[(&str, Value)]) -> Value {
    let mut p = json!({"name": "storage_health.json", "kind": "state", "gen": 12, "boot": "0f".repeat(16), "from": 0,
        "to": PI_STATE.len(), "sha256": sha256_hex(PI_STATE.as_bytes()), "packed": gz_of(PI_STATE, PI_STATE_GZ)});
    for (k, x) in extra {
        p = with(&p, k, x.clone());
    }
    p
}

/// The payload of an upload of both files. A `null` in `extra` takes the key out.
fn files_payload(extra: &[(&str, Value)]) -> Value {
    let mut v = json!({"v": 1, "car": "c1", "sm_kid": kid_of("sm"), "n": 42, "at_ms": 1_797_726_610_000u64,
        "synced": true, "boot": "0f".repeat(16), "tz_min": -360, "more": false,
        "files": [log_part(&[]), state_part(&[])]});
    for (k, x) in extra {
        v = with(&v, k, x.clone());
    }
    v
}

fn pi_logs_file() -> File {
    let mut f = File::new(
        "pi-logs.json",
        "docs/sentry-usb-logs.md 2 to 5",
        "The uploads of the Sentry USB's logs. files_seal: the signed bytes and the envelope line of a payload \
         (t is files). files_kid: the kid of an envelope line before anything is verified, null when the line is no \
         envelope of this type. files_open: what Sentry Mate makes of an envelope line, with the pinned key and the \
         car and sm_kid of each pairing that has it: ok, or the code of the HTTP answer (bad_upload, not_paired, \
         too_large); detail is informative. files_payload: the same for a payload, sealed with the Pi's key and \
         opened with it. files_name: the rule of a file's name. files_body: a whole request body: the envelope, a \
         line feed, the packed parts. files_answers: what a Sentry Mate that has had nothing from this Pi key answers \
         to uploads one after the other. The bytes of a part are fixtures.fill over and over, from byte from up to \
         byte to; bad says that its sha256 is not that of its bytes.",
    );
    f.contract = pilogs::CONTRACT;
    f.fixtures = json!({"keys": keys_fixture(), "unpacked": [PI_LOG, PI_STATE], "packed": [PI_LOG_GZ, PI_STATE_GZ],
                        "fill": PI_FILL});

    // the envelope
    let payload = text(&files_payload(&[]));
    f.case("seal", "files_seal", json!({"signer": "pi", "payload": {"text": payload}}), Value::Null);
    let pi = key("pi");
    let line = pilogs::seal(&pi, payload.as_bytes());
    let o = envelope::read_outer(&line).ok().unwrap();
    let line = String::from_utf8(line).unwrap();
    let detail = |d: &str| json!({"result": "bad_upload", "detail": d});
    let retyped = |kind: Kind| {
        let sig = b64url(&envelope::sign(kind, &pi, payload.as_bytes()));
        String::from_utf8(envelope::outer("files", &o.kid, &o.p, &sig)).unwrap()
    };
    let outer = |t: &str, kid: &str, p: &str, sig: &str| String::from_utf8(envelope::outer(t, kid, p, sig)).unwrap();
    let mut flipped = enc::b64url_decode(&o.sig).unwrap();
    flipped[40] ^= 1;
    let forged = key("sm2").sign(&pilogs::signed_message(payload.as_bytes())).to_bytes();
    let at_cap = format!("{{{}{}", " ".repeat(pilogs::MAX_ENVELOPE - line.len()), &line[1..]);
    assert_eq!(at_cap.len(), pilogs::MAX_ENVELOPE);
    let status = String::from_utf8(envelope::seal(Kind::Status, &pi, text(&status_payload(&[])).as_bytes())).unwrap();
    let sealed = |p: &[u8]| String::from_utf8(pilogs::seal(&pi, p)).unwrap();
    let edited = payload.replacen("\"n\":42", "\"n\":43", 1);
    assert_ne!(edited, payload);
    let other_car = |k: &str, v: Value| sealed(text(&files_payload(&[("car", json!("c2")), (k, v)])).as_bytes());
    let huge = log_part(&[("to", json!(pilogs::MAX_PART + 1))]);
    let lines: Vec<(&str, String, Value)> = vec![
        ("a good one", line.clone(), ok()),
        ("with spaces inside, at the size cap (65536 bytes)", at_cap.clone(), ok()),
        ("one byte over the size cap", format!("{{ {}", &at_cap[1..]), detail("too_long")),
        (
            "its keys in another order",
            format!(r#"{{"sig":"{}","p":"{}","kid":"{}","t":"files","v":1}}"#, o.sig, o.p, o.kid),
            ok(),
        ),
        ("a line feed inside", format!("{{\n{}", &line[1..]), detail("line_feed")),
        ("not JSON", "archiveloop".into(), detail("json")),
        ("an empty line", String::new(), detail("json")),
        ("an extra outer key", format!(r#"{{"x":1,{}"#, &line[1..]), detail("keys")),
        ("a duplicate outer key", format!(r#"{{"v":1,{}"#, &line[1..]), detail("json")),
        ("no sig", format!(r#"{{"v":1,"t":"files","kid":"{}","p":"{}"}}"#, o.kid, o.p), detail("keys")),
        ("outer v 2", line.replacen("\"v\":1", "\"v\":2", 1), detail("v")),
        ("a kid that is a number", line.replacen(&format!("\"{}\"", o.kid), "7", 1), detail("type")),
        ("a status of the Pi", status, detail("t")),
        ("an upper-case kid", outer("files", &o.kid.to_uppercase(), &o.p, &o.sig), detail("kid")),
        ("p with padding", outer("files", &o.kid, &format!("{}=", o.p), &o.sig), detail("p")),
        ("sig of 63 bytes", outer("files", &o.kid, &o.p, &b64url(&flipped[..63])), detail("sig")),
        ("another kid", outer("files", &kid_of("sm2"), &o.p, &o.sig), res("not_paired")),
        (
            "signed by another key, with its own kid",
            String::from_utf8(pilogs::seal(&key("sm2"), payload.as_bytes())).unwrap(),
            res("not_paired"),
        ),
        ("another key under the Pi's kid", outer("files", &o.kid, &o.p, &b64url(&forged)), res("not_paired")),
        ("one bit of the signature flipped", outer("files", &o.kid, &o.p, &b64url(&flipped)), res("not_paired")),
        ("the payload changed", outer("files", &o.kid, &b64url(edited.as_bytes()), &o.sig), res("not_paired")),
        ("signed as a status", retyped(Kind::Status), res("not_paired")),
        ("signed as a log", retyped(Kind::Log), res("not_paired")),
        (
            "a bad payload with a bad signature: the signature answers",
            outer("files", &o.kid, &b64url(b"{}"), &o.sig),
            res("not_paired"),
        ),
        ("for another car", sealed(text(&files_payload(&[("car", json!("c2"))])).as_bytes()), res("not_paired")),
        (
            "for another Sentry Mate",
            sealed(text(&files_payload(&[("sm_kid", json!(kid_of("sm2")))])).as_bytes()),
            res("not_paired"),
        ),
        ("a bad payload for another car: the payload answers", other_car("n", json!(0)), detail("n")),
        ("a size for another car: the size answers", other_car("files", json!([huge])), res("too_large")),
        ("a payload with a BOM", sealed(format!("\u{feff}{payload}").as_bytes()), detail("bom")),
        ("a payload that is not UTF-8", sealed(b"{\"v\":1,\"x\":\"\xff\"}"), detail("bad_utf8")),
    ];
    for (name, line, want) in lines {
        let pairings = json!([{"car": "c1", "sm_kid": kid_of("sm")}]);
        let input = json!({"pinned": "pi", "pairings": pairings, "envelope": {"text": line}});
        f.case(&format!("open: {name}"), "files_open", input, want);
        if ["a good one", "not JSON", "a status of the Pi", "another kid", "an upper-case kid"].contains(&name) {
            f.case(&format!("the kid of: {name}"), "files_kid", json!({"envelope": {"text": line}}), Value::Null);
        }
    }

    // one Pi key pinned for two cars, paired with different keys of Sentry Mate
    for (car, sm, want) in [("c1", "sm", ok()), ("c2", "sm2", ok()), ("c2", "sm", res("not_paired"))] {
        let up = files_payload(&[("car", json!(car)), ("sm_kid", json!(kid_of(sm)))]);
        let pairings = json!([{"car": "c1", "sm_kid": kid_of("sm")}, {"car": "c2", "sm_kid": kid_of("sm2")}]);
        let line = sealed(text(&up).as_bytes());
        let input = json!({"pinned": "pi", "pairings": pairings, "envelope": {"text": line}});
        f.case(&format!("open: a Pi of two cars, for {car} with the kid of {sm}"), "files_open", input, want);
    }

    // the payload
    let p = |f: &mut File, name: &str, v: &Value, want: Value| {
        f.case(&format!("payload: {name}"), "files_payload", json!({"payload": text(v)}), want);
    };
    let max = carlink::json::MAX_INT;
    for (k, good, bad) in [
        ("v", vec![], vec![json!(0), json!(2), json!("1")]),
        ("car", vec![json!("c12")], vec![json!(""), json!("c0"), json!("C1"), json!("../c1"), json!(1)]),
        ("sm_kid", vec![], vec![json!("0011"), json!("00112233445566AA"), json!(7)]),
        ("n", vec![json!(1), json!(max)], vec![json!(0), json!(-1), json!("42")]),
        ("at_ms", vec![json!(0)], vec![json!(-1), json!("now")]),
        ("synced", vec![json!(false)], vec![json!(1)]),
        (
            "boot",
            vec![],
            vec![json!("0f"), json!("0F".repeat(16)), json!("0f0f0f0f-0f0f-0f0f-0f0f-0f0f0f0f0f0f"), json!(1)],
        ),
        ("tz_min", vec![json!(-1440), json!(0), json!(1440)], vec![json!(-1441), json!(1441), json!("-0600")]),
        ("more", vec![json!(true)], vec![json!("no")]),
        ("files", vec![], vec![json!([]), json!({}), json!([1])]),
    ] {
        for v in good {
            p(&mut f, &format!("{k} {v}"), &files_payload(&[(k, v)]), ok());
        }
        for v in bad {
            p(&mut f, &format!("{k} {v}"), &files_payload(&[(k, v)]), detail(k));
        }
        p(&mut f, &format!("no {k}"), &files_payload(&[(k, Value::Null)]), detail(k));
    }
    p(&mut f, "an unknown key is ignored", &files_payload(&[("later", json!({"a": 1}))]), ok());
    let raw = |f: &mut File, name: &str, t: String, want: Value| {
        f.case(&format!("payload: {name}"), "files_payload", json!({"payload": t}), want);
    };
    let null_synced = payload.replacen("\"synced\":true", "\"synced\":null", 1);
    raw(&mut f, "a field that is null is missing", null_synced, detail("synced"));
    raw(&mut f, "a key twice", format!(r#"{{"v":1,{}"#, &payload[1..]), detail("duplicate_key"));
    raw(&mut f, "n 42.0", payload.replacen("\"n\":42", "\"n\":42.0", 1), detail("bad_number"));
    raw(&mut f, "a list at the top", "[]".into(), detail("not_object"));

    // its parts
    let one = |part: Value| files_payload(&[("files", json!([part]))]);
    for (k, good, bad) in [
        ("name", vec![json!("a"), json!("later-file.txt")], vec![json!("../etc"), json!("A.log"), json!(1)]),
        ("kind", vec![], vec![json!("Log"), json!("text"), json!(1)]),
        ("gen", vec![json!(1), json!(max)], vec![json!(0), json!(-1), json!("3")]),
        ("boot", vec![json!("ab".repeat(16))], vec![json!(""), json!("AB".repeat(16)), json!(0)]),
        ("from", vec![json!(149)], vec![json!(-1), json!("0")]),
        ("to", vec![json!(1)], vec![json!(0), json!(-1), json!("150")]),
        ("lost", vec![json!(true), json!(false)], vec![json!(1), json!("true")]),
        ("sha256", vec![], vec![json!("ab"), json!("AB".repeat(32)), json!("")]),
        ("packed", vec![json!(1)], vec![json!(0), json!(-1), json!("127")]),
    ] {
        for v in good {
            p(&mut f, &format!("part: {k} {v}"), &one(log_part(&[(k, v)])), ok());
        }
        let d = format!("files.{k}");
        for v in bad {
            p(&mut f, &format!("part: {k} {v}"), &one(log_part(&[(k, v)])), detail(&d));
        }
        let want = if ["boot", "lost"].contains(&k) { ok() } else { detail(&d) };
        p(&mut f, &format!("part: no {k}"), &one(log_part(&[(k, Value::Null)])), want);
    }
    let boot = format!("\"{}\"", "cd".repeat(16));
    let unknown_boot = text(&one(log_part(&[("boot", json!("cd".repeat(16)))]))).replacen(&boot, "null", 1);
    raw(&mut f, "part: boot null (the Pi can't tell)", unknown_boot, ok());
    p(&mut f, "part: from = to", &one(log_part(&[("from", json!(150))])), detail("files.to"));
    p(&mut f, "part: an unknown key is ignored", &one(log_part(&[("later", json!(1))])), ok());
    p(&mut f, "part: a state file from 1", &one(state_part(&[("from", json!(1))])), detail("files.from"));
    p(&mut f, "part: a state file with lost", &one(state_part(&[("lost", json!(true))])), detail("files.lost"));
    p(&mut f, "part: a state file with lost false", &one(state_part(&[("lost", json!(false))])), ok());
    let files = |parts: Value| files_payload(&[("files", parts)]);
    let twice = files(json!([state_part(&[]), log_part(&[]), state_part(&[])]));
    p(&mut f, "a version of a state file twice", &twice, detail("files.gen"));
    let versions = files(json!([state_part(&[]), state_part(&[("gen", json!(13))])]));
    p(&mut f, "two versions of a state file", &versions, ok());

    // sizes
    let of = |n: usize, to: usize| {
        let part = |i: usize| log_part(&[("from", json!(i * to)), ("to", json!((i + 1) * to))]);
        files_payload(&[("files", json!((0..n).map(part).collect::<Vec<_>>()))])
    };
    p(&mut f, "64 parts", &of(pilogs::MAX_PARTS, 1), ok());
    p(&mut f, "65 parts", &of(pilogs::MAX_PARTS + 1, 1), detail("files"));
    p(&mut f, "a part of 1 MiB", &of(1, pilogs::MAX_PART), ok());
    p(&mut f, "a part of 1 MiB and a byte", &of(1, pilogs::MAX_PART + 1), res("too_large"));
    p(&mut f, "16 MiB in all", &of(16, pilogs::MAX_PART), ok());
    let mut more = of(16, pilogs::MAX_PART);
    more["files"].as_array_mut().unwrap().push(state_part(&[("to", json!(1))]));
    p(&mut f, "16 MiB and a byte in all", &more, res("too_large"));
    let big = state_part(&[("to", json!(pilogs::MAX_PART + 1))]);
    p(&mut f, "a state file of 1 MiB and a byte", &one(big), res("too_large"));
    p(&mut f, "2 MB packed", &one(log_part(&[("packed", json!(2_000_000))])), ok());
    p(&mut f, "2 MiB packed, and the envelope", &one(log_part(&[("packed", json!(2_097_152))])), res("too_large"));

    // names
    let (long, longer) = ("a".repeat(64), "a".repeat(65));
    for (name, good) in [
        ("archiveloop.log", true),
        ("sentryusb-ble_1.json", true),
        ("0", true),
        (long.as_str(), true),
        ("a.", true),
        (longer.as_str(), false),
        ("", false),
        (".hidden", false),
        ("-a", false),
        ("_a", false),
        ("Kernel.log", false),
        ("a..b", false),
        ("a/b", false),
        ("a\\b", false),
        ("a b", false),
        ("a\n", false),
        ("caf\u{e9}.log", false),
    ] {
        f.case(&format!("name {name:?}"), "files_name", json!({"text": name}), json!({"ok": good}));
    }

    // a whole request
    f.case(
        "the body of an upload of two files",
        "files_body",
        json!({"signer": "pi", "payload": {"text": payload}, "packed": [PI_LOG_GZ, PI_STATE_GZ]}),
        json!({"body_len": line_len(&payload) + 1 + gz_of(PI_LOG, PI_LOG_GZ) + gz_of(PI_STATE, PI_STATE_GZ)}),
    );
    pi_logs_answers(&mut f);
    f
}

fn line_len(payload: &str) -> usize {
    pilogs::seal(&key("pi"), payload.as_bytes()).len()
}

/// Sections 3 to 5: the answers to uploads one after the other. Only uploads that a real store can be given as well,
/// and that are answered `200` or `409`: what the list alone decides is in the cases above.
fn pi_logs_answers(f: &mut File) {
    let part = |gen_no: u64, from: u64, to: u64| json!({"name": "kernel.log", "kind": "log", "gen": gen_no, "from": from, "to": to});
    let lost = |p: Value| with(&p, "lost", json!(true));
    let bad = |p: Value| with(&p, "bad", json!(true));
    let named = |p: Value, name: &str| with(&p, "name", json!(name));
    let journal = |p: Value| named(p, "journal.log");
    let health = |p: Value| named(p, "storage_health.json");
    let state = |gen_no: u64, to: u64| health(with(&part(gen_no, 0, to), "kind", json!("state")));
    let up = |n: u64, files: Vec<Value>| json!({"n": n, "files": files});
    let said = |n: u64, files: Vec<Value>| json!({"status": 200, "n": n, "files": files});
    let ans = |gen_no: u64, confirmed: u64, code: &str| json!({"name": "kernel.log", "gen": gen_no, "confirmed": confirmed, "code": code});
    let old = |n: u64, gens: Value| json!({"status": 409, "code": "old_upload", "last_n": n, "gens": gens});
    let old_gen = |gen_no: u64, newest: u64| with(&ans(gen_no, 0, "old_gen"), "newest_gen", json!(newest));
    let first = || up(1, vec![part(1, 0, 100)]);
    let first_ok = || said(1, vec![ans(1, 100, "ok")]);
    // each generation from one to another, ten bytes long
    let gens = |from: u64, to: u64| (from..=to).map(|g| part(g, 0, 10)).collect::<Vec<_>>();
    let gens_ok = |from: u64, to: u64| (from..=to).map(|g| ans(g, 10, "ok")).collect::<Vec<_>>();
    let mut case = |name: &str, uploads: Vec<Value>, answers: Vec<Value>| {
        assert_eq!(uploads.len(), answers.len(), "{name}");
        f.case(&format!("answers: {name}"), "files_answers", json!({"uploads": uploads}), json!({"answers": answers}));
    };

    // how far a generation is confirmed
    case("the first bytes", vec![first()], vec![first_ok()]);
    case(
        "the next bytes",
        vec![first(), up(2, vec![part(1, 100, 250)])],
        vec![first_ok(), said(2, vec![ans(1, 250, "ok")])],
    );
    case(
        "two parts of one generation: both tell the mark after the whole upload",
        vec![up(1, vec![part(1, 0, 100), part(1, 100, 250)])],
        vec![said(1, vec![ans(1, 250, "ok"), ans(1, 250, "ok")])],
    );
    case(
        "the same again in a new upload: duplicate",
        vec![first(), up(2, vec![part(1, 0, 100)])],
        vec![first_ok(), said(2, vec![ans(1, 100, "duplicate")])],
    );
    case(
        "fewer bytes than are held: duplicate, the mark stays",
        vec![first(), up(2, vec![part(1, 20, 60)])],
        vec![first_ok(), said(2, vec![ans(1, 100, "duplicate")])],
    );
    case(
        "an overlap: only the new bytes are stored",
        vec![first(), up(2, vec![part(1, 40, 160)])],
        vec![first_ok(), said(2, vec![ans(1, 160, "ok")])],
    );
    case(
        "a gap: nothing is stored",
        vec![first(), up(2, vec![part(1, 101, 200)]), up(3, vec![part(1, 100, 200)])],
        vec![first_ok(), said(2, vec![ans(1, 100, "gap")]), said(3, vec![ans(1, 200, "ok")])],
    );
    case(
        "a gap at the start of a generation",
        vec![up(1, vec![part(4, 10, 20)])],
        vec![said(1, vec![ans(4, 0, "gap")])],
    );
    case(
        "files have marks of their own",
        vec![up(1, vec![part(1, 0, 100), journal(part(1, 100, 200))])],
        vec![said(1, vec![ans(1, 100, "ok"), journal(ans(1, 0, "gap"))])],
    );

    // lost
    case(
        "lost closes the hole before it: confirmed is its end",
        vec![first(), up(2, vec![lost(part(1, 300, 400))]), up(3, vec![part(1, 400, 410)])],
        vec![first_ok(), said(2, vec![ans(1, 400, "ok")]), said(3, vec![ans(1, 410, "ok")])],
    );
    case(
        "what was in the hole comes after all: duplicate",
        vec![first(), up(2, vec![lost(part(1, 300, 400))]), up(3, vec![part(1, 100, 300)])],
        vec![first_ok(), said(2, vec![ans(1, 400, "ok")]), said(3, vec![ans(1, 400, "duplicate")])],
    );
    case(
        "a gap, then the same bytes with lost",
        vec![first(), up(2, vec![part(1, 300, 400)]), up(3, vec![lost(part(1, 300, 400))])],
        vec![first_ok(), said(2, vec![ans(1, 100, "gap")]), said(3, vec![ans(1, 400, "ok")])],
    );
    case(
        "lost between two parts of one upload",
        vec![up(1, vec![part(1, 0, 100), lost(part(1, 300, 400)), part(1, 400, 450)])],
        vec![said(1, vec![ans(1, 450, "ok"), ans(1, 450, "ok"), ans(1, 450, "ok")])],
    );
    case(
        "lost at the start of a generation",
        vec![up(1, vec![lost(part(1, 4096, 5000))])],
        vec![said(1, vec![ans(1, 5000, "ok")])],
    );
    case(
        "lost, but held already: duplicate",
        vec![first(), up(2, vec![lost(part(1, 50, 90)), lost(part(1, 0, 100))])],
        vec![first_ok(), said(2, vec![ans(1, 100, "duplicate"), ans(1, 100, "duplicate")])],
    );
    case(
        "lost right at the mark, then below it: as without",
        vec![first(), up(2, vec![lost(part(1, 100, 150))]), up(3, vec![lost(part(1, 0, 170))])],
        vec![first_ok(), said(2, vec![ans(1, 150, "ok")]), said(3, vec![ans(1, 170, "ok")])],
    );
    case(
        "lost with from 0: the end of the generation before is gone, and its mark stays",
        vec![first(), up(2, vec![lost(part(2, 0, 50))]), up(3, vec![part(1, 0, 100)])],
        vec![first_ok(), said(2, vec![ans(2, 50, "ok")]), said(3, vec![ans(1, 100, "duplicate")])],
    );
    case(
        "lost, but a bad part: the mark stays",
        vec![first(), up(2, vec![bad(lost(part(1, 300, 400)))])],
        vec![first_ok(), said(2, vec![ans(1, 100, "bad_part")])],
    );

    // bad parts
    case(
        "a bad part, and the same bytes again",
        vec![up(1, vec![bad(part(1, 0, 100))]), up(2, vec![part(1, 0, 100)])],
        vec![said(1, vec![ans(1, 0, "bad_part")]), said(2, vec![ans(1, 100, "ok")])],
    );
    case(
        "a bad part, and the one behind it has a gap",
        vec![up(1, vec![bad(part(1, 0, 100)), part(1, 100, 200)])],
        vec![said(1, vec![ans(1, 0, "bad_part"), ans(1, 0, "gap")])],
    );
    case(
        "a bad part, and the other files are still dealt with",
        vec![up(1, vec![bad(part(1, 0, 100)), journal(part(1, 0, 100)), state(1, 60)])],
        vec![said(1, vec![ans(1, 0, "bad_part"), journal(ans(1, 100, "ok")), health(ans(1, 60, "ok"))])],
    );
    case(
        "a part bad three times, then the next one with lost",
        vec![
            up(1, vec![bad(part(1, 0, 100))]),
            up(2, vec![bad(part(1, 0, 100))]),
            up(3, vec![bad(part(1, 0, 100))]),
            up(4, vec![lost(part(1, 100, 200))]),
        ],
        vec![
            said(1, vec![ans(1, 0, "bad_part")]),
            said(2, vec![ans(1, 0, "bad_part")]),
            said(3, vec![ans(1, 0, "bad_part")]),
            said(4, vec![ans(1, 200, "ok")]),
        ],
    );

    // generations
    case(
        "a newer generation while the one before is not complete",
        vec![first(), up(2, vec![part(2, 0, 10)]), up(3, vec![part(1, 100, 120)])],
        vec![first_ok(), said(2, vec![ans(2, 10, "ok")]), said(3, vec![ans(1, 120, "ok")])],
    );
    case(
        "generations left out",
        vec![first(), up(2, vec![part(5, 0, 10)]), up(3, vec![part(1, 100, 120)])],
        vec![first_ok(), said(2, vec![ans(5, 10, "ok")]), said(3, vec![ans(1, 120, "ok")])],
    );
    case(
        "a lower generation never seen: old_gen, with lost too",
        vec![up(1, vec![part(5, 0, 10)]), up(2, vec![part(4, 0, 10), lost(part(3, 5, 10))])],
        vec![said(1, vec![ans(5, 10, "ok")]), said(2, vec![old_gen(4, 5), old_gen(3, 5)])],
    );
    case(
        "a lower generation never seen, between two that are known: old_gen",
        vec![up(1, vec![part(3, 0, 10), part(5, 0, 10)]), up(2, vec![part(4, 0, 10), part(3, 10, 20)])],
        vec![said(1, vec![ans(3, 10, "ok"), ans(5, 10, "ok")]), said(2, vec![old_gen(4, 5), ans(3, 20, "ok")])],
    );
    case(
        "old_gen, then the same files with numbers above the newest",
        vec![
            up(1, vec![part(5, 0, 10)]),
            up(2, vec![part(1, 0, 30), part(2, 0, 20)]),
            up(3, vec![part(6, 0, 30), part(7, 0, 20)]),
        ],
        vec![
            said(1, vec![ans(5, 10, "ok")]),
            said(2, vec![old_gen(1, 5), old_gen(2, 5)]),
            said(3, vec![ans(6, 30, "ok"), ans(7, 20, "ok")]),
        ],
    );
    case(
        "the marks of the newest 32 generations are kept",
        vec![up(1, gens(1, 32)), up(2, gens(33, 33)), up(3, vec![part(1, 10, 20), part(2, 10, 20)])],
        vec![said(1, gens_ok(1, 32)), said(2, gens_ok(33, 33)), said(3, vec![old_gen(1, 33), ans(2, 20, "ok")])],
    );
    case(
        "33 generations in one upload: each is confirmed, the first is forgotten after it",
        vec![up(1, gens(1, 33)), up(2, gens(1, 2))],
        vec![said(1, gens_ok(1, 33)), said(2, vec![old_gen(1, 33), ans(2, 10, "duplicate")])],
    );

    // state files, and the kind of a name
    case(
        "versions of a state file, one left out, one twice, one too old",
        vec![
            up(1, vec![state(7, 63)]),
            up(2, vec![state(9, 60)]),
            up(3, vec![state(9, 60)]),
            up(4, vec![state(8, 61)]),
        ],
        vec![
            said(1, vec![health(ans(7, 63, "ok"))]),
            said(2, vec![health(ans(9, 60, "ok"))]),
            said(3, vec![health(ans(9, 60, "duplicate"))]),
            said(4, vec![health(old_gen(8, 9))]),
        ],
    );
    case(
        "a state file's part under the name of a log: bad_part",
        vec![first(), up(2, vec![named(state(2, 60), "kernel.log")]), up(3, vec![part(2, 0, 10)])],
        vec![first_ok(), said(2, vec![ans(2, 0, "bad_part")]), said(3, vec![ans(2, 10, "ok")])],
    );
    case(
        "a log's part under the name of a state file: bad_part, in the same upload too",
        vec![up(1, vec![state(1, 60), health(part(2, 0, 10))]), up(2, vec![health(part(1, 60, 70))])],
        vec![
            said(1, vec![health(ans(1, 60, "ok")), health(ans(2, 0, "bad_part"))]),
            said(2, vec![health(ans(1, 60, "bad_part"))]),
        ],
    );
    case(
        "what was not stored gives a name no kind",
        vec![up(1, vec![bad(state(1, 60))]), up(2, vec![health(part(1, 5, 60))]), up(3, vec![state(1, 60)])],
        vec![
            said(1, vec![health(ans(1, 0, "bad_part"))]),
            said(2, vec![health(ans(1, 0, "gap"))]),
            said(3, vec![health(ans(1, 60, "ok"))]),
        ],
    );

    // the number of an upload
    case(
        "the same number again: old_upload, nothing is stored",
        vec![up(7, vec![part(1, 0, 100)]), up(7, vec![part(1, 100, 200)]), up(8, vec![part(1, 100, 150)])],
        vec![said(7, vec![ans(1, 100, "ok")]), old(7, json!({"kernel.log": 1})), said(8, vec![ans(1, 150, "ok")])],
    );
    case(
        "a lower number, and numbers with holes",
        vec![up(7, vec![part(1, 0, 100)]), up(3, vec![part(1, 0, 100)]), up(40, vec![part(1, 100, 101)])],
        vec![said(7, vec![ans(1, 100, "ok")]), old(7, json!({"kernel.log": 1})), said(40, vec![ans(1, 101, "ok")])],
    );
    case(
        "a 200 uses the number up, also when nothing was stored; gens names no file of which nothing was",
        vec![up(5, vec![bad(part(1, 0, 100)), journal(part(2, 5, 10))]), up(5, vec![part(1, 0, 100)])],
        vec![said(5, vec![ans(1, 0, "bad_part"), journal(ans(2, 0, "gap"))]), old(5, json!({}))],
    );
    case(
        "a Pi that lost its marks: n 1, then generations above the newest there were",
        vec![
            up(41, vec![part(3, 0, 100), part(4, 0, 50), journal(part(2, 0, 80)), state(12, 60)]),
            up(1, vec![part(1, 0, 70)]),
            up(42, vec![part(5, 0, 70), journal(part(3, 0, 90)), state(13, 61)]),
            up(42, vec![part(5, 70, 80)]),
        ],
        vec![
            said(41, vec![ans(3, 100, "ok"), ans(4, 50, "ok"), journal(ans(2, 80, "ok")), health(ans(12, 60, "ok"))]),
            old(41, json!({"journal.log": 2, "kernel.log": 4, "storage_health.json": 12})),
            said(42, vec![ans(5, 70, "ok"), journal(ans(3, 90, "ok")), health(ans(13, 61, "ok"))]),
            old(42, json!({"journal.log": 3, "kernel.log": 5, "storage_health.json": 13})),
        ],
    );
}

fn all_files() -> Vec<File> {
    vec![
        fp_file(),
        hash_file(),
        encoding_file(),
        envelope_file(),
        registry_file(),
        park_file(),
        cc_file(),
        sched_file(),
        log_file(),
        checks_file(),
        pi_logs_file(),
    ]
}

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("vectors")
}

#[test]
#[ignore]
fn regenerate() {
    // Only with CARLINK_REGEN=1: the weekly `--include-ignored` run must never rewrite the files while the other
    // tests read them (or hide stale files from `vectors_are_current`).
    if std::env::var("CARLINK_REGEN").as_deref() != Ok("1") {
        return;
    }
    std::fs::create_dir_all(dir()).unwrap();
    for f in all_files() {
        std::fs::write(dir().join(f.name), f.text()).unwrap();
    }
    std::fs::write(dir().join(SUMS), sums_text()).unwrap();
}

const SUMS: &str = "SHA256SUMS";

/// A file of the folder as git stores it (LF), whatever line ends this checkout has.
fn read_lf(name: &str) -> String {
    std::fs::read_to_string(dir().join(name)).unwrap_or_default().replace("\r\n", "\n")
}

/// `SHA256SUMS` (I.8): `sha256sum` lines for `README.md` and the case files, by name, hashed over the LF bytes git
/// stores. Itself and `pi-extra/` are not listed.
fn sums_text() -> String {
    let mut files: Vec<(&str, String)> = all_files().iter().map(|f| (f.name, f.text())).collect();
    files.push(("README.md", read_lf("README.md")));
    files.sort();
    files.iter().map(|(name, text)| format!("{}  {name}\n", enc::hex_lower(&Sha256::digest(text)))).collect()
}

#[test]
fn vectors_are_current() {
    let mut stale = Vec::new();
    for f in all_files() {
        if read_lf(f.name) != f.text() {
            stale.push(f.name);
        }
    }
    if read_lf(SUMS) != sums_text() {
        stale.push(SUMS);
    }
    assert!(
        stale.is_empty(),
        "vectors differ from what the code gives (CARLINK_REGEN=1 cargo test -p carlink -- --ignored regenerate): {stale:?}"
    );
}

#[test]
fn every_vector_passes() {
    let mut count = 0;
    for f in all_files() {
        let text = std::fs::read_to_string(dir().join(f.name)).unwrap();
        let v: Value = serde_json::from_str(&text).unwrap();
        for c in v["cases"].as_array().unwrap() {
            let out = run(c["op"].as_str().unwrap(), &c["in"]);
            assert_eq!(out, c["out"], "{} / {}", f.name, c["name"]);
            count += 1;
        }
    }
    assert!(count > 500, "{count}");
}

/// The T2 rows are exactly those of the E.3 notes.
#[test]
fn the_t2_rows_are_the_listed_ones() {
    let listed = [
        "unlock",
        "remote-start",
        "frunk-open",
        "trunk-open",
        "door-open",
        "tonneau open",
        "windows-vent",
        "sunroof vent",
        "sunroof open",
        "sentry-off",
        "homelink",
        "speed-limit-activate",
        "speed-limit-deactivate",
        "speed-limit-clear-pin",
        "valet-mode",
        "valet-reset-pin",
        "pin-to-drive",
        "pin-to-drive-reset",
        "sw-update-schedule",
        "key-add",
        "key-remove",
        "key-temporary",
        "rotate-key",
    ];
    let mut found = Vec::new();
    for v in registry::VERBS.iter().filter(|v| !v.internal) {
        let cases: Vec<(String, Value)> = match v.name {
            "tonneau" => {
                ["open", "close", "stop"].iter().map(|a| (format!("tonneau {a}"), json!({"action": a}))).collect()
            }
            "sunroof" => {
                ["vent", "open", "close"].iter().map(|a| (format!("sunroof {a}"), json!({"action": a}))).collect()
            }
            _ => vec![(v.name.to_string(), base_args(v.name))],
        };
        for (label, args) in cases {
            let a = args.as_object().cloned().unwrap();
            registry::validate_args(v, &a).unwrap();
            if registry::tier(v, &a) == 2 {
                found.push(label);
            }
        }
    }
    let mut want: Vec<String> = listed.iter().map(|s| s.to_string()).collect();
    want.sort();
    found.sort();
    assert_eq!(found, want);
}

/// Admin-only verbs (E.4) and the groups of E.4.
#[test]
fn admin_only_and_groups() {
    for v in registry::VERBS {
        let want = matches!(v.name, "remote-start" | "pin-to-drive" | "pin-to-drive-reset")
            || matches!(v.group, registry::Group::Software | registry::Group::Admin | registry::Group::System);
        assert_eq!(registry::admin_only_verb(v.name), want, "{}", v.name);
        assert_eq!(v.backend(), "pi");
    }
    for n in registry::BLOCKED.iter().chain(registry::RESERVED) {
        assert!(registry::row(n).is_none(), "{n} is in the registry");
    }
    let s_verbs: Vec<&str> = registry::VERBS.iter().filter(|v| v.s_verb).map(|v| v.name).collect();
    assert_eq!(
        s_verbs,
        ["sched-add", "sched-edit", "sched-delete", "warmup-set", "warmup-test-start", "warmup-test-stop"]
    );
    let internal: Vec<&str> = registry::VERBS.iter().filter(|v| v.internal).map(|v| v.name).collect();
    assert_eq!(internal.len(), 8, "{internal:?}");
}

/// A sealed envelope opens; the same bytes under any other type's tag do not (K.1).
#[test]
fn the_tag_binds_the_type() {
    let pi = key("pi");
    let p = br#"{"v":1}"#;
    for k in Kind::ALL {
        let env = envelope::seal(k, &pi, p);
        let o = envelope::read_outer(&env).ok().unwrap();
        for other in Kind::ALL {
            let re = envelope::outer(other.name(), &o.kid, &o.p, &o.sig);
            let r = envelope::open(other, &re, &kid_of("pi"), &pi.verifying_key());
            assert_eq!(r.is_ok(), other == k, "{k:?} as {other:?}");
        }
    }
}

/// D.3 `est_ms`: 3000 for VCSEC, 5000 for infotainment, none without a BLE send.
#[test]
fn est_ms_per_d3() {
    let none = serde_json::Map::new();
    let est = |verb: &str, args: Value| registry::est_ms(registry::row(verb).unwrap(), &obj(&args));
    assert_eq!(est("wake", json!({})), Some(3000));
    assert_eq!(est("set-charge-limit", json!({"pct": 80})), Some(5000));
    assert_eq!(est("ping", json!({})), None);
    assert_eq!(est("warmup-set", json!({})), None);
    assert_eq!(est("sched-delete", json!({"base_version": 1, "item": "bh-1765380000"})), None);
    assert_eq!(est("sched-delete", json!({"base_version": 1, "item": "ch-1765300000"})), Some(5000));
    for v in registry::VERBS {
        let e = registry::est_ms(v, &none);
        assert!(matches!(e, None | Some(3000) | Some(5000)), "{}", v.name);
        if v.group == registry::Group::Media {
            assert_eq!(e, Some(5000), "{}", v.name);
        }
    }
}

/// The Pi team's extra cases (`vectors/pi-extra/*.json`, I.8): the same file and case format and op names as the
/// normative files. Sentry Mate runs them too; a case whose `out` differs from ours is a question for the spec,
/// never silently matched.
#[test]
fn pi_extra_vectors_pass() {
    let extra = dir().join("pi-extra");
    let rd = std::fs::read_dir(&extra).unwrap();
    let mut paths: Vec<PathBuf> =
        rd.map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|x| x == "json")).collect();
    paths.sort();
    let (mut count, mut differ) = (0, Vec::new());
    for path in paths {
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        for c in v["cases"].as_array().unwrap() {
            let out = run(c["op"].as_str().unwrap(), &c["in"]);
            count += 1;
            if out != c["out"] {
                differ.push(format!("{} / {}: ours {out}, the Pi's {}", path.display(), c["name"], c["out"]));
            }
        }
    }
    println!("{count} pi-extra cases");
    assert!(differ.is_empty(), "{} of {count} differ:\n{}", differ.len(), differ.join("\n"));
    assert!(count >= 1001, "{count}");
}
