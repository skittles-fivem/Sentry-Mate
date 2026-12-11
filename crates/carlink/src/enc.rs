//! The canonical text encodings of B.1a: base64url, hex, base32, ULIDs, car slugs, schedule item ids and car
//! schedule ids. Every decoder here is strict: one text per value, so both sides accept exactly the same strings.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

/// base64url (RFC 4648 §5) without padding.
pub fn b64url(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Strict base64url: no `=`, no whitespace, only the URL-safe alphabet, and the unused low bits of the last
/// character must be zero (a non-canonical encoding is refused). `None` when any of that fails.
pub fn b64url_decode(text: &str) -> Option<Vec<u8>> {
    // (the engine's default decode config is the strict one: RequireNone padding, no trailing bits; the alphabet
    // check below only makes the rule visible and independent of the engine's version)
    if !text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return None;
    }
    URL_SAFE_NO_PAD.decode(text).ok()
}

/// Lowercase hex.
pub fn hex_lower(bytes: &[u8]) -> String {
    hex::encode(bytes)
}

/// Strict hex: an even number of `0-9a-f` characters. Upper case is refused.
pub fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    hex::decode(text).ok()
}

/// `^[0-9a-f]{n}$`.
pub fn is_hex_of_len(text: &str, n: usize) -> bool {
    text.len() == n && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

const B32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// RFC 4648 base32, upper case, no padding.
pub fn base32_upper(bytes: &[u8]) -> String {
    let (mut out, mut bits, mut n) = (String::with_capacity(bytes.len() * 8 / 5 + 1), 0u32, 0u32);
    for &b in bytes {
        bits = (bits << 8) | u32::from(b);
        n += 8;
        while n >= 5 {
            n -= 5;
            out.push(char::from(B32[((bits >> n) & 31) as usize]));
        }
        bits &= (1 << n) - 1;
    }
    if n > 0 {
        out.push(char::from(B32[((bits << (5 - n)) & 31) as usize]));
    }
    out
}

/// RFC 4648 base32 read back: upper case only, no padding, no separators, canonical trailing bits. Used for the
/// car-code secrets of the test vectors (the Pi's enrolment text is made by `base32_upper`).
pub fn base32_decode(text: &str) -> Option<Vec<u8>> {
    let (mut out, mut bits, mut n) = (Vec::with_capacity(text.len() * 5 / 8), 0u32, 0u32);
    for c in text.bytes() {
        let v = B32.iter().position(|&a| a == c)? as u32;
        bits = ((bits << 5) | v) & 0xffff;
        n += 5;
        if n >= 8 {
            n -= 8;
            out.push(((bits >> n) & 0xff) as u8);
        }
    }
    if n >= 5 || bits & ((1 << n) - 1) != 0 {
        return None;
    }
    Some(out)
}

/// Crockford base32 as ULIDs use it, upper case only.
const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// A ULID `id`: exactly 26 characters of upper-case Crockford base32 (`^[0-9A-HJKMNP-TV-Z]{26}$`). Lower case and
/// the letters I, L, O, U are refused. The first character is not limited further (the regex of D.5 is the rule).
pub fn is_ulid(text: &str) -> bool {
    text.len() == 26 && text.bytes().all(|b| CROCKFORD.contains(&b))
}

/// `true` for `^[1-9][0-9]{0,max_digits-1}$`.
fn is_decimal(text: &str, max_digits: usize) -> bool {
    let b = text.as_bytes();
    !b.is_empty() && b.len() <= max_digits && b[0] != b'0' && b.iter().all(u8::is_ascii_digit)
}

/// The car slug for an SM car id: `c` + the decimal id. `None` for 0 or ids of more than 10 digits.
pub fn car_slug(car_id: u64) -> Option<String> {
    (1..=9_999_999_999).contains(&car_id).then(|| format!("c{car_id}"))
}

/// `^c[1-9][0-9]{0,9}$`.
pub fn is_car_slug(text: &str) -> bool {
    text.strip_prefix('c').is_some_and(|d| is_decimal(d, 10))
}

/// A car schedule id as args carry it (E.3 `sched_id`): `^(0|[1-9][0-9]{0,19})$` and ≤ u64 max. `"0"` means
/// "new" and is allowed only where `zero_ok`. A string because car ids exceed 2^53.
pub fn sched_id(text: &str, zero_ok: bool) -> Option<u64> {
    if text == "0" {
        return zero_ok.then_some(0);
    }
    if !is_decimal(text, 20) {
        return None;
    }
    text.parse::<u64>().ok()
}

/// A schedule item id (B.1a).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ItemId {
    /// `ch-<id>`: a charge schedule in the car.
    Charge(u64),
    /// `pc-<id>`: a precondition schedule in the car.
    Precond(u64),
    /// `lc`: legacy scheduled charging.
    LegacyCharge,
    /// `ld`: legacy scheduled departure.
    LegacyDeparture,
    /// `bh-<8 hex>`: a battery-heat schedule on the Pi.
    BatteryHeat([u8; 4]),
    /// `wu`: the battery warm-up.
    Warmup,
}

impl ItemId {
    /// Reads an item id: `^(ch|pc)-[1-9][0-9]{0,19}$|^(lc|ld|wu)$|^bh-[0-9a-f]{8}$`, the decimal ≤ u64 max.
    pub fn parse(text: &str) -> Option<ItemId> {
        match text {
            "lc" => return Some(ItemId::LegacyCharge),
            "ld" => return Some(ItemId::LegacyDeparture),
            "wu" => return Some(ItemId::Warmup),
            _ => {}
        }
        if let Some(d) = text.strip_prefix("ch-") {
            return sched_id(d, false).map(ItemId::Charge);
        }
        if let Some(d) = text.strip_prefix("pc-") {
            return sched_id(d, false).map(ItemId::Precond);
        }
        if let Some(h) = text.strip_prefix("bh-")
            && is_hex_of_len(h, 8)
        {
            let b = hex_decode(h)?;
            return Some(ItemId::BatteryHeat([b[0], b[1], b[2], b[3]]));
        }
        None
    }

    /// The item type this id belongs to (S.2 `type`).
    pub fn item_type(self) -> &'static str {
        match self {
            ItemId::Charge(_) => "charge",
            ItemId::Precond(_) => "precond",
            ItemId::LegacyCharge => "legacy_charge",
            ItemId::LegacyDeparture => "legacy_departure",
            ItemId::BatteryHeat(_) => "battery_heat",
            ItemId::Warmup => "warmup",
        }
    }

    /// Stored only on the Pi (no BLE): `bh-` and `wu`.
    pub fn pi_only(self) -> bool {
        matches!(self, ItemId::BatteryHeat(_) | ItemId::Warmup)
    }

    /// The id's text.
    pub fn text(self) -> String {
        match self {
            ItemId::Charge(n) => format!("ch-{n}"),
            ItemId::Precond(n) => format!("pc-{n}"),
            ItemId::LegacyCharge => "lc".into(),
            ItemId::LegacyDeparture => "ld".into(),
            ItemId::BatteryHeat(b) => format!("bh-{}", hex_lower(&b)),
            ItemId::Warmup => "wu".into(),
        }
    }
}

/// The decimal ASCII of an account id (no leading zeros).
pub fn account_dec(account: u64) -> String {
    account.to_string()
}

/// `^[0-9]{n}$`.
pub fn is_digits(text: &str, n: usize) -> bool {
    text.len() == n && text.bytes().all(|b| b.is_ascii_digit())
}

/// The HTTP `Idempotency-Key` (D.5): 16 to 64 characters of `[A-Za-z0-9_-]`.
pub fn is_idempotency_key(text: &str) -> bool {
    (16..=64).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// An IANA zone name as `sched.tz` carries it: `^[A-Za-z0-9_+/-]{1,64}$`.
pub fn is_tz(text: &str) -> bool {
    (1..=64).contains(&text.len())
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'/' | b'-'))
}
