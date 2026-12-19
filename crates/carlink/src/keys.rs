//! Keys and the hashes of B.1 / B.1a: `smk1:`/`spk1:` key text, `kid`, the fingerprint, `vin_h`, `actor` and
//! `idem`.

pub use ed25519_dalek::VerifyingKey;
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

use crate::enc::{b64url, b64url_decode, base32_upper, hex_lower};

/// Whose key a key text is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// Sentry Mate's command key: `smk1:`.
    Sm,
    /// The Pi's key: `spk1:`.
    Pi,
}

impl Side {
    pub fn prefix(self) -> &'static str {
        match self {
            Side::Sm => "smk1:",
            Side::Pi => "spk1:",
        }
    }
}

/// Why a pasted key text is refused. [`KeyError::code`] is the vectors' word; [`KeyError::message`] the text B.1
/// shows for a wrong prefix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyError {
    /// A Sentry Mate key where a Pi key belongs.
    IsSmKey,
    /// A Pi key where a Sentry Mate key belongs.
    IsPiKey,
    /// Neither prefix.
    BadPrefix,
    /// The text after the prefix is not strict base64url (B.1a).
    BadBase64,
    /// Not 32 bytes.
    BadLength,
    /// The 32 bytes are not an Ed25519 point.
    NotAPoint,
    /// A point whose encoding is not the canonical one (y ≥ p, or the sign bit set with x = 0).
    NonCanonical,
    /// A small-order ("weak") point: nothing signed by it can be trusted.
    Weak,
}

impl KeyError {
    pub fn code(self) -> &'static str {
        match self {
            KeyError::IsSmKey => "is_sm_key",
            KeyError::IsPiKey => "is_pi_key",
            KeyError::BadPrefix => "bad_prefix",
            KeyError::BadBase64 => "bad_base64",
            KeyError::BadLength => "bad_length",
            KeyError::NotAPoint => "not_a_point",
            KeyError::NonCanonical => "non_canonical_key",
            KeyError::Weak => "weak_key",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            KeyError::IsSmKey => "This is a Sentry Mate key; paste the Pi key here",
            KeyError::IsPiKey => "This is a Sentry USB key; paste the Sentry Mate key here",
            _ => "This is not a valid key",
        }
    }
}

/// `smk1:`/`spk1:` + base64url of the 32 bytes.
pub fn key_text(side: Side, public: &[u8; 32]) -> String {
    format!("{}{}", side.prefix(), b64url(public))
}

/// Checks 32 bytes as a public key both sides may pin: a canonical encoding of a point that is not of small order.
pub fn check_public(public: &[u8; 32]) -> Result<VerifyingKey, KeyError> {
    let vk = VerifyingKey::from_bytes(public).map_err(|_| KeyError::NotAPoint)?;
    if vk.to_edwards().compress().to_bytes() != *public {
        return Err(KeyError::NonCanonical);
    }
    if vk.is_weak() {
        return Err(KeyError::Weak);
    }
    Ok(vk)
}

/// Reads a pasted key text for the side `expected`. The text is taken exactly (a UI trims what was pasted first).
pub fn parse_key_text(expected: Side, text: &str) -> Result<[u8; 32], KeyError> {
    let other = if expected == Side::Sm { Side::Pi } else { Side::Sm };
    let Some(b) = text.strip_prefix(expected.prefix()) else {
        if text.starts_with(other.prefix()) {
            return Err(if other == Side::Sm { KeyError::IsSmKey } else { KeyError::IsPiKey });
        }
        return Err(KeyError::BadPrefix);
    };
    let raw = b64url_decode(b).ok_or(KeyError::BadBase64)?;
    let public: [u8; 32] = raw.try_into().map_err(|_| KeyError::BadLength)?;
    check_public(&public)?;
    Ok(public)
}

/// `kid`: lowercase hex of the first 8 bytes of SHA-256(pub).
pub fn kid(public: &[u8; 32]) -> String {
    hex_lower(&Sha256::digest(public)[..8])
}

/// The fingerprint: base32 (upper, no padding) of the first 20 bytes of SHA-256("sentrymate-carlink-fp" ‖ 0x00 ‖
/// pub), shown as 8 groups of 4 joined by `-`.
pub fn fingerprint(public: &[u8; 32]) -> String {
    let mut h = Sha256::new();
    h.update(b"sentrymate-carlink-fp\x00");
    h.update(public);
    let b32 = base32_upper(&h.finalize()[..20]);
    b32.as_bytes().chunks(4).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join("-")
}

/// The VIN as `vin_h` hashes it: trimmed (ASCII whitespace), upper case, and then exactly 17 ASCII letters and
/// digits. `None` for anything else.
pub fn vin_canonical(vin: &str) -> Option<String> {
    let v = vin.trim_matches(|c: char| c.is_ascii_whitespace()).to_ascii_uppercase();
    (v.len() == 17 && v.bytes().all(|b| b.is_ascii_alphanumeric())).then_some(v)
}

/// `vin_h`: lowercase hex of the first 8 bytes of SHA-256("sentrymate-vin" ‖ 0x00 ‖ VIN).
pub fn vin_h(vin: &str) -> Option<String> {
    let v = vin_canonical(vin)?;
    let mut h = Sha256::new();
    h.update(b"sentrymate-vin\x00");
    h.update(v.as_bytes());
    Some(hex_lower(&h.finalize()[..8]))
}

/// `actor` for a person: `u-` + lowercase hex of the first 6 bytes of HMAC-SHA256(key = the actor secret,
/// msg = "sentrymate-actor" ‖ 0x00 ‖ account id decimal).
pub fn actor(secret: &[u8; 32], account: u64) -> String {
    // (HMAC takes a key of any length, so this can't fail)
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret) else { return String::new() };
    mac.update(b"sentrymate-actor\x00");
    mac.update(account.to_string().as_bytes());
    format!("u-{}", hex_lower(&mac.finalize().into_bytes()[..6]))
}

/// `idem`: lowercase hex of the first 16 bytes of SHA-256("sentrymate-idem" ‖ 0x00 ‖ account id ‖ 0x00 ‖ car slug
/// ‖ 0x00 ‖ Idempotency-Key).
pub fn idem(account: u64, car: &str, idempotency_key: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"sentrymate-idem\x00");
    h.update(account.to_string().as_bytes());
    h.update([0]);
    h.update(car.as_bytes());
    h.update([0]);
    h.update(idempotency_key.as_bytes());
    hex_lower(&h.finalize()[..16])
}

/// The J.10 scheduler's Idempotency-Key for one fire: `sched-<schedule id>-<fire time ms>`.
pub fn scheduler_key(schedule_id: u64, fire_ms: u64) -> String {
    format!("sched-{schedule_id}-{fire_ms}")
}

/// `actor` on the wire (B.1a): `^(u-[0-9a-f]{12}|sched-[1-9][0-9]{0,19}|sys)$`, the `sched-` decimal ≤ u64 max.
pub fn is_wire_actor(text: &str) -> bool {
    if text == "sys" {
        return true;
    }
    if let Some(h) = text.strip_prefix("u-") {
        return crate::enc::is_hex_of_len(h, 12);
    }
    text.strip_prefix("sched-").and_then(|d| crate::enc::sched_id(d, false)).is_some()
}
