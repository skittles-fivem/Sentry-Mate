//! Supercharger invoices (docs/ui-api.md, "Integrations: Supercharger invoices"): the sessions the Tesla API input
//! read from Tesla's charging history and the costs TeslaFi lists, each kept once ([`engine::invoices`]).
//!
//! | Route | |
//! |---|---|
//! | `GET /integrations/invoices` | `?source=&from_ms=&to_ms=&matched=&limit=&after=&format=csv` -> `{ items, next, totals }` |
//! | `GET /integrations/invoices/zip` | every kept PDF of the period, one zip |
//! | `GET /integrations/invoices/{invoice}/pdf` | one PDF |
//! | `GET /cars/{car}/charges/{charge}/invoices/{invoice}/pdf` | the PDF of a charge's invoice, for whoever sees the car |
//!
//! The `/integrations` ones are admin only, reads included (`policy::ADMIN_READS`); the zip writes an audit entry.
//! The status blocks of `/integrations/tesla` and `/integrations/teslafi` (`invoices`) are made here too. Nothing is
//! fetched before an admin turns invoices on there.

use super::now::period;
use super::tesla::TeslaService;
use super::teslafi::TeslafiService;
use crate::ctx::Admin;
use crate::{ApiError, ApiResult, AppState, CarParam, Params, ids};
use axum::extract::{Path, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use engine::Engine;
use engine::invoices::{Listed, Session};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

/// The note under TeslaFi's toggle: what it gives.
pub const TESLAFI_NOTE: &str =
    "TeslaFi's API gives no invoices: only the costs TeslaFi lists for its charges are taken.";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/integrations/invoices", get(list))
        .route("/api/v1/integrations/invoices/zip", get(zip))
        .route("/api/v1/integrations/invoices/{invoice}/pdf", get(pdf_admin))
        .route("/api/v1/cars/{car}/charges/{charge}/invoices/{invoice}/pdf", get(pdf_of_charge))
}

fn now_day() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() / 86_400)
}

fn err_json(e: &tesla::ErrorInfo) -> Value {
    json!({ "code": e.code, "message": e.message, "at_ms": e.at_ms })
}

/// The counts of a source's sessions.
#[derive(Default)]
struct Counts {
    sessions: u64,
    matched: u64,
    /// Matched only to rows the lists hide (the charge shown for the visit has no row of it).
    hidden: u64,
    /// Not matched, though read for a car (no charge of the car at its time: a stop too short to be one, or data
    /// missing then).
    unmatched_car: u64,
    pdfs: u64,
    /// PDFs whose tax was read (the cost is with it).
    pdfs_taxed: u64,
    /// PDFs still to download.
    waiting: u64,
    /// PDFs not kept that no check asks for now.
    unavailable: u64,
    /// When the oldest session was.
    oldest_ms: Option<u64>,
}

/// `given_up`: whether a session's PDF, not kept, is one no check asks for now.
fn counts(e: &Engine, source: &str, given_up: &dyn Fn(&Session) -> bool) -> Counts {
    let Ok(all) = e.invoices(None, 0, u64::MAX) else { return Counts::default() };
    let mine: Vec<&Listed> = all.iter().filter(|l| l.session.source == source).collect();
    let n = |f: &dyn Fn(&Listed) -> bool| mine.iter().filter(|l| f(l)).count() as u64;
    let missing = |l: &Listed| !l.session.pdf && l.session.invoice_id.is_some();
    Counts {
        sessions: mine.len() as u64,
        matched: n(&|l| l.charge.is_some()),
        hidden: n(&|l| l.charge.is_some() && l.hidden),
        unmatched_car: n(&|l| l.charge.is_none() && l.session.car.is_some()),
        pdfs: n(&|l| l.session.pdf),
        pdfs_taxed: n(&|l| l.session.pdf && l.session.taxed_ok().is_some()),
        waiting: n(&|l| missing(l) && !given_up(&l.session)),
        unavailable: n(&|l| missing(l) && given_up(&l.session)),
        oldest_ms: mine.iter().map(|l| l.session.start_ms).min(),
    }
}

/// The `invoices` block of `/integrations/tesla`.
pub fn tesla_block(e: &Engine, svc: &TeslaService, enabled: bool) -> Value {
    let accounts = svc.accounts();
    let progress: HashMap<&str, Option<tesla::invoices::Progress>> =
        accounts.iter().map(|a| (a.id.as_str(), svc.invoice_progress(&a.id).ok())).collect();
    // (an account removed since: nothing reads its PDFs any more. Progress that can't be read says nothing)
    let n = counts(e, "tesla", &|s| match progress.get(s.account.as_str()) {
        None => true,
        Some(p) => p.as_ref().is_some_and(|p| p.pdf_given_up(&s.key)),
    });
    let available = accounts.is_empty() || accounts.iter().any(|a| svc.invoices_available(a.region));
    let mut words = Vec::new();
    let mut ends = Vec::new();
    let (mut last_check, mut next_check, mut requests, mut last_error): (Option<u64>, Option<u64>, u64, Option<Value>) =
        (None, None, 0, None);
    let mut newest_error = 0;
    for a in &accounts {
        let Some(Some(p)) = progress.get(a.id.as_str()) else { continue };
        // (a car left out is not read: nothing waits for it)
        let read = a.cars.iter().filter(|c| c.matched != Some(tesla::Match::LeaveOut));
        let vehicles: Vec<String> = read.map(|c| c.tesla_id.clone()).collect();
        if vehicles.is_empty() {
            continue;
        }
        ends.push(p.end(&vehicles));
        words.push(p.backfill_word(&vehicles));
        last_check = last_check.max(p.last_check_ms);
        if p.next_check_ms > 0 {
            next_check = Some(next_check.map_or(p.next_check_ms, |n| n.min(p.next_check_ms)));
        }
        if p.day == now_day() {
            requests += p.requests_today;
        }
        if let Some(er) = &p.last_error
            && er.at_ms >= newest_error
        {
            newest_error = er.at_ms;
            last_error = Some(err_json(er));
        }
    }
    let backfill = if !enabled || words.iter().all(|w| *w == "off") {
        "off"
    } else if words.contains(&"running") || words.contains(&"off") {
        "running"
    } else {
        "done"
    };
    // (the worst of them: a car whose history may miss sessions is not hidden by another's)
    let end = ends.into_iter().collect::<Option<Vec<_>>>().and_then(|v| v.into_iter().max()).filter(|_| enabled);
    json!({
        "enabled": enabled,
        "available": available,
        "gives_pdfs": true,
        "note": (!available).then_some("Tesla's charging history is not open for accounts in China."),
        "sessions": n.sessions,
        "matched": n.matched,
        "unmatched": n.sessions - n.matched,
        "unmatched_with_car": n.unmatched_car,
        "matched_hidden": n.hidden,
        "pdfs": n.pdfs,
        "pdfs_taxed": n.pdfs_taxed,
        "pdfs_waiting": n.waiting,
        "pdfs_unavailable": n.unavailable,
        "backfill": backfill,
        "oldest_ms": n.oldest_ms,
        "end": end.map(tesla::invoices::End::word),
        "last_check_ms": last_check,
        "next_check_ms": if enabled { next_check } else { None },
        "requests_today": requests,
        "last_error": last_error,
    })
}

/// The `invoices` block of `/integrations/teslafi`.
pub fn teslafi_block(e: &Engine, svc: &TeslafiService, enabled: bool) -> Value {
    let n = counts(e, "teslafi", &|_| false);
    let mut words = Vec::new();
    let (mut last_check, mut next_check, mut requests, mut last_error): (Option<u64>, Option<u64>, u64, Option<Value>) =
        (None, None, 0, None);
    let mut newest_error = 0;
    let mut skipped: Vec<String> = Vec::new();
    for a in svc.accounts() {
        let Ok(p) = svc.store().pacing(&a.id) else { continue };
        let c = p.costs;
        words.push(c.backfill_word());
        skipped.extend(c.skipped_days.iter().map(|d| teslafi::costs::date(*d)));
        last_check = last_check.max(c.last_check_ms);
        if c.next_check_ms > 0 {
            next_check = Some(next_check.map_or(c.next_check_ms, |n| n.min(c.next_check_ms)));
        }
        if c.day == now_day() {
            requests += c.requests_today;
        }
        if let Some(er) = &c.last_error
            && er.at_ms >= newest_error
        {
            newest_error = er.at_ms;
            last_error = Some(json!({ "code": er.code, "message": er.message, "at_ms": er.at_ms }));
        }
    }
    // (oldest first, once each, with several accounts)
    skipped.sort();
    skipped.dedup();
    let backfill = if !enabled || words.iter().all(|w| *w == "off") {
        "off"
    } else if words.contains(&"running") || words.contains(&"off") {
        "running"
    } else {
        "done"
    };
    json!({
        "enabled": enabled,
        "available": true,
        "gives_pdfs": false,
        "note": TESLAFI_NOTE,
        "sessions": n.sessions,
        "matched": n.matched,
        "unmatched": n.sessions - n.matched,
        "unmatched_with_car": n.unmatched_car,
        "matched_hidden": n.hidden,
        "pdfs": 0,
        "pdfs_taxed": 0,
        "pdfs_waiting": 0,
        "pdfs_unavailable": 0,
        "backfill": backfill,
        "oldest_ms": n.oldest_ms,
        "end": Value::Null,
        "last_check_ms": last_check,
        "next_check_ms": if enabled { next_check } else { None },
        "requests_today": requests,
        "last_error": last_error,
        "skipped_days": skipped,
    })
}

/// A session as the list gives it. For an admin of some cars without the account it was read with (the account may
/// read only cars they do not see now).
fn item(l: &Listed, every_car: bool) -> Value {
    let s = &l.session;
    json!({
        "id": s.key,
        "source": s.source,
        "account": if every_car { Some(&s.account) } else { None },
        "car": s.car.map(ids::car),
        "charge": l.charge.map(|c| c.to_string()),
        "charge_hidden": l.hidden,
        "site": s.site,
        "country_code": s.country_code,
        "start_ms": s.start_ms,
        "end_ms": s.end_ms,
        // what was billed: with the tax where the PDF gave it, else the charging history's total (before tax)
        "total": s.billed_total(),
        "before_tax": s.total,
        "tax": s.taxed_ok().map(|t| t.tax),
        "tax_note": engine::invoices::tax_unread(s).map(engine::records::TaxUnread::word),
        "currency": s.currency,
        "kwh_billed": s.kwh_billed,
        "minutes_billed": s.minutes_billed,
        "idle_fee": s.idle_fee(),
        "fees": s.fees,
        "invoice_name": s.invoice_name,
        "pdf": s.pdf,
    })
}

/// The sessions a request asks for (`source`, the period, `matched`), newest first.
/// For an admin of some cars only the sessions of cars they see: a session of another car, or of none known, is not
/// there for them (in the list, the totals, a PDF or the zip).
fn chosen(e: &Engine, p: &Params, v: &crate::Viewer) -> ApiResult<Vec<Listed>> {
    let source = p.one_of("source", &["tesla", "teslafi"])?.map(str::to_string);
    let matched = p.bool("matched")?;
    let per = period(p)?;
    let all = e
        .invoices(None, per.from_ms.unwrap_or(0), per.to_ms.unwrap_or(u64::MAX))
        .map_err(|err| ApiError::server(format!("invoices: {err}")))?;
    Ok(all
        .into_iter()
        .filter(|l| source.as_deref().is_none_or(|s| l.session.source == s))
        .filter(|l| matched.is_none_or(|m| l.charge.is_some() == m))
        .filter(|l| sees_session(v, &l.session))
        .collect())
}

/// Whether `v` may know of a session: an admin of every car of each one, an admin of some cars of one of a car they
/// see.
fn sees_session(v: &crate::Viewer, s: &Session) -> bool {
    v.sees_every_car() || s.car.is_some_and(|c| v.sees(c))
}

/// `GET /integrations/invoices`: newest first, paged by position (the cursor holds the position of the next item,
/// signed and bound to the filters like every list's).
async fn list(State(app): State<AppState>, Admin(v): Admin, p: Params) -> ApiResult<Response> {
    let e = app.service::<Engine>()?;
    let paging = p.paging()?;
    let csv = p.wants_csv()?;
    let start: usize = app.cursor(&p)?.unwrap_or(0);
    let every = v.sees_every_car();
    let (all, p) = app.blocking(move |_| Ok((chosen(&e, &p, &v)?, p))).await?;
    let mut money: BTreeMap<String, f64> = BTreeMap::new();
    for l in &all {
        if let (Some(t), Some(c)) = (l.session.billed_total(), &l.session.currency) {
            *money.entry(c.clone()).or_default() += t;
        }
    }
    let totals = json!({
        "sessions": all.len(),
        "matched": all.iter().filter(|l| l.charge.is_some()).count(),
        "unmatched": all.iter().filter(|l| l.charge.is_none()).count(),
        "matched_hidden": all.iter().filter(|l| l.charge.is_some() && l.hidden).count(),
        "pdfs": all.iter().filter(|l| l.session.pdf).count(),
        "cost_by_currency": money
            .into_iter()
            .map(|(currency, amount)| json!({ "currency": currency, "amount": (amount * 100.0).round() / 100.0 }))
            .collect::<Vec<Value>>(),
    });
    if csv {
        // the CSV of a period: every row, the fees left out (one line each)
        let items: Vec<Value> = all
            .iter()
            .map(|l| {
                let mut v = item(l, every);
                if let Some(o) = v.as_object_mut() {
                    o.remove("fees");
                }
                v
            })
            .collect();
        return crate::csv::answer(&p, "supercharger-invoices", json!({ "items": items }));
    }
    let items: Vec<Value> = all.iter().skip(start).take(paging.limit).map(|l| item(l, every)).collect();
    let end = start.saturating_add(paging.limit);
    let next = if end < all.len() { Some(app.next_cursor(&p, &end)?) } else { None };
    Ok(Json(json!({ "items": items, "next": next, "totals": totals })).into_response())
}

fn pdf_response(name: &str, bytes: Vec<u8>) -> Response {
    let safe: String = name.chars().filter(|c| c.is_ascii_alphanumeric() || "._-".contains(*c)).take(120).collect();
    let mut res = bytes.into_response();
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/pdf"));
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{safe}.pdf\"")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    res
}

/// A file name for a session's PDF: its day, its site and its key, plain characters only.
fn file_name(s: &Session) -> String {
    let day = engine::tz::date_str(s.start_ms, engine::tz::zone("UTC"));
    let site: String = s
        .site
        .as_deref()
        .unwrap_or("supercharger")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let site: String = site.chars().take(40).collect();
    format!("{day}_{site}_{}", s.key)
}

fn no_invoice() -> ApiError {
    ApiError::new(404, "no_such_invoice", "There is no such invoice.")
}

fn no_pdf() -> ApiError {
    ApiError::new(404, "no_pdf", "The invoice's PDF is not downloaded (yet).")
}

async fn pdf_admin(State(app): State<AppState>, Admin(v): Admin, Path(invoice): Path<String>) -> ApiResult<Response> {
    let e = app.service::<Engine>()?;
    app.blocking(move |_| {
        let all = e.invoice_sessions().map_err(|err| ApiError::server(format!("invoices: {err}")))?;
        let s = all.get(&invoice).filter(|s| sees_session(&v, s)).ok_or_else(no_invoice)?;
        let bytes = e.invoice_pdf(&s.key).map_err(|err| ApiError::server(format!("invoices: {err}")))?;
        Ok(pdf_response(&file_name(s), bytes.ok_or_else(no_pdf)?))
    })
    .await
}

async fn pdf_of_charge(
    State(app): State<AppState>,
    CarParam(car): CarParam,
    Path(path): Path<HashMap<String, String>>,
) -> ApiResult<Response> {
    let e = app.service::<Engine>()?;
    let charge = path
        .get("charge")
        .and_then(|s| engine::query::parse_id(s))
        .ok_or_else(|| ApiError::not_found("no_such_charge"))?;
    let invoice = path.get("invoice").cloned().unwrap_or_default();
    app.blocking(move |_| {
        // only an invoice matched to this charge of this car (the guard checked the car)
        let mine = e.invoice_sessions_of(car, charge).map_err(|err| ApiError::server(format!("invoices: {err}")))?;
        let s = mine.iter().find(|s| s.key == invoice).ok_or_else(no_invoice)?;
        let bytes = e.invoice_pdf(&s.key).map_err(|err| ApiError::server(format!("invoices: {err}")))?;
        Ok(pdf_response(&file_name(s), bytes.ok_or_else(no_pdf)?))
    })
    .await
}

/// `GET /integrations/invoices/zip`: every kept PDF of the period (and source) in one zip, with an audit entry.
async fn zip(State(app): State<AppState>, Admin(v): Admin, p: Params) -> ApiResult<Response> {
    let e = app.service::<Engine>()?;
    let v2 = v.clone();
    let (n, body) = app
        .blocking(move |_| {
            let all = chosen(&e, &p, &v2)?;
            let mut files: Vec<(String, Vec<u8>)> = Vec::new();
            for l in all.iter().filter(|l| l.session.pdf) {
                if let Some(b) =
                    e.invoice_pdf(&l.session.key).map_err(|err| ApiError::server(format!("invoices: {err}")))?
                {
                    files.push((format!("{}.pdf", file_name(&l.session)), b));
                }
            }
            if files.is_empty() {
                return Err(ApiError::new(404, "no_invoices", "There are no invoice PDFs in that period."));
            }
            let refs: Vec<(String, &[u8])> = files.iter().map(|(n, b)| (n.clone(), b.as_slice())).collect();
            Ok((files.len(), crate::packs::zip::write(&refs)))
        })
        .await?;
    let summary = format!("Downloaded {n} Supercharger invoice{} as a zip.", if n == 1 { "" } else { "s" });
    v.audit(&app, "invoices-downloaded", None, &summary).await?;
    let mut res = body.into_response();
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/zip"));
    h.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"supercharger-invoices.zip\""),
    );
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_are_plain() {
        let s = Session {
            key: "tesla-123".into(),
            source: "tesla".into(),
            account: "ta1".into(),
            vehicle: None,
            car: None,
            invoice_id: None,
            invoice_name: None,
            site: Some("Made-up, Town / Ö 1".into()),
            lat: None,
            lon: None,
            country_code: None,
            start_ms: 0,
            end_ms: 0,
            total: None,
            currency: None,
            kwh_billed: None,
            minutes_billed: None,
            fees: Vec::new(),
            first_seen_ms: 0,
            updated_ms: 0,
            pdf: false,
            pdf_bytes: 0,
            pdf_read: 0,
            taxed: None,
        };
        assert_eq!(file_name(&s), "1970-01-01_Made-up-Town-1_tesla-123");
    }
}
