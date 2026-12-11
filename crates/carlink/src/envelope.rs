//! The signed envelope of D.1: `{"v":1,"t":…,"kid":…,"p":…,"sig":…}`, Ed25519 over
//! `"sentrymate-cmd/v1/" ‖ t ‖ 0x00 ‖ payload bytes`, checked with `verify_strict`.

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde_json::{Map, Value};

use crate::enc::{b64url, b64url_decode};
use crate::json::{self, JsonError};

/// The message types (`t`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Req,
    Res,
    Status,
    Log,
    Sched,
    Will,
}

impl Kind {
    pub const ALL: [Kind; 6] = [Kind::Req, Kind::Res, Kind::Status, Kind::Log, Kind::Sched, Kind::Will];

    pub fn name(self) -> &'static str {
        match self {
            Kind::Req => "req",
            Kind::Res => "res",
            Kind::Status => "status",
            Kind::Log => "log",
            Kind::Sched => "sched",
            Kind::Will => "will",
        }
    }

    pub fn from_name(t: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.name() == t)
    }

    /// The size cap of the whole MQTT payload (D.1): larger payloads are dropped before parsing.
    pub fn cap(self) -> usize {
        match self {
            Kind::Req => 4 * 1024,
            Kind::Res => 3 * 1024,
            Kind::Status => 6 * 1024,
            Kind::Log => 24 * 1024,
            Kind::Sched => 64 * 1024,
            Kind::Will => 512,
        }
    }

    /// The topic suffix it travels on (`sentrymate-cmd/<car>/<suffix>`).
    pub fn topic(self, car: &str) -> String {
        format!("sentrymate-cmd/{car}/{}", self.name())
    }
}

/// The domain-separation tag: `"sentrymate-cmd/v1/" + t`.
pub fn tag(kind: Kind) -> String {
    format!("sentrymate-cmd/v1/{}", kind.name())
}

/// The exact bytes that are signed: the tag, a 0x00 byte, then the payload bytes.
pub fn signed_message(kind: Kind, payload: &[u8]) -> Vec<u8> {
    let mut m = tag(kind).into_bytes();
    m.push(0);
    m.extend_from_slice(payload);
    m
}

/// The signature of a payload, base64url.
pub fn sign(kind: Kind, key: &SigningKey, payload: &[u8]) -> [u8; 64] {
    key.sign(&signed_message(kind, payload)).to_bytes()
}

/// The envelope for a payload, as this crate writes it: keys in the order v, t, kid, p, sig, no whitespace. (The
/// outer object is not signed; a receiver takes any key order and whitespace.)
pub fn seal(kind: Kind, key: &SigningKey, payload: &[u8]) -> Vec<u8> {
    let kid = crate::keys::kid(&key.verifying_key().to_bytes());
    let sig = sign(kind, key, payload);
    outer(kind.name(), &kid, &b64url(payload), &b64url(&sig))
}

/// The outer JSON for given field texts (also used by the vectors to build refusals).
pub fn outer(t: &str, kid: &str, p: &str, sig: &str) -> Vec<u8> {
    let s = |x: &str| serde_json::to_string(x).unwrap_or_default();
    format!("{{\"v\":1,\"t\":{},\"kid\":{},\"p\":{},\"sig\":{}}}", s(t), s(kid), s(p), s(sig)).into_bytes()
}

/// Why an envelope is dropped. All of these are silent drops on both sides (I.3, G.6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DropReason {
    /// Over the cap of the topic's type.
    TooLarge,
    /// The outer object is not exactly `v`,`t`,`kid`,`p`,`sig` with the right types (or not strict JSON; `p`/`sig`
    /// not strict base64url; `sig` not 64 bytes; `v` not 1).
    BadOuter(&'static str),
    /// `t` is not the type the topic carries.
    WrongType,
    /// `kid` is not the pinned signer's.
    WrongKid,
    /// `verify_strict` failed.
    BadSignature,
    /// The payload bytes are not a strict JSON object (D.1).
    BadPayload(JsonError),
    /// The payload's `v` is not 1.
    BadVersion,
}

impl DropReason {
    pub fn code(&self) -> &'static str {
        match self {
            DropReason::TooLarge => "too_large",
            DropReason::BadOuter(_) => "bad_outer",
            DropReason::WrongType => "wrong_type",
            DropReason::WrongKid => "wrong_kid",
            DropReason::BadSignature => "bad_signature",
            DropReason::BadPayload(_) => "bad_payload",
            DropReason::BadVersion => "bad_version",
        }
    }

    /// The finer reason (the JSON error's code, or which outer rule).
    pub fn detail(&self) -> &'static str {
        match self {
            DropReason::BadOuter(w) => w,
            DropReason::BadPayload(e) => e.code(),
            _ => "",
        }
    }
}

/// An envelope that passed: the verified payload bytes and their strict parse.
#[derive(Clone, Debug)]
pub struct Opened {
    pub payload: Vec<u8>,
    pub value: Map<String, Value>,
}

/// The outer fields, read strictly.
pub struct Outer {
    pub t: String,
    pub kid: String,
    pub p: String,
    pub sig: String,
}

/// Reads the outer object: strict JSON, exactly the five keys once each, `v` the integer 1, the rest strings.
pub fn read_outer(bytes: &[u8]) -> Result<Outer, DropReason> {
    let m = json::parse_object(bytes).map_err(|_| DropReason::BadOuter("json"))?;
    if m.len() != 5 || ["v", "t", "kid", "p", "sig"].iter().any(|k| !m.contains_key(*k)) {
        return Err(DropReason::BadOuter("keys"));
    }
    if m.get("v").and_then(Value::as_i64) != Some(1) {
        return Err(DropReason::BadOuter("v"));
    }
    let s = |k: &str| m.get(k).and_then(Value::as_str).map(str::to_string).ok_or(DropReason::BadOuter("type"));
    Ok(Outer { t: s("t")?, kid: s("kid")?, p: s("p")?, sig: s("sig")? })
}

/// Opens an envelope that arrived on the topic of `expected`, in the I.3 / G.6 order: size, outer object, `t`,
/// `kid`, signature (`verify_strict`), then the strict inner parse and `v == 1`. Nothing of the payload is parsed
/// before the signature passes.
pub fn open(expected: Kind, bytes: &[u8], signer_kid: &str, signer: &VerifyingKey) -> Result<Opened, DropReason> {
    if bytes.len() > expected.cap() {
        return Err(DropReason::TooLarge);
    }
    let o = read_outer(bytes)?;
    if o.t != expected.name() {
        return Err(DropReason::WrongType);
    }
    if o.kid != signer_kid {
        return Err(DropReason::WrongKid);
    }
    let payload = b64url_decode(&o.p).ok_or(DropReason::BadOuter("p"))?;
    let sig = b64url_decode(&o.sig).ok_or(DropReason::BadOuter("sig"))?;
    let sig: [u8; 64] = sig.try_into().map_err(|_| DropReason::BadOuter("sig_length"))?;
    let sig = Signature::from_bytes(&sig);
    signer.verify_strict(&signed_message(expected, &payload), &sig).map_err(|_| DropReason::BadSignature)?;
    let value = json::parse_object(&payload).map_err(DropReason::BadPayload)?;
    if value.get("v").and_then(Value::as_i64) != Some(1) {
        return Err(DropReason::BadVersion);
    }
    Ok(Opened { payload, value })
}

/// The signing key for a 32-byte seed (the test vectors' keys are fixed seeds).
pub fn signing_key(seed: &[u8; 32]) -> SigningKey {
    SigningKey::from_bytes(seed)
}
