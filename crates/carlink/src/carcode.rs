//! Car codes (B.5): the Pi-held TOTP second factor, and the D.2 rules for when `cc` is checked.

use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};

/// TOTP parameters (B.5): RFC 6238, HMAC-SHA-1, 6 digits, 30 s steps, ±1 step.
pub const DIGITS: u32 = 6;
pub const STEP_S: u64 = 30;
/// 5 failures per slot within 15 min lock the slot for 15 min.
pub const MAX_FAILURES: usize = 5;
pub const FAIL_WINDOW_MS: u64 = 15 * 60 * 1000;
pub const LOCK_MS: u64 = 15 * 60 * 1000;
/// At most 16 slots per Pi.
pub const MAX_SLOTS: usize = 16;

/// `^cc-[0-9a-f]{8}$`.
pub fn is_slot_id(text: &str) -> bool {
    text.strip_prefix("cc-").is_some_and(|h| crate::enc::is_hex_of_len(h, 8))
}

/// RFC 4226 HOTP, 6 digits, zero-padded.
pub fn code_for_step(secret: &[u8], step: u64) -> String {
    let Ok(mut mac) = Hmac::<sha1::Sha1>::new_from_slice(secret) else { return String::new() };
    mac.update(&step.to_be_bytes());
    let h = mac.finalize().into_bytes();
    let o = usize::from(h[19] & 15);
    let n = u32::from_be_bytes([h[o] & 0x7f, h[o + 1], h[o + 2], h[o + 3]]);
    format!("{:06}", n % 1_000_000)
}

/// The 30 s step of a Pi time.
pub fn step_at(now_ms: u64) -> u64 {
    now_ms / 1000 / STEP_S
}

/// One slot's persisted state. Its `Debug` never prints the secret.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Slot {
    /// The secret's bytes (160 bits when the Pi makes it).
    #[serde(with = "hex_bytes")]
    pub secret: Vec<u8>,
    /// The last step accepted; a step is accepted only if greater.
    #[serde(default)]
    pub last_step: Option<u64>,
    /// Times (Pi ms) of the failures still inside the 15 min window.
    #[serde(default)]
    pub failures: Vec<u64>,
    /// Locked while `now < locked_until_ms`.
    #[serde(default)]
    pub locked_until_ms: Option<u64>,
}

impl std::fmt::Debug for Slot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Slot")
            .field("secret", &"<redacted>")
            .field("last_step", &self.last_step)
            .field("failures", &self.failures)
            .field("locked_until_ms", &self.locked_until_ms)
            .finish()
    }
}

/// Equal byte strings, in time that depends only on the lengths (the code's length is public: 6 digits).
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

mod hex_bytes {
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(b: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&hex::encode(b))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        crate::enc::hex_decode(&s).ok_or_else(|| serde::de::Error::custom("bad hex"))
    }
}

/// The answer to a car code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeResult {
    /// Accepted; the slot's `last_step` is now this step.
    Ok(u64),
    /// `car_code_wrong`: an unknown slot, a code of no step in ±1, or a step already used (each counts a failure
    /// on a known slot).
    Wrong,
    /// `car_code_locked`: the slot is locked (nothing counted, the code not looked at).
    Locked,
}

impl CodeResult {
    pub fn code(self) -> &'static str {
        match self {
            CodeResult::Ok(_) => "ok",
            CodeResult::Wrong => "car_code_wrong",
            CodeResult::Locked => "car_code_locked",
        }
    }
}

/// Checks a car code for a slot at Pi time `now_ms` and updates the slot (B.5). `None` slot: unknown slot.
///
/// Order: locked → `Locked`; else the code is compared with the steps now−1, now, now+1 and the greatest matching
/// step above `last_step` is accepted; otherwise it is a failure: kept with the failures of the last 15 min, and
/// the fifth one locks the slot for 15 min from now (that answer is still `Wrong`).
///
/// First, the clock-step clamp (B.5 rule 4, I.4): a failure stamped more than its 15-min window after `now_ms` is re-stamped to `now_ms`, and a
/// lock ending after `now_ms + 900000` is cut to that. `last_step` is never moved back (that would allow a replay):
/// the slot refuses codes until the clock reaches it again.
pub fn check(slot: Option<&mut Slot>, code: &str, now_ms: u64) -> CodeResult {
    let Some(slot) = slot else { return CodeResult::Wrong };
    clamp(slot, now_ms);
    if slot.locked_until_ms.is_some_and(|t| now_ms < t) {
        return CodeResult::Locked;
    }
    let now = step_at(now_ms);
    // Every step of the window is computed and compared in constant time, with no early exit; the greatest
    // matching step above `last_step` wins.
    let well_formed = crate::enc::is_digits(code, DIGITS as usize);
    let mut found = None;
    for st in [now.saturating_sub(1), now, now + 1] {
        let matches = ct_eq(code_for_step(&slot.secret, st).as_bytes(), code.as_bytes());
        if matches && well_formed && slot.last_step.is_none_or(|last| st > last) {
            found = Some(st);
        }
    }
    if let Some(st) = found {
        slot.last_step = Some(st);
        return CodeResult::Ok(st);
    }
    slot.failures.retain(|&t| t + FAIL_WINDOW_MS > now_ms);
    slot.failures.push(now_ms);
    if slot.failures.len() >= MAX_FAILURES {
        slot.locked_until_ms = Some(now_ms + LOCK_MS);
        slot.failures.clear();
    }
    CodeResult::Wrong
}

/// The clamp of [`check`]: stored times more than their window ahead of `now_ms` are brought back.
pub fn clamp(slot: &mut Slot, now_ms: u64) {
    for t in &mut slot.failures {
        if *t > now_ms + FAIL_WINDOW_MS {
            *t = now_ms;
        }
    }
    if let Some(until) = slot.locked_until_ms.as_mut() {
        *until = (*until).min(now_ms + LOCK_MS);
    }
}

/// What D.2 says to do about `cc` for an envelope that passed the tier check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CcRule {
    /// `cc` on a tier below 2: `bad_args`.
    BadArgs,
    /// Tier 2 with `cc`: verify it, whatever the Pi's switch says.
    Verify,
    /// Tier 2 without `cc` while the Pi's switch is on: `car_code_needed`.
    Needed,
    /// No car code checked.
    None,
}

impl CcRule {
    pub fn word(self) -> &'static str {
        match self {
            CcRule::BadArgs => "bad_args",
            CcRule::Verify => "verify",
            CcRule::Needed => "car_code_needed",
            CcRule::None => "none",
        }
    }
}

/// The D.2 `cc` presence rule.
pub fn cc_rule(tier: u8, cc_present: bool, pi_switch_on: bool) -> CcRule {
    match (tier >= 2, cc_present, pi_switch_on) {
        (false, true, _) => CcRule::BadArgs,
        (false, false, _) => CcRule::None,
        (true, true, _) => CcRule::Verify,
        (true, false, true) => CcRule::Needed,
        (true, false, false) => CcRule::None,
    }
}
