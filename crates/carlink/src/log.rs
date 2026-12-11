//! The Pi's hash-chained log (D.8): entry hashes, the chain check over a batch, and entry parsing.

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::enc::{b64url_decode, hex_lower};
use crate::json::{self, JsonError};

/// `prev` of entry 1: 64 `0` characters.
pub const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";
/// At most 20 entries per batch.
pub const MAX_BATCH: usize = 20;
/// The longest entry line (D.8), in bytes.
pub const MAX_LINE: usize = 2048;
/// Entry kinds (D.8).
pub const KINDS: [&str; 9] = ["cmd", "dropped", "kill", "pair", "rotate", "relock", "car_code", "boot", "sched"];

/// `h(entry)`: lowercase hex SHA-256 of the entry's exact bytes (the line without its newline).
pub fn entry_hash(line: &[u8]) -> String {
    hex_lower(&Sha256::digest(line))
}

/// What is wrong in a batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogIssue {
    /// An entry is not strict base64url (B.1a).
    BadBase64(u64),
    /// An entry's bytes are not a strict JSON object (D.1, without the `v` rule).
    BadJson(u64, JsonError),
    /// An entry lacks `n`/`prev`/`at_ms`/`kind`, or has the wrong types or an unknown kind.
    BadEntry(u64),
    /// Entry `n` is not `first_n + index`.
    WrongN(u64),
    /// Entry `n`'s `prev` is not the hash of entry `n − 1` (a chain break, `pi_log_gap`).
    Break(u64),
    /// More than 20 entries, or none.
    BadBatch,
}

impl LogIssue {
    pub fn word(&self) -> String {
        match self {
            LogIssue::BadBase64(n) => format!("bad_base64@{n}"),
            LogIssue::BadJson(n, e) => format!("{}@{n}", e.code()),
            LogIssue::BadEntry(n) => format!("bad_entry@{n}"),
            LogIssue::WrongN(n) => format!("wrong_n@{n}"),
            LogIssue::Break(n) => format!("break@{n}"),
            LogIssue::BadBatch => "bad_batch".into(),
        }
    }
}

/// Reads one entry line strictly.
pub fn parse_entry(line: &[u8]) -> Result<Map<String, Value>, JsonError> {
    json::parse_object(line)
}

/// Checks a batch (`first_n`, `entries` as base64url strings). `prev_hash` is the hash of entry `first_n − 1` when
/// SM has it (for `first_n == 1` it is [`GENESIS`]); `None` when it doesn't, and then the first entry's `prev` is
/// taken as is. Returns the first issue, or the hash of the last entry (the next batch's `prev_hash`).
pub fn check_batch(first_n: u64, entries: &[String], prev_hash: Option<&str>) -> Result<String, LogIssue> {
    if entries.is_empty() || entries.len() > MAX_BATCH || first_n == 0 {
        return Err(LogIssue::BadBatch);
    }
    let mut expect_prev: Option<String> =
        if first_n == 1 { Some(GENESIS.to_string()) } else { prev_hash.map(str::to_string) };
    let mut last = String::new();
    for (i, e) in entries.iter().enumerate() {
        let n = first_n + i as u64;
        let line = b64url_decode(e).ok_or(LogIssue::BadBase64(n))?;
        if line.len() > MAX_LINE {
            return Err(LogIssue::BadEntry(n));
        }
        let m = parse_entry(&line).map_err(|j| LogIssue::BadJson(n, j))?;
        let got_n = m.get("n").and_then(json::uint);
        let prev = m.get("prev").and_then(Value::as_str);
        let kind = m.get("kind").and_then(Value::as_str);
        if got_n.is_none()
            || !prev.is_some_and(|p| crate::enc::is_hex_of_len(p, 64))
            || m.get("at_ms").and_then(json::uint).is_none()
            || !kind.is_some_and(|k| KINDS.contains(&k))
        {
            return Err(LogIssue::BadEntry(n));
        }
        if got_n != Some(n) {
            return Err(LogIssue::WrongN(n));
        }
        if let Some(want) = &expect_prev
            && prev != Some(want.as_str())
        {
            return Err(LogIssue::Break(n));
        }
        last = entry_hash(&line);
        expect_prev = Some(last.clone());
    }
    Ok(last)
}
