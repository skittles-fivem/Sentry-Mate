//! Logs and trust: a car's uploaded CAN logs, newest first, with their check results and what was decoded from each
//! (`/cars/{car}/logs?from_ms=&to_ms=&limit=&after=`, CSV too), over the engine's [`engine::query::system::logs`].
//! Admin-only reads (the guard's list); a hidden car answers as an unknown one.
//!
//! A row: `{ name, key, start_ms, result: "verified" | "unsigned" | "failed" | "could_not_sign" | "waiting", reason,
//! used, override_use, unsigned_kind, before_first_signed, arrived_ms, decoded: "decoded" | "left_out" | "not_yet",
//! samples, dropped, buses, data_from_ms, data_to_ms, decoded_ms, trimmed: null | { ms, bytes, frames_before,
//! frames_after } }`. `trimmed`: an old log cut down to the messages Sentry Mate can identify (the setting `can_trim`);
//! its result and `size_bytes` stay the original's. A period filters by the log's start (from its
//! name). `unsigned_kind`: why a log without a signature has none (`no_sidecar`, `no_integrity`, `signed_false`,
//! `could_not_sign`, `unknown`), `null` for a signed (or badly signed) one.
//!
//! The owner's word on unsigned logs of a paired car (docs/security.md, "Pairing and the owner's word"):
//! `GET /cars/{car}/logs/unsigned` counts what can be used and lists the newest; `POST /cars/{car}/logs/use-unsigned`
//! `{ names | all: true, before_first_signed?, confirm_password, code? }` uses those that failed only for being
//! unsigned (any other name is `422` on `names`, nothing changes), `DELETE` the same route with the same body stops
//! using them. Both ask the admin's password (and two-step code) again and are recorded in the audit log; then the
//! car's logs are compared with what was recorded ([`Engine::reconcile`]), so those changed are decoded again (or
//! left out again) and the windows they are in rebuilt.

use super::now::{answer, failed, list_answer, period};
use crate::accounts_admin::{confirm_code, confirm_password};
use crate::ctx::{Admin, target};
use crate::heavy::{self, Sent};
use crate::{ApiError, ApiResult, AppState, CarParam, JsonBody, Params, Viewer};
use axum::Json;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use engine::Engine;
use engine::query as q;
use ingest::judge::Pick;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

/// Names one request may give.
pub const NAMES_MAX: usize = 100_000;
/// The refused names a `422` lists (it says how many there are).
const REFUSED_SHOWN: usize = 10;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/cars/{car}/logs", get(logs))
        .route("/api/v1/cars/{car}/logs/unsigned", get(unsigned))
        .route("/api/v1/cars/{car}/logs/use-unsigned", post(use_unsigned).delete(stop_using))
        .route("/api/v1/cars/{car}/logs/totals", get(totals))
        .route("/api/v1/cars/{car}/logs/files/{name}", get(file))
        .route("/api/v1/cars/{car}/logs/window", get(window))
}

/// The list's filters: `key=` (one CAN key of the car), `result=`, `q=` (text in the name or key).
fn filter_of(p: &Params) -> ApiResult<q::system::LogFilter> {
    Ok(q::system::LogFilter {
        key: p.text("key", 200)?.map(str::to_string),
        result: p.one_of("result", &RESULTS)?.map(str::to_string),
        q: p.text("q", 100)?.map(str::to_string),
    })
}

const RESULTS: [&str; 5] = ["verified", "unsigned", "failed", "could_not_sign", "waiting"];

async fn logs(State(app): State<AppState>, CarParam(car): CarParam, p: Params) -> ApiResult<Response> {
    let per = period(&p)?;
    let f = filter_of(&p)?;
    list_answer(&app, &p, "logs", move |e, pg| q::system::logs_where(e, car, &per, &f, pg)).await
}

async fn totals(State(app): State<AppState>, CarParam(car): CarParam, p: Params) -> ApiResult<Response> {
    let per = period(&p)?;
    let f = filter_of(&p)?;
    answer(&app, &p, "logs-totals", move |e| q::system::log_totals(e, car, &per, &f)).await
}

async fn unsigned(State(app): State<AppState>, CarParam(car): CarParam, p: Params) -> ApiResult<Response> {
    answer(&app, &p, "logs-unsigned", move |e| q::system::unsigned_logs(e, car)).await
}

async fn use_unsigned(
    State(app): State<AppState>,
    Admin(v): Admin,
    CarParam(car): CarParam,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    change(app, v, car, headers, body, true).await
}

async fn stop_using(
    State(app): State<AppState>,
    Admin(v): Admin,
    CarParam(car): CarParam,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    change(app, v, car, headers, body, false).await
}

/// What the body asks for.
fn pick_of(body: &JsonBody) -> ApiResult<Pick> {
    let all = body.bool("all")?.unwrap_or(false);
    let before = body.bool("before_first_signed")?;
    let names = match body.get("names") {
        None | Some(Value::Null) => None,
        Some(Value::Array(a)) => {
            if a.len() > NAMES_MAX {
                return Err(ApiError::bad_input("names", &format!("At most {NAMES_MAX} names at a time.")));
            }
            let mut out = Vec::with_capacity(a.len());
            for n in a {
                let Some(s) = n.as_str() else {
                    return Err(ApiError::bad_input("names", "A list of log names."));
                };
                out.push(s.to_string());
            }
            Some(out)
        }
        Some(_) => return Err(ApiError::bad_input("names", "A list of log names.")),
    };
    match (names, all) {
        (Some(_), true) => Err(ApiError::bad_input("names", "Either names or all, not both.")),
        (None, false) => Err(ApiError::bad_input("names", "Name the logs, or say all: true.")),
        (Some(n), false) if n.is_empty() => Err(ApiError::bad_input("names", "Name at least one log.")),
        (Some(_), false) if before.is_some() => Err(ApiError::bad_input("before_first_signed", "Only with all: true.")),
        (Some(n), false) => Ok(Pick::Names(n)),
        (None, true) => Ok(Pick::All { before_first_signed: before.unwrap_or(false) }),
    }
}

fn logs_word(n: usize) -> String {
    if n == 1 { "1 unsigned CAN log".into() } else { format!("{n} unsigned CAN logs") }
}

async fn change(
    app: AppState,
    v: Viewer,
    car: model::CarId,
    headers: HeaderMap,
    body: JsonBody,
    on: bool,
) -> ApiResult<Json<Value>> {
    body.only(&["names", "all", "before_first_signed", "confirm_password", "code"])?;
    let pick = pick_of(&body)?;
    let password = confirm_password(Some(&body), &headers)?;
    let code = confirm_code(Some(&body), &headers)?;
    let v2 = v.clone();
    app.blocking(move |app| Ok(app.accounts.confirm(v2.signed_in(), &password, code.as_deref())?)).await?;
    let e = app.service::<Engine>()?;
    let keys = {
        let e = e.clone();
        app.blocking(move |_| {
            let c = e.db().car(car).map_err(ApiError::server)?.ok_or_else(|| ApiError::not_found("no_such_car"))?;
            Ok(c.vehicle_keys.clone())
        })
        .await?
    };
    // each key's part of the ask: names go to the key they name (a name of no key of this car is refused)
    let mut parts: Vec<(String, Pick)> = Vec::new();
    let mut refused: Vec<(String, String)> = Vec::new();
    match &pick {
        Pick::All { .. } => parts.extend(keys.iter().map(|k| (k.clone(), pick.clone()))),
        Pick::Names(names) => {
            let mut by_key: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for n in names {
                match trust::LogName::parse(n).filter(|l| !l.sidecar) {
                    Some(l) if keys.iter().any(|k| k == l.vehicle_key) => {
                        by_key.entry(l.vehicle_key.to_string()).or_default().push(n.clone())
                    }
                    _ => refused.push((n.clone(), "not a log of this car".into())),
                }
            }
            parts.extend(by_key.into_iter().map(|(k, n)| (k, Pick::Names(n))));
        }
    }
    // looked at first, every key: refused anywhere, nothing changes anywhere
    for (key, p) in &parts {
        let out = e.judge().use_unsigned(key, p, on, false).await.map_err(ApiError::server)?;
        refused.extend(out.refused);
    }
    if !refused.is_empty() {
        refused.sort();
        let n = refused.len();
        let listed: Vec<String> =
            refused.iter().take(REFUSED_SHOWN).map(|(name, why)| format!("{name} ({why})")).collect();
        let more = if n > REFUSED_SHOWN { format!(" and {} more", n - REFUSED_SHOWN) } else { String::new() };
        let what = if on {
            "only a log that failed its check for being unsigned can be used"
        } else {
            "not a log of this car"
        };
        let logs = if n == 1 { "1 of these logs".to_string() } else { format!("{n} of these logs") };
        let msg = format!("{logs}: {what}, and nothing was changed: {}{more}.", listed.join(", "));
        return Err(ApiError::invalid("names", &msg));
    }
    let mut changed: Vec<String> = Vec::new();
    let mut kinds: BTreeMap<&'static str, u64> = BTreeMap::new();
    // a key whose records can't be written ends it, told below: what was changed for the keys before it stays, so it
    // is taken into the history and recorded first
    let mut failed = None;
    for (key, p) in &parts {
        match e.judge().use_unsigned(key, p, on, true).await {
            Ok(out) => {
                for (name, r) in out.changed {
                    *kinds.entry(r.unsigned_kind().unwrap_or("unknown")).or_default() += 1;
                    changed.push(name);
                }
            }
            Err(e) => {
                failed = Some(e);
                break;
            }
        }
    }
    if let Some(e) = failed.take_if(|_| changed.is_empty()) {
        return Err(ApiError::server(e));
    }
    if changed.is_empty() {
        // nothing was as asked to change: nothing to record
        v.mark_audited();
    } else {
        // the car's logs compared with what was recorded: those changed are decoded (or left out) again, and the
        // windows they are in rebuilt, joined where they meet
        e.reconcile(Some(car));
        let which: Vec<String> = kinds.iter().map(|(k, n)| format!("{n} {}", kind_words(k))).collect();
        let whose = app.car_name(car);
        let summary = if on {
            format!(
                "Used {} of {whose} that had failed their check only for being unsigned ({}); bad and other-key logs are never used",
                logs_word(changed.len()),
                which.join(", ")
            )
        } else {
            format!("Stopped using {} of {whose} ({})", logs_word(changed.len()), which.join(", "))
        };
        let code = if on { "can-logs-unsigned-used" } else { "can-logs-unsigned-stopped" };
        v.audit(&app, code, Some(&target("car", Some(car), "")), &summary).await?;
    }
    if let Some(e) = failed {
        return Err(ApiError::server(e));
    }
    changed.sort();
    Ok(Json(json!({ "changed": changed.len(), "kinds": kinds, "names": changed })))
}

/// A kind in the audit log's words.
fn kind_words(k: &str) -> &'static str {
    match k {
        "no_sidecar" => "with no sidecar",
        "no_integrity" => "from before the app signed logs",
        "signed_false" => "the app said were not signed",
        "could_not_sign" => "the app could not sign",
        _ => "of a kind not known",
    }
}

// ---------------------------------------------------------------- downloads

/// Downloads of CAN logs need the export permission besides an admin's (every admin has it).
fn may_export(v: &Viewer) -> ApiResult<()> {
    if v.is_admin() && v.role().may(accounts::Permission::Export) { Ok(()) } else { Err(ApiError::admin_only()) }
}

fn safe_name(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '-' }).collect()
}

pub(crate) fn attachment(mut res: Response, content_type: &'static str, name: &str) -> Response {
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{}\"", safe_name(name))) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

/// Bytes about this big go out at a time.
const CHUNK: usize = 64 * 1024;

/// A body written on a blocking thread a piece at a time as it is sent: `produce` gets a sink that takes bytes and
/// says false once the download went away. It runs with a cancel flag ([`engine::query::decoding::with_cancel`]) set
/// as soon as the download goes away, so a log being unpacked between two pieces stops too. A client that is there but
/// takes nothing for [`heavy::STALLED`] (a paused download) ends it too: `produce` and what it holds (its turn) go, and
/// the body breaks off for whoever reads on, never passing for a whole one.
pub(crate) fn streamed(produce: impl FnOnce(&mut dyn FnMut(&[u8]) -> bool) + Send + 'static) -> Response {
    streamed_within(heavy::STALLED, produce)
}

/// [`streamed`], given up once nothing was taken for `wait`.
fn streamed_within(wait: Duration, produce: impl FnOnce(&mut dyn FnMut(&[u8]) -> bool) + Send + 'static) -> Response {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<bytes::Bytes, std::io::Error>>(4);
    let flag = std::sync::Arc::new(AtomicBool::new(false));
    let watch = {
        let (tx, flag) = (tx.clone(), flag.clone());
        tokio::spawn(async move {
            tx.closed().await;
            flag.store(true, Ordering::Relaxed);
        })
    };
    tokio::task::spawn_blocking(move || {
        let mut buf: Vec<u8> = Vec::with_capacity(CHUNK + 1024);
        let mut gone = false;
        let mut stalled = false;
        let seen = flag.clone();
        let mut sink = |b: &[u8]| {
            if gone || seen.load(Ordering::Relaxed) {
                gone = true;
                return false;
            }
            buf.extend_from_slice(b);
            if buf.len() >= CHUNK {
                let sent = heavy::send_within(&tx, Ok(bytes::Bytes::from(std::mem::take(&mut buf))), wait);
                stalled = sent == Sent::Stalled;
                gone = sent != Sent::Yes;
            }
            !gone
        };
        engine::query::decoding::with_cancel(flag, || produce(&mut sink));
        // the watcher's hold on the channel goes, so the body ends
        watch.abort();
        if !gone && !buf.is_empty() {
            stalled = heavy::send_within(&tx, Ok(bytes::Bytes::from(buf)), wait) == Sent::Stalled;
        }
        if stalled {
            // (the pieces still waiting go out if the client reads on, then this: no thread waits for it meanwhile)
            tokio::spawn(async move {
                let _ = tx.send(Err(std::io::Error::other("the download stood still for too long"))).await;
            });
        }
    });
    axum::body::Body::from_stream(crate::csv::Chunks(rx)).into_response()
}

/// The first line of a trimmed log's candump text.
const TRIMMED_LINE: &[u8] =
    b"# trimmed by Sentry Mate: messages it can't identify were removed; not the signed original\n";

/// One stored log of the car: `?as=log` (default: the `.log.xz` exactly as uploaded), `candump` (its frames as
/// candump text, streamed) or `sidecar` (its `.json`). A trimmed log is never handed out as the original: its file is
/// named `<name>.trimmed.log.xz`, and its text says so in its first line. Admins with the export permission; recorded
/// in the audit log.
async fn file(
    State(app): State<AppState>,
    Admin(v): Admin,
    CarParam(car): CarParam,
    Path(path): Path<HashMap<String, String>>,
    p: Params,
) -> ApiResult<Response> {
    may_export(&v)?;
    let how = p.one_of("as", &["log", "candump", "sidecar"])?.unwrap_or("log");
    let name = path.get("name").cloned().unwrap_or_default();
    let e = app.service::<Engine>()?;
    let keys = {
        let e = e.clone();
        app.blocking(move |_| {
            let c = e.db().car(car).map_err(ApiError::server)?.ok_or_else(|| ApiError::not_found("no_such_car"))?;
            Ok(c.vehicle_keys.clone())
        })
        .await?
    };
    match trust::LogName::parse(&name).filter(|l| !l.sidecar) {
        Some(l) if keys.iter().any(|k| k == l.vehicle_key) => {}
        _ => return Err(ApiError::not_found("no_such_log")),
    }
    let wanted = if how == "sidecar" { format!("{name}.json") } else { name.clone() };
    let Some(bytes) = e.store().read(&wanted).await.map_err(ApiError::server)? else {
        return Err(ApiError::not_found(if how == "sidecar" { "no_sidecar" } else { "no_such_log" }));
    };
    let trimmed = how != "sidecar" && {
        let (e, name) = (e.clone(), name.clone());
        app.blocking(move |_| e.store().trimmed(&name).map(|t| t.is_some()).map_err(ApiError::server)).await?
    };
    let words = match how {
        "candump" if trimmed => "as candump text, trimmed: not the signed original",
        "candump" => "as candump text",
        "sidecar" => "its sidecar",
        _ if trimmed => "trimmed: not the signed original",
        _ => "as uploaded",
    };
    // the turn first: a download refused for being one too many (429, 503) is not in the audit log
    let turn = if how == "candump" { Some(app.heavy.download_turn(v.id()).await?) } else { None };
    let summary = format!("Downloaded the CAN log {name} of {} ({words})", app.car_name(car));
    v.audit(&app, "can-log-downloaded", Some(&target("car", Some(car), "")), &summary).await?;
    let mut base = name.strip_suffix(".log.xz").unwrap_or(&name).to_string();
    if trimmed {
        base.push_str(".trimmed");
    }
    Ok(match how {
        "sidecar" => attachment(bytes.to_vec().into_response(), "application/json", &format!("{name}.json")),
        "candump" => {
            let res = streamed(move |sink| {
                let _turn = turn;
                let mut gone = trimmed && !sink(TRIMMED_LINE);
                let r = logfmt::read_log_while(&bytes, logfmt::Limits::default(), |l| {
                    gone = gone || !(sink(l) && sink(b"\n"));
                    !gone
                });
                // a log that could not be read to its end says so at its end, never passes for a whole one
                match r {
                    _ if gone => {}
                    Err(err) => {
                        let _ = sink(format!("# stopped: the log could not be read further: {err}\n").as_bytes());
                    }
                    Ok(s) if s.truncated => {
                        let _ = sink(b"# truncated: the log is longer than one download reads\n");
                    }
                    Ok(_) => {}
                }
            });
            attachment(res, "text/plain; charset=utf-8", &format!("{base}.log"))
        }
        _ => attachment(bytes.to_vec().into_response(), "application/x-xz", &format!("{base}.log.xz")),
    })
}

/// What one CAN key recorded between `from_ms` and `to_ms` (at most 6 hours): `?key=&from_ms=&to_ms=&as=raw|signals`,
/// raw frames as candump text (every id the logs still hold, those the car's DBC does not know marked `UNKNOWN`) or decoded
/// signals as CSV, streamed as it is read ([`q::can_window`]). Admins with the export permission; recorded in the audit log.
async fn window(
    State(app): State<AppState>,
    Admin(v): Admin,
    CarParam(car): CarParam,
    p: Params,
) -> ApiResult<Response> {
    may_export(&v)?;
    let key = p.text("key", 200)?.ok_or_else(|| ApiError::bad_input("key", "Name the CAN key."))?.to_string();
    let a =
        p.uint("from_ms", 0, crate::query::MAX_MS)?.ok_or_else(|| ApiError::bad_input("from_ms", "Give the start."))?;
    let b = p.uint("to_ms", 0, crate::query::MAX_MS)?.ok_or_else(|| ApiError::bad_input("to_ms", "Give the end."))?;
    if b <= a {
        return Err(ApiError::bad_input("to_ms", "Must be after from_ms."));
    }
    if b - a > q::can_window::MAX_WINDOW_MS {
        return Err(ApiError::invalid("to_ms", "A window is at most 6 hours long."));
    }
    let how = match p.one_of("as", &["raw", "signals"])?.unwrap_or("raw") {
        "signals" => q::can_window::As::Signals,
        _ => q::can_window::As::Raw,
    };
    let e = app.service::<Engine>()?;
    // the key is checked (and its logs found) before anything is sent: a wrong key is an answer, not a cut file
    let n = {
        let (e, key) = (e.clone(), key.clone());
        app.blocking(move |_| q::can_window::logs_of(&e, car, &key, a, b).map(|l| l.len()).map_err(failed)).await?
    };
    let what = if how == q::can_window::As::Raw { "raw frames" } else { "decoded signals" };
    let summary = format!(
        "Downloaded what CAN key {key} of {} recorded from {a} to {b} (ms), as {what} ({n} logs looked at)",
        app.car_name(car)
    );
    // the turn first: a download refused for being one too many (429, 503) is not in the audit log
    let turn = app.heavy.download_turn(v.id()).await?;
    v.audit(&app, "can-window-downloaded", Some(&target("car", Some(car), "")), &summary).await?;
    let short: String = key.chars().take(16).collect();
    let z = crate::prefs::account_zone(&app, v.id());
    let res = streamed(move |sink| {
        let _turn = turn;
        if let Err(err) = q::can_window::write(&e.for_viewer(z.as_deref()), car, &key, a, b, how, sink) {
            let _ = sink(format!("# stopped: {err}\n").as_bytes());
        }
    });
    Ok(match how {
        q::can_window::As::Raw => attachment(res, "text/plain; charset=utf-8", &format!("can-{short}-{a}-{b}.log")),
        q::can_window::As::Signals => {
            attachment(res, "text/csv; charset=utf-8", &format!("can-{short}-{a}-{b}-signals.csv"))
        }
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
    use super::*;

    /// A download whose client is there but reads nothing (paused) ends by itself and gives its turn back, and breaks
    /// off when it is read on: it never passes for a whole file.
    #[tokio::test]
    async fn a_download_nobody_reads_gives_its_turn_back_and_breaks_off() {
        let h = heavy::Heavy::new(1, Duration::from_secs(20));
        let turn = h.download_turn(1).await.unwrap();
        let res = streamed_within(Duration::from_millis(50), move |sink| {
            let _turn = turn;
            while sink(&[b'x'; 1024]) {}
        });
        assert!(h.download_turn(2).await.is_ok(), "a download nobody reads kept its turn");
        assert!(axum::body::to_bytes(res.into_body(), usize::MAX).await.is_err(), "it passed for a whole one");
    }

    /// One that is read to its end is whole.
    #[tokio::test]
    async fn a_download_that_is_read_is_whole() {
        let res = streamed_within(Duration::from_secs(20), |sink| {
            for _ in 0..1000 {
                assert!(sink(&[b'x'; 1024]));
            }
        });
        let body = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
        assert_eq!(body.len(), 1000 * 1024);
    }
}
