//! CSV answers (docs/ui-api.md, "CSV"): a UTF-8 byte order mark, a header row, nested fields as dotted columns
//! (`start.place.name`), lists of plain values joined with `;` (an origin in `sources` as `smo`, `tesla_api` or
//! `import:teslamate`), null as an empty cell, `Content-Disposition: attachment`. Text starting with `=`, `+`, `-`,
//! `@`, a tab or a carriage return gets a leading `'` so a spreadsheet shows it instead of running it, and so does such
//! a piece after a `;` or a line break inside text (where the list separator is `;`, a spreadsheet cuts there); numbers
//! are written as they are.
//!
//! A CSV answer carries every matching row, not one page: a handler that answers CSV gathers them all first.
//!
//! After the last of these columns comes one more for each column of times (`start_ms`, milliseconds since the epoch;
//! not a length of time such as `duration_ms`: [`is_time`]), for people to read: `start_time`, as
//! `2026-11-01 01:30:00 -05:00` in the zone [`Zones`] gives the row, empty where the time is. The columns before them
//! are as they always were.

use crate::error::{ApiError, ApiResult};
use crate::{AppState, Viewer, ids};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use engine::Engine;
use engine::tz::{self, Tz};
use model::CarId;
use serde_json::{Map, Value};
use std::collections::HashMap;

/// The zones the readable times of a CSV are in, as docs/ui-api.md says of **Times**: the viewer's own when their
/// account chose one, else the row's (its `time_zone`, else its car's, else the car's of the path), else the server's
/// `default_time_zone`. UTC when none is known.
#[derive(Debug, Clone, Default)]
pub struct Zones {
    account: Option<Tz>,
    /// The car the request's path names.
    car: Option<CarId>,
    /// The zones of the cars a row may name: only those the account sees.
    cars: HashMap<CarId, Tz>,
    server: Option<Tz>,
}

impl Zones {
    /// Those of a request `v` made of `path`.
    pub(crate) async fn of(app: &AppState, v: Viewer, path: &str) -> Zones {
        if let Some(z) = crate::prefs::account_zone(app, v.id()) {
            return Zones { account: Some(tz::zone(&z)), ..Zones::default() };
        }
        let car = path.strip_prefix("/api/v1/cars/").and_then(|rest| rest.split('/').next()).and_then(ids::parse_car);
        let read = move |app: &AppState| -> ApiResult<Zones> {
            let e = app.service::<Engine>()?;
            let cars = match car {
                Some(c) => vec![c],
                None => engine::query::all_cars(&e).unwrap_or_default(),
            };
            let zone_of = |c: CarId| Some((c, tz::zone(&e.car_zone(&e.db().car(c).ok()??).0)));
            let cars = cars.into_iter().filter(|c| v.sees(*c)).filter_map(zone_of).collect();
            Ok(Zones { account: None, car, cars, server: Some(tz::zone(&e.default_time_zone())) })
        };
        // (no history here: UTC, which the text says)
        app.blocking_reads(read).await.unwrap_or_default()
    }

    /// The name of a download of `what` over a period: `logbook-c1-20250101-20251231`, the first and the last day in
    /// the zone its times are in, without the car when it holds several. `-all` when no start was asked for.
    pub(crate) fn file_name(&self, what: &str, car: Option<CarId>, of: &engine::query::Period, now_ms: u64) -> String {
        let named = car.map_or_else(|| what.to_string(), |c| format!("{what}-{}", ids::car(c)));
        let Some(from) = of.from_ms.filter(|t| *t > 0) else { return format!("{named}-all") };
        let own = || self.cars.get(&car?).copied();
        let zone = self.account.or_else(own).or(self.server).unwrap_or(Tz::UTC);
        // (the end is the first moment no longer in it)
        let last = of.to_ms.unwrap_or(u64::MAX).min(now_ms).saturating_sub(1).max(from);
        let day = |ms: u64| tz::date(ms, zone).format("%Y%m%d");
        format!("{named}-{}-{}", day(from), day(last))
    }

    fn row(&self, item: &Value) -> Tz {
        let own = || item.get("time_zone").and_then(Value::as_str).and_then(|z| z.parse::<Tz>().ok());
        let car = || {
            let named = item.get("car").and_then(Value::as_str).and_then(ids::parse_car);
            self.cars.get(&named.or(self.car)?).copied()
        };
        self.account.or_else(own).or_else(car).or(self.server).unwrap_or(Tz::UTC)
    }
}

/// The last words of `*_ms` columns that hold a length of time, not a moment. A new one belongs here.
const LENGTHS: &[&str] = &[
    "active", "age", "asleep", "awake", "bucket", "charging", "driven", "driving", "duration", "dwell", "every", "gap",
    "idle", "lag", "latency", "logs", "missing", "offset", "only", "over", "overlap", "parked", "plugged", "previous",
    "quiet", "retry", "rtt", "skew", "span", "step", "timings", "took", "total", "unknown", "uptime", "wait", "waited",
    "window",
];

/// Whether a column holds moments, by its name (so a list has the same columns whatever its rows hold).
fn is_time(column: &str) -> bool {
    let leaf = column.rsplit('.').next().unwrap_or(column);
    leaf.strip_suffix("_ms").is_some_and(|n| !LENGTHS.contains(&n.rsplit('_').next().unwrap_or(n)))
}

/// The readable columns that follow `columns`: each one's name, and the column of times it says.
fn readable_columns(columns: &[String], is_time: impl Fn(&str) -> bool) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for c in columns.iter().filter(|c| is_time(c)) {
        let mut name = format!("{}_time", c.strip_suffix("_ms").unwrap_or(c));
        while columns.contains(&name) || out.iter().any(|(n, _)| *n == name) {
            name.push_str("_text");
        }
        out.push((name, c.clone()));
    }
    out
}

/// No car sent anything before 2000: a smaller number is an unset time, or a length of time [`LENGTHS`] does not know.
const FIRST_TIME_MS: i64 = 946_684_800_000;

/// A time (or a list of them, joined as the list itself is) for people; empty for none.
fn readable(v: Option<&Value>, zone: Tz) -> String {
    match v {
        Some(Value::Array(a)) => a.iter().map(|x| readable(Some(x), zone)).collect::<Vec<_>>().join(";"),
        Some(v) => {
            let ms = v.as_i64().or_else(|| v.as_f64().map(|f| f as i64));
            ms.filter(|&ms| ms >= FIRST_TIME_MS).map_or_else(String::new, |ms| tz::readable(ms, zone))
        }
        None => String::new(),
    }
}

/// Adds the readable times of `item` to its line.
fn push_readable(line: &mut Vec<String>, times: &[(String, String)], item: &Value, zones: &Zones) {
    if !times.is_empty() {
        let zone = zones.row(item);
        line.extend(times.iter().map(|(_, c)| cell(&readable(value_at(item, c), zone), false)));
    }
}

fn flatten(prefix: &str, v: &Value, out: &mut Vec<(String, String)>) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                flatten(&key, x, out);
            }
        }
        Value::Array(a) => {
            let joined: Vec<String> = a.iter().map(plain).collect();
            out.push((prefix.to_string(), joined.join(";")));
        }
        other => out.push((prefix.to_string(), plain(other))),
    }
}

fn plain(v: &Value) -> String {
    match v {
        // an origin in `sources`: `smo`, `tesla_api`, `import:teslamate`, `import:teslafi`
        Value::Object(m) if m.get("kind").is_some_and(Value::is_string) && m.contains_key("label") => {
            let kind = m.get("kind").and_then(Value::as_str).unwrap_or("");
            match m.get("site").and_then(Value::as_str) {
                Some(site) => format!("{kind}:{site}"),
                None => kind.to_string(),
            }
        }
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

/// Text with a `'` before each formula a spreadsheet would find in it: at its start, and after a `;` or a line break
/// (spaces and quotes between), unless the piece up to the next one is a plain number (`1;-2`). ui/shared/csv.js has
/// the same rule.
fn shown(v: &str) -> String {
    let mut out = String::with_capacity(v.len() + 1);
    if v.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        out.push('\'');
    }
    for (i, part) in v.split_inclusive([';', '\r', '\n']).enumerate() {
        let piece = part.trim_start_matches([' ', '"']);
        let formula = i > 0 && piece.starts_with(['=', '+', '-', '@', '\t']);
        if formula && !plain_number(piece.trim_end_matches([';', '\r', '\n']).trim_end_matches(' ')) {
            out.push_str(&part[..part.len() - piece.len()]);
            out.push('\'');
            out.push_str(piece);
        } else {
            out.push_str(part);
        }
    }
    out
}

fn plain_number(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.' | b'e' | b'E')) && s.parse::<f64>().is_ok()
}

fn cell(v: &str, numeric: bool) -> String {
    let safe = if numeric { v.to_string() } else { shown(v) };
    if safe.contains([',', '"', '\n', '\r']) { format!("\"{}\"", safe.replace('"', "\"\"")) } else { safe }
}

/// Rows of objects as CSV text (with the byte order mark). Columns in the order they first appear, then the readable
/// times.
pub fn rows(items: &[Value], zones: &Zones) -> String {
    table(items, zones, is_time)
}

fn table(items: &[Value], zones: &Zones, is_time: impl Fn(&str) -> bool) -> String {
    let mut columns: Vec<String> = Vec::new();
    let mut index = HashMap::new();
    let mut flat_rows = Vec::with_capacity(items.len());
    for item in items {
        let mut flat = Vec::new();
        flatten("", item, &mut flat);
        let mut row = Map::new();
        for (k, v) in flat {
            if !index.contains_key(&k) {
                index.insert(k.clone(), columns.len());
                columns.push(k.clone());
            }
            row.insert(k, Value::String(v));
        }
        flat_rows.push((row, item));
    }
    let times = readable_columns(&columns, is_time);
    let mut out = String::from("\u{feff}");
    out.push_str(&head(&columns, &times));
    for (row, item) in flat_rows {
        let mut line: Vec<String> = columns
            .iter()
            .map(|c| {
                let text = row.get(c).and_then(Value::as_str).unwrap_or("");
                cell(text, is_number_at(item, c))
            })
            .collect();
        push_readable(&mut line, &times, item, zones);
        out.push_str(&line.join(","));
        out.push_str("\r\n");
    }
    out
}

/// The header row.
fn head(columns: &[String], times: &[(String, String)]) -> String {
    let names = columns.iter().chain(times.iter().map(|(n, _)| n));
    names.map(|c| cell(c, false)).collect::<Vec<_>>().join(",") + "\r\n"
}

fn value_at<'a>(item: &'a Value, dotted: &str) -> Option<&'a Value> {
    dotted.split('.').try_fold(item, |v, part| v.get(part))
}

fn is_number_at(item: &Value, dotted: &str) -> bool {
    value_at(item, dotted).is_some_and(Value::is_number)
}

/// Columns (`{ t_ms: [], values: { field: [] } }`) as CSV: one row per `t_ms`. Only `t_ms` is said again as a readable
/// time: a field's name is a signal's, which may end in `_ms` and mean anything.
pub fn columns(t_ms: &[Value], values: &Map<String, Value>, zones: &Zones) -> String {
    let names: Vec<&String> = values.keys().collect();
    let mut items = Vec::with_capacity(t_ms.len());
    for (i, t) in t_ms.iter().enumerate() {
        let mut row = Map::new();
        row.insert("t_ms".into(), t.clone());
        for n in &names {
            let v = values.get(*n).and_then(|c| c.get(i)).cloned().unwrap_or(Value::Null);
            row.insert((*n).clone(), v);
        }
        items.push(Value::Object(row));
    }
    table(&items, zones, |c| c == "t_ms")
}

/// A CSV answer named `<name>.csv`.
pub fn response(name: &str, body: String) -> Response {
    let safe: String =
        name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '-' }).collect();
    let mut res = body.into_response();
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/csv; charset=utf-8"));
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{safe}.csv\"")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    res
}

/// Rows (of one shape) as a CSV answer named `<name>.csv`, written a chunk at a time while it is sent: the columns
/// are the first row's (in its order), then their readable times; a value another row has under a new name is left out.
pub fn stream<T: serde::Serialize + Send + 'static>(name: &str, zones: &Zones, rows: Vec<T>) -> Response {
    stream_from(name, zones, &[], move |row| {
        for r in &rows {
            if !row(serde_json::to_value(r).unwrap_or(Value::Null)) {
                break;
            }
        }
        Ok(())
    })
}

/// As [`stream`], with the rows `read` gives one by one (it stops once it is told false: the download was
/// cancelled). When `read` fails the download breaks off: it never passes for a whole one. `more_times`: columns of
/// times whose names do not say so ([`is_time`]).
pub fn stream_from(
    name: &str,
    zones: &Zones,
    more_times: &'static [&'static str],
    read: impl FnOnce(&mut dyn FnMut(Value) -> bool) -> std::io::Result<()> + Send + 'static,
) -> Response {
    use crate::heavy::{STALLED, Sent, send_within};
    const CHUNK: usize = 256;
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<bytes::Bytes, std::io::Error>>(4);
    let zones = zones.clone();
    tokio::task::spawn_blocking(move || {
        let mut columns: Vec<String> = Vec::new();
        let mut times: Vec<(String, String)> = Vec::new();
        let mut out = String::from("\u{feff}");
        let (mut i, mut gone, mut stalled) = (0usize, false, false);
        let done = read(&mut |item: Value| {
            let mut flat = Vec::new();
            flatten("", &item, &mut flat);
            if i == 0 {
                columns = flat.iter().map(|(k, _)| k.clone()).collect();
                times = readable_columns(&columns, |c| is_time(c) || more_times.contains(&c));
                out.push_str(&head(&columns, &times));
            }
            let values: HashMap<String, String> = flat.into_iter().collect();
            let mut line: Vec<String> = columns
                .iter()
                .map(|c| cell(values.get(c).map_or("", String::as_str), is_number_at(&item, c)))
                .collect();
            push_readable(&mut line, &times, &item, &zones);
            out.push_str(&line.join(","));
            out.push_str("\r\n");
            i += 1;
            if i % CHUNK == 0 {
                let sent = send_within(&tx, Ok(bytes::Bytes::from(std::mem::take(&mut out))), STALLED);
                stalled = sent == Sent::Stalled;
                gone = sent != Sent::Yes;
            }
            !gone
        });
        if !gone && !out.is_empty() {
            let sent = send_within(&tx, Ok(bytes::Bytes::from(out)), STALLED);
            stalled = sent == Sent::Stalled;
            gone = sent != Sent::Yes;
        }
        if stalled {
            // (no thread waits for a client that stands still; one that reads on finds the file broken off, not whole)
            tokio::spawn(async move {
                let _ = tx.send(Err(std::io::Error::other("the download stood still for too long"))).await;
            });
            return;
        }
        if gone {
            return;
        }
        if let Err(e) = done {
            tracing::warn!("a CSV download stopped: {e}");
            let _ = tx.blocking_send(Err(e));
        }
    });
    let mut res = axum::body::Body::from_stream(Chunks(rx)).into_response();
    let safe: String =
        name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '-' }).collect();
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/csv; charset=utf-8"));
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{safe}.csv\"")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    res
}

pub(crate) struct Chunks(pub(crate) tokio::sync::mpsc::Receiver<Result<bytes::Bytes, std::io::Error>>);

impl futures_core::Stream for Chunks {
    type Item = Result<bytes::Bytes, std::io::Error>;
    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

/// A list answer as CSV when asked (`items` of `answer`, or its columns), else as JSON. Something that is neither
/// asked for as CSV is `400` on `format`.
pub fn answer(q: &crate::Params, name: &str, answer: Value) -> ApiResult<Response> {
    if !q.wants_csv()? {
        return Ok(axum::Json(answer).into_response());
    }
    if let Some(items) = answer.get("items").and_then(Value::as_array) {
        return Ok(response(name, rows(items, q.zones())));
    }
    if let (Some(t), Some(v)) =
        (answer.get("t_ms").and_then(Value::as_array), answer.get("values").and_then(Value::as_object))
    {
        return Ok(response(name, columns(t, v, q.zones())));
    }
    Err(ApiError::bad_input("format", "CSV is offered for lists and columns only."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_download_is_named_after_its_car_and_its_days() {
        let of = engine::query::Period::new;
        // 2025-01-01 05:00 to 2026-01-01 05:00 UTC: the year 2025 five hours behind UTC
        let (a, b) = (1_735_707_600_000, 1_767_243_600_000);
        let ny = Zones { account: Some(tz::zone("America/New_York")), ..Zones::default() };
        assert_eq!(ny.file_name("logbook", Some(1), &of(Some(a), Some(b)), u64::MAX), "logbook-c1-20250101-20251231");
        // an end still to come is today
        assert_eq!(ny.file_name("drives", Some(1), &of(Some(a), Some(b)), a + 1), "drives-c1-20250101-20250101");
        assert_eq!(ny.file_name("charges", None, &of(Some(a), None), b), "charges-20250101-20251231");
        assert_eq!(ny.file_name("charges", Some(2), &of(None, Some(b)), b), "charges-c2-all");
        // the zone of the car without one of the account's
        let car = Zones { cars: HashMap::from([(3, tz::zone("Asia/Tokyo"))]), ..Zones::default() };
        assert_eq!(car.file_name("drives", Some(3), &of(Some(a), Some(b)), b), "drives-c3-20250101-20260101");
        let later = of(Some(a + 36_000_000), Some(b));
        assert_eq!(car.file_name("drives", Some(3), &later, b), "drives-c3-20250102-20260101");
    }

    #[test]
    fn dotted_columns_lists_and_formula_guard() {
        let items = vec![
            json!({ "id": "1", "start": { "place": { "name": "=HYPERLINK(1)" } }, "tags": ["a", "b"], "kwh": -1.5 }),
            json!({ "id": "2", "start": { "place": null }, "tags": [], "kwh": null, "note": "a, \"b\"" }),
        ];
        let out = rows(&items, &Zones::default());
        assert!(out.starts_with('\u{feff}'));
        let lines: Vec<&str> = out.trim_start_matches('\u{feff}').split("\r\n").collect();
        // keys in each object's order (serde_json keeps them sorted), new ones after
        assert_eq!(lines[0], "id,kwh,start.place.name,tags,note,start.place");
        assert_eq!(lines[1], "1,-1.5,'=HYPERLINK(1),a;b,,");
        assert_eq!(lines[2], "2,,,,\"a, \"\"b\"\"\",");
    }

    #[test]
    fn a_formula_after_a_semicolon_or_a_line_break_is_only_shown() {
        for (text, out) in [
            ("x;=1+1;", "x;'=1+1;"),
            ("x; @a", "x; '@a"),
            ("x;\t=1", "x;'\t=1"),
            ("=1;+a;-b", "'=1;'+a;'-b"),
            ("x\n=1+1;", "\"x\n'=1+1;\""),
            ("x\r\n=1", "\"x\r\n'=1\""),
            ("x;\"=1+1;", "\"x;\"\"'=1+1;\""),
            ("x;-inf", "x;'-inf"),
            // nothing dangerous: as it was
            ("1;-2", "1;-2"),
            ("1; -2.5 ;+3;-1e-5", "1; -2.5 ;+3;-1e-5"),
            ("a;b; c=d;", "a;b; c=d;"),
            ("2026-11-16;2026-11-17", "2026-11-16;2026-11-17"),
            ("", ""),
        ] {
            assert_eq!(cell(text, false), out, "{text:?}");
        }
        assert_eq!(cell("-1.5", true), "-1.5");
        // a joined list goes the same way
        let out = rows(&[json!({ "days": [1, -2], "tags": ["a", "=1+1"] })], &Zones::default());
        assert_eq!(out, "\u{feff}days,tags\r\n1;-2,a;'=1+1\r\n");
    }

    #[test]
    fn sources_are_words() {
        let items = vec![json!({
            "id": "1",
            "sources": [
                { "kind": "smo", "label": "Data from SMO" },
                { "kind": "import", "site": "teslamate", "label": "Imported from TeslaMate" },
            ],
            "source_label": "Data from SMO; imported from TeslaMate",
        })];
        let out = rows(&items, &Zones::default());
        let lines: Vec<&str> = out.trim_start_matches('\u{feff}').split("\r\n").collect();
        assert_eq!(lines[0], "id,source_label,sources");
        assert_eq!(lines[1], "1,Data from SMO; imported from TeslaMate,smo;import:teslamate");
    }

    /// 2026-11-01T06:30:00Z: 1:30 in Chicago, which comes again an hour later.
    const FIRST: u64 = 1_793_514_600_000;
    const HOUR: u64 = 3_600_000;

    fn lines_of(out: &str) -> Vec<Vec<String>> {
        let lines = out.trim_start_matches('\u{feff}').split_terminator("\r\n");
        lines.map(|l| l.split(',').map(str::to_string).collect()).collect()
    }

    #[test]
    fn readable_times_follow_the_columns_there_were() {
        let chicago = Zones { car: Some(1), cars: [(1, tz::zone("America/Chicago"))].into(), ..Zones::default() };
        let items = [
            json!({ "duration_ms": HOUR, "end_ms": FIRST + HOUR, "note": "a", "start_ms": FIRST }),
            json!({ "duration_ms": null, "end_ms": null, "note": "b", "start_ms": FIRST + HOUR, "x": { "at_ms": 0 } }),
        ];
        let got = lines_of(&rows(&items, &chicago));
        // the old columns first, their names, order and values as they were; a length of time is no time
        assert_eq!(got[0].join(","), "duration_ms,end_ms,note,start_ms,x.at_ms,end_time,start_time,x.at_time");
        assert_eq!(got[1][..5].join(","), format!("{HOUR},{},a,{FIRST},", FIRST + HOUR));
        assert_eq!(got[2][..5].join(","), format!(",,b,{},0", FIRST + HOUR));
        // the repeated hour by its offset; an empty time an empty cell
        assert_eq!(got[1][5..], ["2026-11-01 01:30:00 -06:00", "2026-11-01 01:30:00 -05:00", ""]);
        assert_eq!(got[2][5..], ["", "2026-11-01 01:30:00 -06:00", ""]);
        // and each reads back as the moment beside it
        let back = chrono::DateTime::parse_from_str(&got[1][6], "%Y-%m-%d %H:%M:%S %:z").map(|t| t.timestamp_millis());
        assert_eq!(back.ok(), Some(FIRST as i64));
    }

    #[test]
    fn a_readable_time_is_in_the_accounts_zone_then_the_rows_then_the_cars_then_the_servers() {
        let said = |z: &Zones, item: Value| lines_of(&rows(&[item], z)).pop().and_then(|mut l| l.pop());
        let is = |at: &str| Some(format!("2026-11-01 {at}"));
        let mut z = Zones {
            account: None,
            car: None,
            cars: [(2, tz::zone("Europe/Berlin"))].into(),
            server: Some(tz::zone("Asia/Tokyo")),
        };
        let of = |car: Value| json!({ "at_ms": FIRST, "car": car });
        assert_eq!(said(&z, of(json!("c2"))), is("07:30:00 +01:00"));
        assert_eq!(said(&z, of(json!("c3"))), is("15:30:00 +09:00"), "a car the account does not see");
        assert_eq!(said(&z, of(Value::Null)), is("15:30:00 +09:00"));
        let zoned = json!({ "at_ms": FIRST, "car": "c2", "time_zone": "Asia/Kolkata" });
        assert_eq!(said(&z, zoned.clone()), is("12:00:00 +05:30"));
        z.account = Some(tz::zone("America/Chicago"));
        assert_eq!(said(&z, zoned), is("01:30:00 -05:00"));
        assert_eq!(said(&Zones::default(), of(json!("c2"))), is("06:30:00 UTC"), "none known");
    }

    #[test]
    fn only_moments_are_times_and_a_name_in_use_is_not_taken() {
        for c in ["start_ms", "t_ms", "start.at_ms", "scheduled_charge_start_ms", "left_ms", "since_ms", "next_ms"] {
            assert!(is_time(c), "{c}");
        }
        let lengths = [
            "duration_ms",
            "stop.avg_duration_ms",
            "gap_ms",
            "charging_ms",
            "plugged_ms",
            "awake_vehicle_bus_only_ms",
            "since_previous_ms",
            "last_took_ms",
            "time_driven_ms",
            "clock_skew_ms",
        ];
        for c in lengths.into_iter().chain(["start", "time_ms.driving", "ms"]) {
            assert!(!is_time(c), "{c}");
        }
        let columns = ["at_ms".to_string(), "at_time".to_string()];
        assert_eq!(readable_columns(&columns, is_time), [("at_time_text".to_string(), "at_ms".to_string())]);
    }

    #[test]
    fn columns_say_their_time_and_no_field() {
        let values = json!({ "UI_wait_since_ms": [5], "soc_pct": [null] });
        let out = columns(&[json!(FIRST)], values.as_object().unwrap_or(&Map::new()), &Zones::default());
        let got = lines_of(&out);
        assert_eq!(got[0].last().map(String::as_str), Some("t_time"));
        assert_eq!((got[0].len(), got[1].last().map(String::as_str)), (4, Some("2026-11-01 06:30:00 UTC")));
    }

    #[tokio::test]
    async fn a_streamed_csv_has_the_same_readable_times() {
        let rows: Vec<Value> = (0..1000).map(|i| json!({ "at_ms": FIRST + i, "gap_ms": 1, "t": null })).collect();
        let res = stream_from("x", &Zones::default(), &["t"], move |row| {
            for r in rows {
                assert!(row(r));
            }
            Ok(())
        });
        let body = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap_or_default();
        let got = lines_of(&String::from_utf8_lossy(&body));
        assert_eq!((got.len(), got[0].join(",").as_str()), (1001, "at_ms,gap_ms,t,at_time,t_time"));
        assert_eq!(got[1000].join(","), format!("{},1,,2026-11-01 06:30:00 UTC,", FIRST + 999));
    }
}
