//! What one CAN Bridge key recorded in a window of time, for diagnosing a CAN update (`GET
//! /api/v1/cars/{car}/logs/window`): every frame of the key's stored logs between two times, as candump text (every
//! CAN id, each id the car's DBC does not know marked `UNKNOWN`), or decoded into signals as CSV (a row each time a
//! signal's value changes).
//!
//! Written a line at a time into a sink ([`write`]), never held whole: the web side streams it as it comes. A window
//! is at most [`MAX_WINDOW_MS`] long; the logs read are the key's logs that start in it or up to [`LOOKBACK_MS`]
//! before it (a log runs on past its start), in order, and every log of the key is read, whatever its check result
//! (a diagnosis wants what the bridge sent, and each log's result is named in a comment line). At most
//! [`decoding::MAX_DECODED_BYTES`] of log lines are read in all; the run stops early when the request is dropped
//! ([`decoding::with_cancel`]) or the sink says so.

use super::{QResult, QueryError, car_of, decoding};
use crate::{Engine, records};
use model::CarId;
use std::fmt::Write as _;

/// The longest window (6 hours).
pub const MAX_WINDOW_MS: u64 = 6 * 3_600_000;
/// How long before the window a log may start and still have frames in it.
pub const LOOKBACK_MS: u64 = 3_600_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum As {
    /// Candump text, every CAN id; ids the DBC does not know marked `UNKNOWN`.
    Raw,
    /// Decoded signals, CSV: `timestamp_utc,t_ms,signal,message,value,unit,value_name`.
    Signals,
}

/// What a run wrote.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Written {
    pub logs: u64,
    pub frames: u64,
    pub unknown_frames: u64,
    pub rows: u64,
}

/// The names of a key's logs that may hold frames of `[a, b)`, oldest first, with their check result.
pub fn logs_of(e: &Engine, car: CarId, key: &str, a: u64, b: u64) -> QResult<Vec<(String, &'static str)>> {
    let c = car_of(e, car)?;
    if !c.vehicle_keys.iter().any(|k| k == key) {
        return Err(QueryError::bad("key", "Not a CAN key of this car."));
    }
    let rt = e.handle()?;
    let from = a.saturating_sub(LOOKBACK_MS);
    let book = rt.block_on(e.judge().book(key));
    Ok(book
        .logs
        .iter()
        .filter(|(n, _)| records::name_start_ms(n).is_some_and(|s| s >= from && s < b))
        .map(|(n, r)| {
            let word = match r.status {
                ingest::judge::Status::Verified => "verified",
                ingest::judge::Status::Failed => "failed",
                ingest::judge::Status::CouldNotSign => "could_not_sign",
                ingest::judge::Status::Unsigned => "unsigned",
                ingest::judge::Status::Waiting => "waiting",
            };
            (n.clone(), word)
        })
        .collect())
}

fn utc(t_ms: u64) -> String {
    let secs = (t_ms / 1000) as i64;
    let (days, rest) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // days since 1970-01-01 to a civil date (Howard Hinnant's algorithm)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z", rest / 3600, rest / 60 % 60, rest % 60, t_ms % 1000)
}

fn csv_cell(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.to_string() }
}

/// Writes what `key` recorded in `[a, b)` into `sink`, a line at a time (each with its LF). `sink` returns false to
/// stop (the download went away).
pub fn write(
    e: &Engine,
    car: CarId,
    key: &str,
    a: u64,
    b: u64,
    how: As,
    sink: &mut dyn FnMut(&[u8]) -> bool,
) -> QResult<Written> {
    if b <= a {
        return Err(QueryError::bad("to_ms", "Must be after from_ms."));
    }
    if b - a > MAX_WINDOW_MS {
        return Err(QueryError::bad("to_ms", "A window is at most 6 hours long."));
    }
    let c = car_of(e, car)?;
    let profile = dbc::Profile::from_name(c.profile().dbc_name());
    let names = logs_of(e, car, key, a, b)?;
    let rt = e.handle()?;
    let read = |n: &str| rt.block_on(e.store().read(n)).map_err(|x| crate::Error::Store(x.to_string()));
    let mut w = Written::default();
    let mut line = String::new();
    let emit = |s: &str, sink: &mut dyn FnMut(&[u8]) -> bool| sink(s.as_bytes());
    let head = match how {
        As::Raw => format!(
            "# Sentry Mate: what CAN key {key} recorded from {} to {}; candump text, every CAN id, ids the car's DBC does not know marked UNKNOWN\n",
            utc(a),
            utc(b)
        ),
        As::Signals => "timestamp_utc,t_ms,signal,message,value,unit,value_name\n".to_string(),
    };
    if !emit(&head, sink) {
        return Ok(w);
    }
    let budget = decoding::MAX_DECODED_BYTES;
    let mut used = 0u64;
    // the last value of each signal written, so a row is written only when it changes
    let mut last: std::collections::HashMap<&'static str, f64> = std::collections::HashMap::new();
    let (a_us, b_us) = (a.saturating_mul(1000), b.saturating_mul(1000));
    for (name, result) in names {
        if decoding::cancelled() {
            return Err(decoding::stopped());
        }
        let Some(bytes) = read(&name)? else { continue };
        let side: serde_json::Value =
            read(&format!("{name}.json"))?.and_then(|x| serde_json::from_slice(&x).ok()).unwrap_or_default();
        let mut decoder = dbc::Decoder::new(profile, &side);
        let mut started = false;
        let mut stop = false;
        let left = budget.saturating_sub(used);
        if left == 0 {
            break;
        }
        // the read stops (unpacking no further) once the download is gone
        let r = decoding::read_while(&bytes, left, |l| {
            if stop {
                return false;
            }
            let logfmt::Line::Frame(fr) = logfmt::Line::parse(l) else { return true };
            if fr.time_us < a_us || fr.time_us >= b_us {
                return true;
            }
            if !started {
                started = true;
                w.logs += 1;
                if how == As::Raw {
                    let note = format!("# log {name} ({result})\n");
                    if !sink(note.as_bytes()) {
                        stop = true;
                        return false;
                    }
                }
            }
            w.frames += 1;
            line.clear();
            match how {
                As::Raw => {
                    let known = profile.dbc().messages.contains_key(&fr.id);
                    line.push_str(std::str::from_utf8(l).unwrap_or("").trim_end());
                    if !known {
                        w.unknown_frames += 1;
                        line.push_str(" UNKNOWN");
                    }
                    line.push('\n');
                    if !sink(line.as_bytes()) {
                        stop = true;
                    }
                }
                As::Signals => {
                    let t = fr.time_us / 1000;
                    for (sig, v) in decoder.decode(&fr) {
                        if !v.is_finite() || last.get(sig.series.as_str()).is_some_and(|x| *x == v) {
                            continue;
                        }
                        last.insert(sig.series.as_str(), v);
                        let named = sig.values.as_ref().and_then(|m| m.get(&(v.round() as i64))).cloned();
                        line.clear();
                        let _ = writeln!(
                            line,
                            "{},{t},{},{},{v},{},{}",
                            utc(t),
                            csv_cell(&sig.name),
                            csv_cell(&sig.message),
                            csv_cell(&sig.unit),
                            csv_cell(named.as_deref().unwrap_or(""))
                        );
                        w.rows += 1;
                        if !sink(line.as_bytes()) {
                            stop = true;
                            return false;
                        }
                    }
                }
            }
            !stop
        })?;
        used += r;
        if stop {
            return Ok(w);
        }
    }
    if how == As::Raw {
        let end = format!(
            "# end: {} logs, {} frames, {} with an id the DBC does not know\n",
            w.logs, w.frames, w.unknown_frames
        );
        sink(end.as_bytes());
    }
    Ok(w)
}

#[cfg(test)]
mod tests {
    use super::utc;

    #[test]
    fn utc_times() {
        assert_eq!(utc(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(utc(1_794_099_498_083), "2026-11-08T00:58:18.083Z");
    }
}
