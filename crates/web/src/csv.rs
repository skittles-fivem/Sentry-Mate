//! CSV answers (docs/ui-api.md, "CSV"): a UTF-8 byte order mark, a header row, nested fields as dotted columns
//! (`start.place.name`), lists of plain values joined with `;` (an origin in `sources` as `smo`, `tesla_api` or
//! `import:teslamate`), null as an empty cell, `Content-Disposition: attachment`. Text starting with `=`, `+`, `-`,
//! `@`, a tab or a carriage return gets a leading `'` so a spreadsheet shows it instead of running it, and so does such
//! a piece after a `;` or a line break inside text (where the list separator is `;`, a spreadsheet cuts there); numbers
//! are written as they are.
//!
//! A CSV answer carries every matching row, not one page: a handler that answers CSV gathers them all first.

use crate::error::{ApiError, ApiResult};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value};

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

/// Rows of objects as CSV text (with the byte order mark). Columns in the order they first appear.
pub fn rows(items: &[Value]) -> String {
    let mut columns: Vec<String> = Vec::new();
    let mut index = std::collections::HashMap::new();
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
    let mut out = String::from("\u{feff}");
    out.push_str(&columns.iter().map(|c| cell(c, false)).collect::<Vec<_>>().join(","));
    out.push_str("\r\n");
    for (row, item) in flat_rows {
        let line: Vec<String> = columns
            .iter()
            .map(|c| {
                let text = row.get(c).and_then(Value::as_str).unwrap_or("");
                cell(text, is_number_at(item, c))
            })
            .collect();
        out.push_str(&line.join(","));
        out.push_str("\r\n");
    }
    out
}

fn is_number_at(item: &Value, dotted: &str) -> bool {
    let mut v = item;
    for part in dotted.split('.') {
        match v.get(part) {
            Some(x) => v = x,
            None => return false,
        }
    }
    v.is_number()
}

/// Columns (`{ t_ms: [], values: { field: [] } }`) as CSV: one row per `t_ms`.
pub fn columns(t_ms: &[Value], values: &Map<String, Value>) -> String {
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
    rows(&items)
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
/// are the first row's (in its order), a value another row has under a new name is left out.
pub fn stream<T: serde::Serialize + Send + 'static>(name: &str, rows: Vec<T>) -> Response {
    stream_from(name, move |row| {
        for r in &rows {
            if !row(serde_json::to_value(r).unwrap_or(Value::Null)) {
                break;
            }
        }
        Ok(())
    })
}

/// As [`stream`], with the rows `read` gives one by one (it stops once it is told false: the download was
/// cancelled). When `read` fails the download breaks off: it never passes for a whole one.
pub fn stream_from(
    name: &str,
    read: impl FnOnce(&mut dyn FnMut(Value) -> bool) -> std::io::Result<()> + Send + 'static,
) -> Response {
    use crate::heavy::{STALLED, Sent, send_within};
    const CHUNK: usize = 256;
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<bytes::Bytes, std::io::Error>>(4);
    tokio::task::spawn_blocking(move || {
        let mut columns: Vec<String> = Vec::new();
        let mut out = String::from("\u{feff}");
        let (mut i, mut gone, mut stalled) = (0usize, false, false);
        let done = read(&mut |item: Value| {
            let mut flat = Vec::new();
            flatten("", &item, &mut flat);
            if i == 0 {
                columns = flat.iter().map(|(k, _)| k.clone()).collect();
                out.push_str(&columns.iter().map(|c| cell(c, false)).collect::<Vec<_>>().join(","));
                out.push_str("\r\n");
            }
            let values: std::collections::HashMap<String, String> = flat.into_iter().collect();
            let line: Vec<String> = columns
                .iter()
                .map(|c| cell(values.get(c).map_or("", String::as_str), is_number_at(&item, c)))
                .collect();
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
        return Ok(response(name, rows(items)));
    }
    if let (Some(t), Some(v)) =
        (answer.get("t_ms").and_then(Value::as_array), answer.get("values").and_then(Value::as_object))
    {
        return Ok(response(name, columns(t, v)));
    }
    Err(ApiError::bad_input("format", "CSV is offered for lists and columns only."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dotted_columns_lists_and_formula_guard() {
        let items = vec![
            json!({ "id": "1", "start": { "place": { "name": "=HYPERLINK(1)" } }, "tags": ["a", "b"], "kwh": -1.5 }),
            json!({ "id": "2", "start": { "place": null }, "tags": [], "kwh": null, "note": "a, \"b\"" }),
        ];
        let out = rows(&items);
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
        let out = rows(&[json!({ "days": [1, -2], "tags": ["a", "=1+1"] })]);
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
        let out = rows(&items);
        let lines: Vec<&str> = out.trim_start_matches('\u{feff}').split("\r\n").collect();
        assert_eq!(lines[0], "id,source_label,sources");
        assert_eq!(lines[1], "1,Data from SMO; imported from TeslaMate,smo;import:teslamate");
    }
}
