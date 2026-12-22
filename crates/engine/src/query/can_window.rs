//! What one CAN Bridge key recorded in a window of time, for diagnosing a CAN update (`GET
//! /api/v1/cars/{car}/logs/window`): every frame of the key's stored logs between two times, as candump text (every
//! CAN id, each id the car's DBC does not know marked `UNKNOWN`), or decoded into signals as CSV (a row each time a
//! signal's value changes).
//!
//! Written a line at a time into a sink ([`write`]), never held whole: the web side streams it as it comes. A window
//! is at most [`MAX_WINDOW_MS`] long; the logs read are the key's logs that start in it or up to [`LOOKBACK_MS`]
//! before it (a log runs on past its start), in order, and every log of the key is read, whatever its check result
//! (a diagnosis wants what the bridge sent, and each log's result is named in a comment line). At most
//! [`decoding::MAX_DECODED_BYTES`] of the window's own lines are read in all (and as much again of the lines around
//! it); the run stops early when the request is dropped ([`decoding::with_cancel`]) or the sink says so.
//!
//! What is not whole says so: a log that could not be read to its end (or is not here) has a `# log ... could not be
//! read` line, and a window cut at the limit ends with a `# truncated: ...` line that names the time it stops at. The
//! CSV has these lines at its end. Its last column, `t_time`, is `t_ms` for people: in the viewer's own time zone, else
//! the car's ([`crate::tz::readable_to_ms`]).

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
    /// Candump text, every CAN id the logs still hold (a trimmed one has only those Sentry Mate can identify); ids
    /// the DBC does not know marked `UNKNOWN`.
    Raw,
    /// Decoded signals, CSV: `timestamp_utc,t_ms,signal,message,value,unit,value_name,t_time`.
    Signals,
}

/// What a run wrote.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Written {
    pub logs: u64,
    pub frames: u64,
    pub unknown_frames: u64,
    pub rows: u64,
    /// Logs that could not be read to their end, or are not here.
    pub unreadable: u64,
    /// When the window was cut at the limit: the time (ms) it stops at.
    pub truncated_ms: Option<u64>,
}

/// What [`write`] is asked for.
struct Window<'a> {
    key: &'a str,
    a: u64,
    b: u64,
    how: As,
    /// Bytes of the window's lines read at most, and of the lines around it.
    budget: u64,
    /// The zone `t_time` is in.
    tz: crate::tz::Tz,
}

/// The names of a key's logs that may hold frames of `[a, b)`, oldest first, with their check result.
pub fn logs_of(e: &Engine, car: CarId, key: &str, a: u64, b: u64) -> QResult<Vec<(String, &'static str)>> {
    let c = car_of(e, car)?;
    if !c.vehicle_keys.iter().any(|k| k == key) {
        return Err(QueryError::bad("key", "Not a CAN key of this car."));
    }
    let from = a.saturating_sub(LOOKBACK_MS);
    let book = e.judge().book_here(key);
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
    let names = logs_of(e, car, key, a, b)?
        .into_iter()
        .map(|(n, word)| {
            let trimmed = word == "verified" && matches!(e.store().trimmed(&n), Ok(Some(_)));
            (n, if trimmed { "verified, trimmed" } else { word })
        })
        .collect();
    let read = |n: &str| e.store().read_here(n).map_err(|x| QueryError::Engine(crate::Error::Store(x.to_string())));
    let win = Window { key, a, b, how, budget: decoding::MAX_DECODED_BYTES, tz: e.day_zone(&c) };
    write_logs(&win, profile, names, read, sink)
}

/// [`write`], over the logs `names` (with their check results) as `read` gives them.
fn write_logs<B: std::ops::Deref<Target = Vec<u8>>>(
    win: &Window<'_>,
    profile: dbc::Profile,
    names: Vec<(String, &'static str)>,
    read: impl Fn(&str) -> QResult<Option<B>>,
    sink: &mut dyn FnMut(&[u8]) -> bool,
) -> QResult<Written> {
    let Window { key, a, b, how, budget, tz } = *win;
    let mut w = Written::default();
    let mut line = String::new();
    let emit = |s: &str, sink: &mut dyn FnMut(&[u8]) -> bool| sink(s.as_bytes());
    let head = match how {
        As::Raw => format!(
            "# Sentry Mate: what CAN key {key} recorded from {} to {}; candump text, every CAN id the stored logs still hold, ids the car's DBC does not know marked UNKNOWN\n",
            utc(a),
            utc(b)
        ),
        As::Signals => "timestamp_utc,t_ms,signal,message,value,unit,value_name,t_time\n".to_string(),
    };
    if !emit(&head, sink) {
        return Ok(w);
    }
    // bytes read of the window's lines, and of the others (a log that began before it, or runs on past it)
    let (mut used, mut around) = (0u64, 0u64);
    // the notes on logs not read whole, for the end of the CSV
    let mut notes = String::new();
    // the last value of each signal written, so a row is written only when it changes
    let mut last: std::collections::HashMap<&'static str, f64> = std::collections::HashMap::new();
    let (a_us, b_us) = (a.saturating_mul(1000), b.saturating_mul(1000));
    // the time of the last frame read
    let mut at_us = a_us;
    for (name, result) in names {
        if decoding::cancelled() {
            return Err(decoding::stopped());
        }
        // (its sidecar names its buses, which only the decoding needs)
        let side = match how {
            As::Raw => Ok(None),
            As::Signals => read(&format!("{name}.json")),
        };
        // a file that does not read costs its own log only: the ones after it still follow
        let got = match (read(&name), side) {
            (Ok(Some(bytes)), Ok(side)) => Ok((bytes, side)),
            (Ok(None), _) => Err("its file is not here"),
            _ => Err("its file is damaged or did not read"),
        };
        let (bytes, side) = match got {
            Ok(x) => x,
            Err(why) => {
                w.unreadable += 1;
                let note = format!("# log {name} ({result}) could not be read: {why}\n");
                match how {
                    As::Raw if !emit(&note, sink) => return Ok(w),
                    As::Raw => {}
                    As::Signals => notes.push_str(&note),
                }
                continue;
            }
        };
        let side: serde_json::Value = side.and_then(|x| serde_json::from_slice(&x).ok()).unwrap_or_default();
        let mut decoder = dbc::Decoder::new(profile, &side);
        let mut started = false;
        let mut stop = false;
        let mut full = false;
        // the read stops (unpacking no further) once the download is gone, or the limit is reached
        let ended = decoding::read_to_end(&bytes, |l| {
            if stop {
                return false;
            }
            let size = l.len() as u64 + 1;
            let logfmt::Line::Frame(fr) = logfmt::Line::parse(l) else {
                around += size;
                full = around > budget;
                return !full;
            };
            at_us = fr.time_us;
            if fr.time_us < a_us || fr.time_us >= b_us {
                around += size;
                full = around > budget;
                return !full;
            }
            used += size;
            if used > budget {
                full = true;
                return false;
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
                            "{},{t},{},{},{v},{},{},{}",
                            utc(t),
                            csv_cell(&sig.name),
                            csv_cell(&sig.message),
                            csv_cell(&sig.unit),
                            csv_cell(named.as_deref().unwrap_or("")),
                            crate::tz::readable_to_ms(i64::try_from(t).unwrap_or(i64::MAX), tz)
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
        if stop {
            return Ok(w);
        }
        if full {
            w.truncated_ms = Some((at_us / 1000).clamp(a, b));
            break;
        }
        if let decoding::Ended::Short(why) = ended {
            w.unreadable += 1;
            let further = if started { " further" } else { "" };
            let note = format!("# log {name} ({result}) could not be read{further}: {why}\n");
            match how {
                As::Raw if !emit(&note, sink) => return Ok(w),
                As::Raw => {}
                As::Signals => notes.push_str(&note),
            }
        }
    }
    if !notes.is_empty() && !emit(&notes, sink) {
        return Ok(w);
    }
    let (logs, frames, unknown) = (w.logs, w.frames, w.unknown_frames);
    let counts = format!("{logs} logs, {frames} frames, {unknown} with an id the DBC does not know\n");
    let end = match (w.truncated_ms.map(utc), how) {
        (Some(at), _) => format!("# truncated: the file stops at {at}, choose a shorter window; {counts}"),
        (None, As::Raw) => format!("# end: {counts}"),
        (None, As::Signals) => return Ok(w),
    };
    emit(&end, sink);
    Ok(w)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::collections::HashMap;

    /// 2026-11-08T00:58:18Z.
    const T: u64 = 1_794_099_498_000;

    /// A log of `n` frames, one a second from `from`, with an id no DBC knows, and one of DI_speed (0x257) beside
    /// each whose value changes.
    fn log(from: u64, n: u64) -> Vec<u8> {
        let mut text = String::new();
        for i in 0..n {
            let s = from / 1000 + i;
            text += &format!("({s}.000000) can0 7FE#00\n({s}.500000) can0 257#00{:02X}400000000000\n", i % 200);
        }
        let mut xz = Vec::new();
        lzma_rs::xz_compress(&mut std::io::BufReader::new(text.as_bytes()), &mut xz).unwrap();
        xz
    }

    /// What a window over `logs` (in this order; `None`: not in the store; one named "broken" fails to read) writes.
    fn written(logs: &[(&str, Option<Vec<u8>>)], a: u64, b: u64, how: As, budget: u64) -> (Written, String) {
        let names = logs.iter().map(|(n, _)| (n.to_string(), "verified")).collect();
        let held: HashMap<&str, &Option<Vec<u8>>> = logs.iter().map(|(n, x)| (*n, x)).collect();
        let read = |n: &str| match n {
            "broken" => Err(QueryError::Engine(crate::Error::Store("it did not read".into()))),
            _ => Ok(held.get(n).and_then(|x| (*x).clone()).map(Box::new)),
        };
        let mut out = Vec::new();
        let win = Window { key: "key-1", a, b, how, budget, tz: crate::tz::zone("America/Chicago") };
        let w = write_logs(&win, dbc::Profile::Tesla3Y, names, read, &mut |l| {
            out.extend_from_slice(l);
            true
        });
        (w.unwrap(), String::from_utf8(out).unwrap())
    }

    /// A window cut at the limit says where it stops, as candump text and as signals, and never ends as a whole one.
    #[test]
    fn a_window_past_the_limit_says_where_it_stops() {
        let logs = [("one", Some(log(T, 60))), ("two", Some(log(T + 60_000, 60)))];
        let b = T + 120_000;
        let (w, whole) = written(&logs, T, b, As::Raw, u64::MAX);
        assert_eq!((w.logs, w.frames, w.unreadable, w.truncated_ms), (2, 240, 0, None));
        assert!(whole.ends_with("# end: 2 logs, 240 frames, 120 with an id the DBC does not know\n"), "{whole}");
        // the limit right at the last line is no cut
        let bytes: u64 =
            whole.lines().filter(|l| l.starts_with('(')).map(|l| l.trim_end_matches(" UNKNOWN").len() as u64 + 1).sum();
        assert_eq!(written(&logs, T, b, As::Raw, bytes), (w, whole));
        // one byte less: the last frame is missing, and said
        let (w, text) = written(&logs, T, b, As::Raw, bytes - 1);
        assert_eq!((w.frames, w.truncated_ms), (239, Some(T + 119_500)));
        let last = text.lines().last().unwrap();
        assert!(last.starts_with("# truncated:") && last.contains(&utc(T + 119_500)), "{last}");
        assert!(!text.contains("# end:"), "{text}");
        // the limit in the first log: the second is not read, and the file says so
        for how in [As::Raw, As::Signals] {
            let (w, text) = written(&logs, T, b, how, 500);
            assert!(w.logs == 1 && w.truncated_ms.is_some_and(|t| t < T + 60_000), "{w:?}");
            assert!(text.lines().last().unwrap().starts_with("# truncated:"), "{text}");
        }
        // the lines of the hour before the window are not counted as the window's
        let before = [("early", Some(log(T, 62)))];
        let (w, text) = written(&before, T + 60_000, b, As::Raw, bytes / 2);
        assert_eq!((w.frames, w.truncated_ms), (4, None), "{text}");
    }

    /// A log damaged part way, one that is not here and one whose file fails to read are named; the logs after them
    /// still follow.
    #[test]
    fn a_log_not_read_whole_is_named_and_the_next_one_follows() {
        let mut cut = log(T + 60_000, 60);
        cut.truncate(cut.len() / 2);
        let logs = [
            ("one", Some(log(T, 60))),
            ("cut", Some(cut)),
            ("gone", None),
            ("broken", None),
            ("last", Some(log(T + 120_000, 60))),
        ];
        let b = T + 180_000;
        let (w, text) = written(&logs, T, b, As::Raw, u64::MAX);
        assert_eq!((w.unreadable, w.truncated_ms), (3, None), "{text}");
        assert!(text.contains("# log cut (verified) could not be read"), "{text}");
        assert!(text.contains("# log gone (verified) could not be read"), "{text}");
        assert!(text.contains("# log broken (verified) could not be read"), "{text}");
        assert!(text.contains(&format!("({}.500000) can0 257", (T + 179_000) / 1000)), "{text}");
        assert!(text.lines().last().unwrap().starts_with("# end:"), "{text}");
        // the CSV has the same lines at its end
        let (w, text) = written(&logs, T, b, As::Signals, u64::MAX);
        assert!(w.rows > 0, "{text}");
        let notes: Vec<&str> = text.lines().skip_while(|l| !l.starts_with('#')).collect();
        assert_eq!(notes.len(), 3, "{text}");
        for (note, name) in notes.iter().zip(["cut", "gone", "broken"]) {
            assert!(note.starts_with(&format!("# log {name} ")), "{notes:?}");
        }
        // one with nothing missing has none
        let (_, text) = written(&logs[..1], T, b, As::Signals, u64::MAX);
        assert!(!text.contains('#'), "{text}");
    }

    /// `t_time` comes after the columns there were, says each row's `t_ms` with the zone's offset, and so tells the
    /// hour the clocks go back over apart.
    #[test]
    fn the_signals_end_with_a_readable_time() {
        // 2026-11-01T06:59:58Z, in Chicago two seconds before the clocks go back from 2:00 to 1:00
        let t = 1_793_516_398_000;
        let (w, text) = written(&[("one", Some(log(t, 4)))], t, t + 4_000, As::Signals, u64::MAX);
        let mut lines = text.lines();
        assert_eq!(lines.next(), Some("timestamp_utc,t_ms,signal,message,value,unit,value_name,t_time"));
        let mut said = Vec::new();
        for l in lines {
            let cells: Vec<&str> = l.split(',').collect();
            assert_eq!(cells.len(), 8, "{l}");
            let ms: u64 = cells[1].parse().unwrap();
            assert_eq!(cells[0], utc(ms), "{l}");
            let back = chrono::DateTime::parse_from_str(cells[7], "%Y-%m-%d %H:%M:%S%.3f %:z").unwrap();
            assert_eq!(back.timestamp_millis(), ms as i64, "{l}");
            said.push(cells[7].to_string());
        }
        assert_eq!(said.len() as u64, w.rows);
        assert!(said.iter().any(|x| x == "2026-11-01 01:59:58.500 -05:00"), "{said:?}");
        assert!(said.iter().any(|x| x == "2026-11-01 01:00:00.500 -06:00"), "{said:?}");
    }

    #[test]
    fn utc_times() {
        assert_eq!(utc(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(utc(1_794_099_498_083), "2026-11-08T00:58:18.083Z");
    }
}
