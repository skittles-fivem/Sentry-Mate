//! Restoring from an export file from the first page (docs/ui-api.md, `/setup/restore` and "Restore uploads"). The
//! browser sends the file's first 64 KiB with the recovery key (`POST`): the header and the key are checked before
//! a byte of the body comes. Then the chunks (`PATCH`), each opened and read into the staging folder as it arrives
//! ([`moving::Import::feed`]), so nothing is stored twice. After the last byte the import is ready, and the program
//! switches to it and starts again (`import_ready` in the binary).
//!
//! | Route | Who | What |
//! |---|---|---|
//! | `POST /setup/restore` | the claim | `{ name, size, recovery_key, header }`: the SetupJob (201), or the same file's (200) |
//! | `PATCH /setup/restore` | the claim | the next chunk (`Upload-Offset`, `Upload-Length`, `Upload-SHA256` optional) |
//!
//! `GET`/`DELETE /setup/job` show and give up a restore too ([`job`], [`give_up`]). One restore at a time: the open
//! import lives in [`crate::moving::MoveSite`]'s [`Slot`].

use crate::ctx::read_body;
use crate::error::{ApiError, ApiResult, Fields};
use crate::moving::{claimed, site};
use crate::resources::imports::{CHUNK_MAX, header_u64, sha_header_opt};
use crate::server::Conn;
use crate::{AppState, JsonBody};
use axum::Json;
use axum::extract::{Extension, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use zeroize::Zeroizing;

/// The largest export file a restore takes (64 TB).
pub const MAX_EXPORT: u64 = 64 << 40;
/// The first bytes of the file the `POST` sends (or all of it, when smaller).
pub const HEAD_BYTES: u64 = 65_536;
const UPLOAD_URL: &str = "/api/v1/setup/restore";

/// The restore being uploaded, if any (one at a time).
#[derive(Default)]
pub struct Slot {
    open: Mutex<Option<Restore>>,
    /// A chunk is being stored: another one meanwhile is `409 wrong_offset`.
    storing: AtomicBool,
    /// Where the upload is, readable while a chunk is being stored.
    received: AtomicU64,
}

impl Slot {
    fn lock(&self) -> MutexGuard<'_, Option<Restore>> {
        self.open.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The import reading a restore's file: a sealed export's, or a plain one's.
pub(crate) enum Feed {
    Sealed(moving::Import<'static>),
    Plain(moving::plain_import::PlainImport<'static>),
}

impl Feed {
    fn phase(&self) -> moving::import::Phase {
        match self {
            Feed::Sealed(i) => i.phase(),
            Feed::Plain(i) => i.phase(),
        }
    }

    fn received(&self) -> u64 {
        match self {
            Feed::Sealed(i) => i.received(),
            Feed::Plain(i) => i.received(),
        }
    }

    fn files_done(&self) -> u64 {
        match self {
            Feed::Sealed(i) => i.progress().files_done,
            Feed::Plain(i) => i.files_done(),
        }
    }
}

/// One restore: the export file, the import reading it, and how it went.
pub(crate) struct Restore {
    id: String,
    name: String,
    size: u64,
    prefix_sha256: String,
    started_ms: u64,
    files_total: u64,
    /// `None` once it failed, or after a fault of this server (a `POST` of the same file opens it again).
    import: Option<Feed>,
    /// A plain export's: the first admin's name and password hash (kept in memory only: a `POST` of the same file
    /// after a restart gives them again).
    admin: Option<(String, Zeroizing<String>)>,
    /// The problem it failed with (the file is at fault, or no space): nothing of it is kept.
    failed: Option<Value>,
    received: u64,
    files_done: u64,
    /// When this server began taking its chunks, and from which byte (for the speed).
    since: Option<(u64, u64)>,
    bytes_per_s: Option<u64>,
}

/// Holds [`Slot::storing`] while a chunk is stored.
struct Storing<'a>(&'a AtomicBool);

impl Drop for Storing<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

fn wrong_offset(at: u64) -> ApiError {
    ApiError::new(409, "wrong_offset", format!("The server holds the file up to byte {at}; send from there."))
        .with("offset", at)
        .header(http::HeaderName::from_static("upload-offset"), &at.to_string())
}

fn problem(code: &str, message: &str) -> Value {
    json!({ "code": code, "message": message, "retry_ms": null })
}

/// The problem of a restore that is checked, but whose switch the server refused (`why`): it waits, whole.
fn switch_refused(why: &str) -> Value {
    let said = format!(
        "The file is checked, but this server could not switch to its data: {why}. It tries again by itself once that is out of the way; or give the restore up."
    );
    problem("switch_refused", &said)
}

/// The problem of a restore the file (or the disk) ended: `None` for a fault of this server.
fn failure(e: &moving::Error) -> Option<Value> {
    let code = match e {
        moving::Error::CutShort { .. } => "export_cut_short",
        moving::Error::NoSpace { .. } => "no_space",
        e if e.is_the_file() => "export_damaged",
        _ => return None,
    };
    Some(problem(code, &e.to_string()))
}

/// The SetupJob of a restore.
#[allow(clippy::too_many_arguments)]
fn view(
    id: &str,
    state: &str,
    started_ms: Option<u64>,
    name: &str,
    size: u64,
    received: u64,
    files: (u64, u64),
    speed: Option<u64>,
    problem: Option<Value>,
    result: Option<Value>,
    plain: bool,
) -> Value {
    let eta = speed.filter(|&b| b > 0 && state == "uploading").map(|b| size.saturating_sub(received).div_ceil(b));
    json!({
        "id": id,
        "kind": "restore",
        "export_kind": if plain { moving::plain::KIND } else { "sealed" },
        "state": state,
        "started_ms": started_ms,
        "from": null,
        "file_name": name,
        "size": size,
        "received": received,
        "progress": { "round": 1, "files_done": files.0, "files_total": files.1, "bytes_done": received,
                      "bytes_total": size, "cars_done": null, "cars_total": null,
                      "bytes_per_s": speed.filter(|_| state == "uploading"), "eta_s": eta },
        "problem": problem,
        "result": result,
        "skipped": [],
        "log": [],
    })
}

/// A restore held here, as a SetupJob (`None`: it is gone, cancelled outside the web pages).
fn view_of(app: &AppState, s: &crate::moving::MoveSite, r: &Restore) -> Option<Value> {
    let (state, problem, result) = if let Some(p) = &r.failed {
        ("failed", Some(p.clone()), None)
    } else {
        match moving::import::pending(&s.data, &s.keys) {
            moving::Pending::Reading { .. } if r.received >= r.size => ("checking", None, None),
            moving::Pending::Reading { .. } => ("uploading", None, None),
            moving::Pending::Ready { .. } => match moving::import::staged(&s.data, &s.keys).and_then(|st| st.refused) {
                Some(why) => ("stopped", Some(switch_refused(&why)), None),
                None => ("checking", None, None),
            },
            moving::Pending::Switching => ("switching", None, None),
            moving::Pending::Unreadable => {
                ("failed", Some(problem("unreadable", "The restore's state on this server can't be read.")), None)
            }
            moving::Pending::None => {
                let done = moving::import::imported_note(&s.data, &app.vault).filter(|n| n.export_id == r.id)?;
                ("done", None, Some(result_of(app, s, &done)))
            }
        }
    };
    Some(view(
        &r.id,
        state,
        Some(r.started_ms),
        &r.name,
        r.size,
        r.received,
        (r.files_done, r.files_total),
        r.bytes_per_s,
        problem,
        result,
        r.admin.is_some(),
    ))
}

/// The `result` of a restore that is done.
fn result_of(app: &AppState, s: &crate::moving::MoveSite, n: &moving::import::Imported) -> Value {
    let cars = app.service::<engine::Engine>().ok().and_then(|e| engine::query::all_cars(&e).ok()).map(|c| c.len());
    let mut r = json!({ "at_ms": n.at_ms, "from": null, "file_name": n.name, "forced": false, "same_machine": false,
            "accounts": app.accounts.count(), "cars": cars, "cert_sha256": cert_sha256(&s.data) });
    if n.kind == moving::plain::KIND {
        // the first admin made at the restore, and this server's own recovery key while its file is there (shown as
        // a fresh start shows it, to the browser that holds the claim)
        let admin = app
            .accounts
            .list(None, usize::MAX)
            .into_iter()
            .find(|a| a.role == accounts::Role::Admin && !a.password_needed);
        let key = moving::import::recovery_from_file(&s.recovery_file());
        r["kind"] = json!(moving::plain::KIND);
        r["admin"] = json!(admin.map(|a| a.name));
        r["add_again"] = json!(n.add_again);
        r["recovery_key"] = json!(key.as_ref().map(|k| k.as_str()));
    }
    r
}

/// SHA-256 of the upload port's certificate (`tls/cert.pem`, the first one in it), lowercase hex.
pub(crate) fn cert_sha256(data: &std::path::Path) -> Option<String> {
    use base64::Engine as _;
    let pem = std::fs::read_to_string(data.join("tls").join("cert.pem")).ok()?;
    let body = pem.split("-----BEGIN CERTIFICATE-----").nth(1)?.split("-----END CERTIFICATE-----").next()?;
    let b64: String = body.chars().filter(|c| !c.is_whitespace()).collect();
    let der = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    Some(hex::encode(Sha256::digest(der)))
}

/// The restore under way here as a SetupJob: the one held here, else one staged before a restart, else one this
/// data folder took (`done`). `None`: there is none.
pub(crate) fn job(app: &AppState, s: &crate::moving::MoveSite) -> ApiResult<Option<Value>> {
    let held = s.restore.lock();
    if let Some(r) = held.as_ref()
        && let Some(v) = view_of(app, s, r)
    {
        return Ok(Some(v));
    }
    drop(held);
    if let Some(st) = moving::import::staged(&s.data, &s.keys) {
        let state = match st.phase {
            moving::import::Phase::Reading => "uploading",
            moving::import::Phase::Ready if st.refused.is_some() => "stopped",
            moving::import::Phase::Ready => "checking",
            moving::import::Phase::Switching => "switching",
        };
        let problem = st.refused.as_deref().map(switch_refused);
        let started = (st.started_ms > 0).then_some(st.started_ms);
        let files = (st.files_done, st.files);
        let v =
            view(&st.export_id, state, started, &st.name, st.size, st.received, files, None, problem, None, st.plain);
        return Ok(Some(v));
    }
    let Some(n) = moving::import::imported_note(&s.data, &app.vault) else { return Ok(None) };
    let files = (n.files, n.files);
    let result = Some(result_of(app, s, &n));
    let plain = n.kind == moving::plain::KIND;
    Ok(Some(view(&n.export_id, "done", None, &n.name, n.size, n.size, files, None, None, result, plain)))
}

/// `DELETE /setup/job` of a restore (`job`: its SetupJob): the staging removed. `409 finished` from `switching` on.
pub(crate) fn give_up(app: &AppState, s: &crate::moving::MoveSite, job: &Value, ip: std::net::IpAddr) -> ApiResult<()> {
    if matches!(job["state"].as_str(), Some("switching" | "done")) {
        return Err(ApiError::conflict("finished", "It is switching to the restored data; it finishes by itself."));
    }
    let taken = s.restore.lock().take();
    drop(taken);
    s.restore.received.store(0, Ordering::SeqCst);
    moving::import::cancel(&s.data, &s.keys).map_err(|e| match e {
        moving::Error::Switching => {
            ApiError::conflict("finished", "It is switching to the restored data; it finishes by itself.")
        }
        e => ApiError::server(format!("cancelling the restore: {e}")),
    })?;
    let name = job["file_name"].as_str().unwrap_or("the export file");
    let details =
        crate::ctx::audit_details(Some(&crate::moving::job_target(job)), &format!("Gave up restoring {name}."));
    app.accounts.audit().record(None, Some(ip), "setup-restore-cancelled", &details)?;
    Ok(())
}

fn header_error(e: moving::Error) -> ApiError {
    let m = e.to_string();
    match e {
        moving::Error::NotAnExport | moving::Error::Malformed(_) => ApiError::new(
            422,
            "not_an_export",
            "This is not a Sentry Mate export file. Choose the .smexport file the old server made.",
        )
        .with_fields(Map::from_iter([("header".into(), json!("Not an export file."))])),
        moving::Error::NewerFormat(_) | moving::Error::NewerApp { .. } => ApiError::new(422, "export_too_new", m),
        moving::Error::CutShort { .. } => ApiError::new(422, "export_cut_short", m),
        e => ApiError::server(format!("reading an export's header: {e}")),
    }
}

/// `POST /setup/restore` `{ name, size, recovery_key, header }`.
pub(crate) async fn start(
    State(app): State<AppState>,
    Extension(conn): Extension<Conn>,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Response> {
    body.only(&["name", "size", "recovery_key", "header", "admin_name", "admin_password"])?;
    let mut bad = Fields::new();
    let name: String = match body.get("name") {
        Some(Value::String(n)) if !n.trim().is_empty() => n.trim().chars().take(200).collect(),
        _ => {
            bad.add("name", "Required: the file's name.");
            String::new()
        }
    };
    let size = match body.get("size") {
        Some(Value::Number(n)) if n.is_u64() || n.is_i64() => n.as_u64(),
        _ => {
            bad.add("size", "Required: the file's size in bytes.");
            None
        }
    };
    let key = match body.get("recovery_key") {
        Some(Value::String(k)) => Some(Zeroizing::new(k.clone())),
        None | Some(Value::Null) => None,
        _ => {
            bad.add("recovery_key", "Must be text: the old server's recovery key.");
            None
        }
    };
    let text = |k: &str, bad: &mut Fields| match body.get(k) {
        Some(Value::String(v)) => Some(Zeroizing::new(v.clone())),
        None | Some(Value::Null) => None,
        _ => {
            bad.add(k, "Must be text.");
            None
        }
    };
    let admin_name = text("admin_name", &mut bad);
    let admin_password = text("admin_password", &mut bad);
    if !bad.is_empty() && key.is_none() && admin_name.is_none() {
        bad.add(
            "recovery_key",
            "Required: the old server's recovery key (a file without encryption takes admin_name and admin_password instead).",
        );
    }
    let head = match body.get("header") {
        Some(Value::String(h)) => h.clone(),
        _ => {
            bad.add("header", "Required: the file's first 64 KiB (or all of it when smaller), base64.");
            String::new()
        }
    };
    if !bad.is_empty() {
        return Err(bad.into_bad_input());
    }
    let s = site(&app)?;
    let s2 = s.clone();
    let h2 = headers.clone();
    app.blocking_writes(move |app| claimed(app, &s2, &h2).map(|_| ())).await?;
    let size = size
        .filter(|n| (1..=MAX_EXPORT).contains(n))
        .ok_or_else(|| ApiError::invalid("size", "Between 1 byte and 64 TB."))?;
    let head = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD
            .decode(head.trim())
            .map_err(|_| ApiError::bad_input("header", "Not base64."))?
    };
    let want = size.min(HEAD_BYTES);
    if head.len() as u64 != want {
        return Err(ApiError::bad_input("header", &format!("Send the first {want} bytes of the file.")));
    }
    if moving::plain_import::is_plain(&head) {
        if key.as_ref().is_some_and(|k| !k.trim().is_empty()) {
            return Err(ApiError::bad_input(
                "recovery_key",
                "This export file is not encrypted: it needs no recovery key. Make the admin account instead.",
            ));
        }
        return start_plain(app, conn, headers, name, size, head, admin_name, admin_password).await;
    }
    if admin_name.is_some() || admin_password.is_some() {
        let f = if admin_name.is_some() { "admin_name" } else { "admin_password" };
        return Err(ApiError::bad_input(
            f,
            "This export file is encrypted: its accounts come across with it. Leave out admin_name and admin_password.",
        ));
    }
    let Some(key) = key else {
        return Err(Fields::one("recovery_key", "Required: the old server's recovery key.").into_bad_input());
    };
    if !vault::RecoveryKey::reads(&key) {
        return Err(ApiError::bad_input(
            "recovery_key",
            "This doesn't read as a recovery key: SMRK- and 13 groups of 4. Check for a missing group.",
        ));
    }
    let (out, fresh) = app
        .blocking_writes(move |app| {
            claimed(app, &s, &headers)?;
            let ex = moving::ExportFile::from_head(&head, size, &s.app_version).map_err(header_error)?.named(&name);
            // the Argon2id settings come from the file, not yet proven: no more than this server's own
            if ex.header.recovery.kdf().m > vault::Kdf::STRONG.m.max(s.kdf.m) {
                return Err(header_error(moving::Error::NotAnExport));
            }
            // one try at a time (each takes up to 1 GiB), counted before it runs
            let Some(work) = s.key_work() else {
                return Err(ApiError::new(503, "busy", "A recovery key is being tried; try again in a few seconds.")
                    .header(http::header::RETRY_AFTER, "5"));
            };
            let tried = app.now();
            s.key_try(conn.ip, tried)?;
            let opened = ex.open_key(&key);
            if !matches!(opened, Err(moving::Error::WrongRecoveryKey)) {
                s.right_key(conn.ip, tried);
            }
            drop(work);
            let opened = match opened {
                Ok(v) => v,
                Err(moving::Error::WrongRecoveryKey) => {
                    return Err(ApiError::new(
                        422,
                        "wrong_recovery_key",
                        "That recovery key doesn't open this export. An export opens with the recovery key the old \
                         server had when it was made.",
                    )
                    .with_fields(Map::from_iter([("recovery_key".into(), json!("Doesn't open this file."))])));
                }
                Err(moving::Error::Vault(_)) => return Err(header_error(moving::Error::NotAnExport)),
                Err(e) => return Err(ApiError::server(format!("opening an export's key: {e}"))),
            };
            s.paused("restore-key-opened");
            // the key check takes long: from here to the restore's files on disk, no first admin is made, and one
            // made meanwhile is seen (the claim is checked again)
            let _gate = s.setup_gate();
            claimed(app, &s, &headers)?;
            let busy = || {
                ApiError::conflict("setup_busy", "A move or a restore into this server is under way. Cancel it first.")
            };
            if !matches!(moving::pull::pending(&s.data, &s.keys), moving::pull::Pending::None) {
                return Err(busy());
            }
            let mut held = s.restore.lock();
            let same = |id: &str, sha: &str, n: &str, sz: u64| {
                id == ex.header.id && sha == ex.prefix_sha256() && n == name && sz == size
            };
            if let Some(r) = held.as_ref()
                && r.failed.is_none()
                && r.import.as_ref().is_some_and(|i| i.phase() == moving::import::Phase::Reading)
                && same(&r.id, &r.prefix_sha256, &r.name, r.size)
            {
                // the same file again while it uploads: carry on from where it is
                let v = view_of(app, &s, r).unwrap_or(Value::Null);
                return Ok((v, false));
            }
            let opts = s.import_options();
            let pending = moving::import::pending(&s.data, &s.keys);
            let (imp, started, fresh) = match pending {
                moving::Pending::None => {
                    let imp =
                        moving::import::begin_streamed(&s.data, &s.keys, &ex, opened, opts).map_err(|e| match e {
                            moving::Error::InUse(_) | moving::Error::KeysInUse => {
                                ApiError::conflict("not_empty", e.to_string())
                            }
                            moving::Error::OtherImport | moving::Error::Switching | moving::Error::Unreadable => busy(),
                            e => ApiError::server(format!("beginning a restore: {e}")),
                        })?;
                    (Feed::Sealed(imp), None, true)
                }
                moving::Pending::Reading { .. } => {
                    let st = moving::import::staged(&s.data, &s.keys);
                    match moving::import::resume(&s.data, &s.keys, &ex, opts) {
                        Ok(moving::Resume::Same(imp)) if st.as_ref().is_some_and(|st| st.name == name) => {
                            (Feed::Sealed(*imp), st.map(|st| st.started_ms).filter(|&t| t > 0), false)
                        }
                        Ok(_) => return Err(busy()),
                        Err(e) => return Err(ApiError::server(format!("carrying on a restore: {e}"))),
                    }
                }
                _ => return Err(busy()),
            };
            let received = imp.received();
            let r = Restore {
                id: ex.header.id.clone(),
                name: name.clone(),
                size,
                prefix_sha256: ex.prefix_sha256().to_string(),
                started_ms: started.unwrap_or_else(|| app.now()),
                files_total: ex.header.files,
                files_done: imp.files_done(),
                import: Some(imp),
                admin: None,
                failed: None,
                received,
                since: None,
                bytes_per_s: None,
            };
            s.restore.received.store(received, Ordering::SeqCst);
            let v = view_of(app, &s, &r).unwrap_or(Value::Null);
            *held = Some(r);
            drop(held);
            if fresh {
                let details = crate::ctx::audit_details(
                    Some(&crate::moving::job_target(&v)),
                    &format!("Started restoring {name} ({size} bytes)."),
                );
                app.accounts.audit().record(None, Some(conn.ip), "setup-restore-started", &details)?;
            }
            Ok((v, fresh))
        })
        .await?;
    let mut out = out;
    if let Value::Object(m) = &mut out {
        m.insert("upload_url".into(), json!(UPLOAD_URL));
        m.insert("chunk_max_bytes".into(), json!(CHUNK_MAX));
    }
    let status = if fresh { StatusCode::CREATED } else { StatusCode::OK };
    Ok((status, Json(out)).into_response())
}

/// `PATCH /setup/restore`: the next chunk of the file.
pub(crate) async fn chunk(State(app): State<AppState>, req: Request) -> ApiResult<Json<Value>> {
    let headers = req.headers().clone();
    // the claim before anything of the request is read
    let s = site(&app)?;
    let (s2, h2) = (s.clone(), headers.clone());
    app.blocking_writes(move |app| claimed(app, &s2, &h2).map(|_| ())).await?;
    let ct = headers.get(http::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
    if !ct.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("application/offset+octet-stream") {
        return Err(ApiError::bad_input("Content-Type", "Send the chunk as application/offset+octet-stream."));
    }
    let offset = header_u64(&headers, "Upload-Offset")?
        .ok_or_else(|| ApiError::bad_input("Upload-Offset", "Required: where this chunk starts, in bytes."))?;
    let length = header_u64(&headers, "Upload-Length")?;
    let want = sha_header_opt(&headers)?;
    let bytes = read_body(req, CHUNK_MAX).await?;
    if bytes.is_empty() {
        return Err(ApiError::bad_input("body", "Send the chunk's bytes."));
    }
    app.blocking_writes(move |app| {
        claimed(app, &s, &headers)?;
        let slot = &s.restore;
        if slot.storing.swap(true, Ordering::SeqCst) {
            return Err(wrong_offset(slot.received.load(Ordering::SeqCst)));
        }
        let _storing = Storing(&slot.storing);
        let mut held = slot.lock();
        let Some(r) = held.as_mut() else {
            if moving::import::staged(&s.data, &s.keys).is_some() {
                return Err(ApiError::conflict(
                    "not_uploading",
                    "This server started again: choose the same file again to carry on.",
                ));
            }
            return Err(ApiError::new(404, "no_such_job", "No restore is under way. Choose the file again."));
        };
        if r.failed.is_none() && r.import.is_none() {
            // (also a plain one that was read whole but whose last step failed on this server: chosen again, it
            // carries on from that step)
            // a fault of this server while a chunk was stored (not the file's): the import was let go
            return Err(ApiError::conflict(
                "not_uploading",
                "Storing the last chunk went wrong on this server: choose the same file again to carry on.",
            ));
        }
        let uploading =
            r.failed.is_none() && r.import.as_ref().is_some_and(|i| i.phase() == moving::import::Phase::Reading);
        if !uploading {
            let state = view_of(app, &s, r).and_then(|v| v["state"].as_str().map(str::to_string));
            let state = state.unwrap_or_else(|| "gone".into());
            return Err(ApiError::conflict(
                "not_uploading",
                format!("This restore is {state}; it takes no more bytes."),
            ));
        }
        if length.is_some_and(|l| l != r.size) {
            return Err(ApiError::invalid("Upload-Length", &format!("This file is {} bytes.", r.size)));
        }
        if offset != r.received {
            return Err(wrong_offset(r.received));
        }
        if want.is_some_and(|w| Sha256::digest(&bytes).as_slice() != w) {
            return Err(ApiError::new(
                422,
                "checksum_mismatch",
                "The chunk does not match its SHA-256. Send it again.",
            )
            .with_fields(Map::from_iter([("Upload-SHA256".into(), json!("Does not match the bytes sent."))])));
        }
        if offset + bytes.len() as u64 > r.size {
            return Err(ApiError::invalid("body", "More bytes than the file's size."));
        }
        let now = app.now();
        let Some(imp) = r.import.as_mut() else { return Err(ApiError::server("a restore without its import")) };
        let fed = match imp {
            Feed::Sealed(i) => i.feed(&bytes).map(|_| ()),
            Feed::Plain(i) => i.feed(&bytes).and_then(|()| {
                if !i.complete() {
                    return Ok(());
                }
                let (name, phc) = r.admin.as_ref().map(|(n, p)| (n.clone(), p.clone())).unwrap_or_default();
                finish_plain(app, i, &name, &phc)
            }),
        };
        match fed {
            Ok(()) => {
                r.received = imp.received();
                r.files_done = imp.files_done();
                let (t0, b0) = *r.since.get_or_insert((now, offset));
                if now > t0 && r.received > b0 {
                    r.bytes_per_s = Some((r.received - b0) * 1000 / (now - t0));
                }
            }
            Err(e) => {
                r.import = None;
                match failure(&e) {
                    Some(p) => {
                        tracing::warn!("restore: {e}");
                        r.failed = Some(p);
                    }
                    None => return Err(ApiError::server(format!("restore: storing a chunk: {e}"))),
                }
            }
        }
        slot.received.store(r.received, Ordering::SeqCst);
        Ok(Json(view_of(app, &s, r).unwrap_or(Value::Null)))
    })
    .await
}

/// `POST /setup/restore` of a plain export file (no recovery key; `admin_name` and `admin_password` make the first
/// admin, since no password comes across).
#[allow(clippy::too_many_arguments)]
async fn start_plain(
    app: AppState,
    conn: Conn,
    headers: HeaderMap,
    name: String,
    size: u64,
    head: Vec<u8>,
    admin_name: Option<Zeroizing<String>>,
    admin_password: Option<Zeroizing<String>>,
) -> ApiResult<Response> {
    let mut bad = Fields::new();
    let admin_name = admin_name.filter(|n| !n.trim().is_empty());
    let admin_password = admin_password.filter(|p| !p.is_empty());
    if admin_name.is_none() {
        bad.add("admin_name", "Required: the name of the admin account to make (a plain export holds no password).");
    }
    if admin_password.is_none() {
        bad.add("admin_password", "Required: the admin's password.");
    }
    if !bad.is_empty() {
        return Err(bad.into_invalid());
    }
    let (admin_name, admin_password) = (admin_name.unwrap_or_default(), admin_password.unwrap_or_default());
    let s = site(&app)?;
    let (out, fresh) = app
        .blocking_writes(move |app| {
            claimed(app, &s, &headers)?;
            let pf = moving::plain_import::PlainFile::from_head(&head, size, &s.app_version)
                .map_err(header_error)?
                .named(&name);
            // the account rules, then the hash (this server's own settings), before anything is begun
            let phc = app.accounts.hash_new_password(&admin_name, &admin_password).map_err(|e| match e {
                accounts::Error::BadInput(m) => ApiError::invalid("admin_name", m),
                accounts::Error::WeakPassword(m) => ApiError::invalid("admin_password", m),
                e => e.into(),
            })?;
            let _gate = s.setup_gate();
            claimed(app, &s, &headers)?;
            let busy = || {
                ApiError::conflict("setup_busy", "A move or a restore into this server is under way. Cancel it first.")
            };
            if !matches!(moving::pull::pending(&s.data, &s.keys), moving::pull::Pending::None) {
                return Err(busy());
            }
            let mut held = s.restore.lock();
            let admin = Some((admin_name.trim().to_string(), phc));
            if let Some(r) = held.as_mut()
                && r.failed.is_none()
                && r.import.as_ref().is_some_and(|i| i.phase() == moving::import::Phase::Reading)
                && r.id == pf.id
                && r.prefix_sha256 == pf.prefix_sha256()
                && r.name == name
                && r.size == size
            {
                // the same file again while it uploads: carry on from where it is
                r.admin = admin;
                let v = view_of(app, &s, r).unwrap_or(Value::Null);
                return Ok((v, false));
            }
            let opts = s.import_options();
            let vault = app.vault.clone();
            let (imp, started, fresh) = match moving::import::pending(&s.data, &s.keys) {
                moving::Pending::None => {
                    let imp = moving::plain_import::begin(&s.data, &s.keys, vault, &pf, opts).map_err(|e| match e {
                        moving::Error::InUse(_) | moving::Error::KeysInUse => {
                            ApiError::conflict("not_empty", e.to_string())
                        }
                        moving::Error::NoSpace { .. } => ApiError::new(507, "no_space", e.to_string()),
                        moving::Error::OtherImport | moving::Error::Switching | moving::Error::Unreadable => busy(),
                        e => ApiError::server(format!("beginning a restore: {e}")),
                    })?;
                    (imp, None, true)
                }
                moving::Pending::Reading { .. } => {
                    let st = moving::import::staged(&s.data, &s.keys);
                    match moving::plain_import::resume(&s.data, &s.keys, vault, &pf, opts) {
                        Ok(moving::plain_import::Resume::Same(imp))
                            if st.as_ref().is_some_and(|st| st.name == name) =>
                        {
                            (*imp, st.map(|st| st.started_ms).filter(|&t| t > 0), false)
                        }
                        Ok(_) => return Err(busy()),
                        Err(e) => return Err(ApiError::server(format!("carrying on a restore: {e}"))),
                    }
                }
                _ => return Err(busy()),
            };
            let received = imp.received();
            let mut r = Restore {
                id: pf.id.clone(),
                name: name.clone(),
                size,
                prefix_sha256: pf.prefix_sha256().to_string(),
                started_ms: started.unwrap_or_else(|| app.now()),
                files_total: pf.files,
                files_done: imp.files_done(),
                import: Some(Feed::Plain(imp)),
                admin,
                failed: None,
                received,
                since: None,
                bytes_per_s: None,
            };
            // read whole before a restart, its last step not done: done now
            if let Some(Feed::Plain(i)) = r.import.as_mut()
                && i.complete()
                && i.phase() == moving::import::Phase::Reading
            {
                let (n, p) = r.admin.clone().unwrap_or_default();
                finish_plain(app, i, &n, &p).map_err(|e| ApiError::server(format!("restore: {e}")))?;
            }
            s.restore.received.store(received, Ordering::SeqCst);
            let v = view_of(app, &s, &r).unwrap_or(Value::Null);
            *held = Some(r);
            drop(held);
            if fresh {
                let details = crate::ctx::audit_details(
                    Some(&crate::moving::job_target(&v)),
                    &format!("Started restoring {name} ({size} bytes; kind plain_no_secrets: no secrets in it)."),
                );
                app.accounts.audit().record(None, Some(conn.ip), "setup-restore-started", &details)?;
            }
            Ok((v, fresh))
        })
        .await?;
    let mut out = out;
    if let Value::Object(m) = &mut out {
        m.insert("upload_url".into(), json!(UPLOAD_URL));
        m.insert("chunk_max_bytes".into(), json!(CHUNK_MAX));
    }
    let status = if fresh { StatusCode::CREATED } else { StatusCode::OK };
    Ok((status, Json(out)).into_response())
}

/// A plain export read whole: what needs this server's own parts goes into the staged data, then it is ready for
/// the switch. The database's settings (integrations off) and key/value store, written by the database itself so its
/// file names are this server's; the first admin and the other accounts with "password needed"; the Tesla, TeslaFi
/// and local TeslaMate inputs paused (their tokens and passwords were left out).
fn finish_plain(
    app: &AppState,
    imp: &mut moving::plain_import::PlainImport<'static>,
    admin_name: &str,
    admin_phc: &str,
) -> Result<(), moving::Error> {
    if admin_name.is_empty() || admin_phc.is_empty() {
        return Err(moving::Error::Move("the admin to make is not known: choose the file again".into()));
    }
    let vault = app.vault.clone();
    let now = app.now();
    imp.finish(|staged, logical| put_in(&vault, staged, logical, admin_name, admin_phc, now).map_err(|e| e.to_string()))
}

fn put_in(
    vault: &std::sync::Arc<vault::Vault>,
    staged: &std::path::Path,
    logical: &std::path::Path,
    admin_name: &str,
    admin_phc: &str,
    now: u64,
) -> Result<(), String> {
    fn e(w: &str) -> impl Fn(&dyn std::fmt::Display) -> String + '_ {
        move |err| format!("{w}: {err}")
    }
    // the database: its settings (the integrations off) and its key/value store
    {
        let db = db::Db::open(staged, vault.clone(), db::Options::default()).map_err(|x| e("the database")(&x))?;
        if let Some(b) =
            moving::plain_import::read_logical(vault, logical, "settings.json").map_err(|x| e("the settings")(&x))?
        {
            let mut all: Value = serde_json::from_slice(&b).map_err(|x| e("the settings")(&x))?;
            // MQTT publishing off (its password was left out): the setting is stored flat; the built-in broker off too
            // (its logins were left out)
            for ptr in ["/mqtt/enabled", "/mqtt/settings/enabled", "/mqtt_broker/enabled"] {
                if let Some(on) = all.pointer_mut(ptr) {
                    *on = json!(false);
                }
            }
            if let Value::Object(m) = all {
                for (k, v) in m {
                    db.set_setting(&k, v).map_err(|x| e("a setting")(&x))?;
                }
            }
        }
        // the VIN tags (keyed with the old server's key) are left behind: made again here
        moving::plain_import::read_kv(vault, logical, |ns, k, v| {
            if moving::plain::is_vin_tags(k) {
                return Ok(());
            }
            db.kv().put(ns, k, v).map_err(|x| x.to_string())
        })
        .map_err(|x| e("the key/value store")(&x))?;
    }
    // the accounts: the first admin, the others with "password needed"
    accounts::restore_without_secrets(&staged.join("accounts"), vault.clone(), admin_name, admin_phc, now)
        .map_err(|x| e("the accounts")(&x))?;
    // the inputs whose secrets were left out: paused until an admin gives them again
    let pause = |dir: &str, ptr: &str| -> Result<(), String> {
        let d = staged.join(dir);
        let Ok(rd) = std::fs::read_dir(&d) else { return Ok(()) };
        for f in rd.flatten() {
            let rel = format!("{dir}/{}", f.file_name().to_string_lossy());
            if !rel.ends_with(".json") {
                continue;
            }
            let label = moving::plain::label_of(&rel);
            let Some(b) = vault.read_file(&f.path(), &label).map_err(|x| e(&rel)(&x))? else { continue };
            let mut v: Value = serde_json::from_slice(&b).map_err(|x| e(&rel)(&x))?;
            if let Some(p) = v.pointer_mut(ptr) {
                *p = json!(true);
            }
            // the cars' VIN tags were keyed with the old server's key: each car takes this server's at its next poll
            if let Some(Value::Array(cars)) = v.pointer_mut("/account/cars") {
                for c in cars {
                    if let Some(t) = c.get_mut("vin_tag") {
                        *t = Value::Null;
                    }
                }
            }
            let out = serde_json::to_vec(&v).map_err(|x| e(&rel)(&x))?;
            vault.write_file(&f.path(), &label, &out).map_err(|x| e(&rel)(&x))?;
        }
        Ok(())
    };
    pause("tesla/accounts", "/account/paused")?;
    pause("teslafi/accounts", "/account/paused")?;
    pause("teslamate-local", "/config/paused")?;
    Ok(())
}
