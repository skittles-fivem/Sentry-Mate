//! Supercharger invoices, read from Tesla with the account's own Owner API tokens: only when an admin turned them on
//! (`/integrations/tesla` `invoices`), read only, in the poller's pacing (one request at a time, after the cars).
//!
//! Two reads, both `GET` on Tesla's ownership host ([`crate::hosts::OWNERSHIP_HOST`], global accounts only: no public
//! source names one for China, where Tesla's charging history is not open yet):
//!
//! - **The charging history** of a vehicle, a page at a time: `/mobile-app/charging/history?vin=...&
//!   deviceLanguage=en&deviceCountry=US&operationName=getChargingHistoryV2&pageNo=N&pageSize=25` (the route Tesla's
//!   app uses with an Owner API token). Its records are the shape Tesla documents for the Fleet API's
//!   `/api/1/dx/charging/history`: `sessionId`, `vin`, `siteLocationName`, `chargeStartDateTime`,
//!   `chargeStopDateTime`, `unlatchDateTime`, `countryCode`, `fees[]` (`feeType` `CHARGING` / `PARKING`, `currencyCode`,
//!   `rateBase`, `usageBase`/`usageTier*`, `totalDue`, `netDue`, `uom`), `invoices[]` (`fileName`, `contentId`).
//! - **An invoice's PDF**: `/mobile-app/charging/invoice/{contentId}?deviceLanguage=en&deviceCountry=US&vin=...`.
//!
//! The backfill reads every page of each vehicle's history once (resumable: the next page is saved with the account),
//! then the first pages are read again once a day and soon after a DC charge ends, until a page brings nothing new;
//! then each invoice not kept yet is downloaded, one request at a time. A full VIN goes to Tesla in the query (Tesla
//! asks for it) and is never stored or logged here.

use crate::store::ErrorInfo;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Records asked per page. Tesla may give fewer than asked: a short page is not the last one, an empty page is.
pub const PAGE_SIZE: u32 = 25;
/// Pages read at most per vehicle in one daily check (new sessions are few).
pub const CHECK_PAGES: u32 = 10;
/// The most pages of one vehicle's history read in a backfill (a lifetime of Supercharging is well under this).
pub const MAX_PAGES: u32 = 400;
/// A PDF that failed is tried again this much later; after [`PDF_TRIES`] times only every [`PDF_RETRY_LATE_MS`].
pub const PDF_RETRY_MS: u64 = 24 * 3_600_000;
pub const PDF_TRIES: u32 = 5;
pub const PDF_RETRY_LATE_MS: u64 = 30 * PDF_RETRY_MS;

/// One fee of a session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fee {
    /// `charging`, `idle` or `other`.
    pub kind: String,
    pub amount: f64,
    pub rate: Option<f64>,
    pub usage: Option<f64>,
    pub unit: Option<String>,
    pub currency: Option<String>,
}

/// One paid session as Tesla's history gives it. The VIN is only held to say which vehicle it was.
#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    pub id: String,
    pub vin: Option<crate::FullVin>,
    pub site: Option<String>,
    /// Where it was, when the source says (Tesla's history does not; TeslaFi's charges may).
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub country_code: Option<String>,
    pub start_ms: u64,
    pub end_ms: u64,
    pub fees: Vec<Fee>,
    pub currency: Option<String>,
    pub total: Option<f64>,
    pub kwh_billed: Option<f64>,
    pub minutes_billed: Option<f64>,
    pub invoice_id: Option<String>,
    pub invoice_name: Option<String>,
    /// Its times came with no UTC offset: read as if UTC here, they are the site's local times (the sink puts them in
    /// the site's time zone).
    pub local_times: bool,
}

/// One session for the sink: the vehicle and car it is of, no VIN.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    /// `tesla-<session id>`.
    pub key: String,
    pub account: String,
    pub vehicle: Option<String>,
    pub car: Option<model::CarId>,
    pub session: Session,
}

/// How far the invoices of an account are read, saved with the account (a restart goes on where it was).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    /// Each vehicle's backfill (by Tesla's id of it).
    #[serde(default)]
    pub backfill: BTreeMap<String, Backfill>,
    /// Pages are numbered from this (Tesla does not say: 0 is tried first, and 1 when 0 is refused). Every check asks
    /// page 0 first again, so a 0 refused in passing does not leave the newest page out for good.
    #[serde(default)]
    pub first_page: Option<u32>,
    #[serde(default)]
    pub last_check_ms: Option<u64>,
    /// The next daily check (or a check soon after a DC charge ended).
    #[serde(default)]
    pub next_check_ms: u64,
    /// The check under way: each vehicle's next page to read (empty: none under way).
    #[serde(default)]
    pub checking: BTreeMap<String, u32>,
    /// No invoice request before this (after an error), and how many errors in a row.
    #[serde(default)]
    pub wait_until_ms: u64,
    #[serde(default)]
    pub errors: u32,
    #[serde(default)]
    pub last_error: Option<ErrorInfo>,
    /// The UTC day `requests_today` counts.
    #[serde(default)]
    pub day: u64,
    #[serde(default)]
    pub requests_today: u64,
    /// PDFs that failed: when to try again and how often they failed (0: only the connection broke over them). A
    /// time of `u64::MAX` is one an older server had given up: due.
    #[serde(default)]
    pub pdf_failed: BTreeMap<String, (u64, u32)>,
}

/// One vehicle's backfill.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Backfill {
    pub next_page: u32,
    pub done: bool,
    /// The keys of the last page read, to tell a server that ignores the page number (the same page again).
    #[serde(default)]
    pub last_page: Vec<String>,
    #[serde(default)]
    pub found: u64,
    /// The car the vehicle was matched to when its history was read (`None` in a progress saved before this was
    /// kept: read again once). The sessions carry the car they were read for, so a backfill read while the vehicle
    /// was not matched yet left them with no car: a new match reads the history again ([`Progress::rematched`]).
    #[serde(default)]
    pub car: Option<Option<model::CarId>>,
    /// How its sessions were read ([`READ_AS`]; 0 in a progress saved before this was kept): a history read an
    /// older way is read again once, so the sessions stored from it are read as they are now (local times put in the
    /// site's zone, the rates and currency read as now).
    #[serde(default)]
    pub read_as: u32,
}

/// How sessions are read now: a backfill read an older way ([`Backfill::read_as`]) is done again once. 2: up to an
/// empty page (before, a page shorter than asked ended it, and the older sessions were never read).
pub const READ_AS: u32 = 2;

impl Progress {
    /// Starts the backfill again for each vehicle (Tesla id, the car it is matched to now) whose history was read
    /// for another car (or none), or read an older way ([`READ_AS`]): the sessions read again then carry the car,
    /// and match its charges. Returns the vehicles started again.
    pub fn rematched(&mut self, vehicles: &[(String, Option<model::CarId>)]) -> Vec<String> {
        let mut again = Vec::new();
        for (tid, car) in vehicles {
            if self.read_otherwise(tid, *car) {
                self.backfill.remove(tid);
                again.push(tid.clone());
            }
        }
        again
    }

    /// Whether the history of the vehicle `tid` was read for another car than `car`, or an older way ([`READ_AS`]).
    pub fn read_otherwise(&self, tid: &str, car: Option<model::CarId>) -> bool {
        self.backfill.get(tid).is_some_and(|b| b.car != Some(car) || b.read_as < READ_AS)
    }

    /// Whether a backfill is not done for some vehicle of `vehicles` (Tesla ids).
    pub fn backfilling(&self, vehicles: &[String]) -> bool {
        vehicles.iter().any(|v| !self.backfill.get(v).is_some_and(|b| b.done))
    }

    /// `off` (nothing read yet), `running` or `done`, over `vehicles`.
    pub fn backfill_word(&self, vehicles: &[String]) -> &'static str {
        if self.backfill.is_empty() {
            "off"
        } else if self.backfilling(vehicles) {
            "running"
        } else {
            "done"
        }
    }

    pub fn note_error(&mut self, e: ErrorInfo, first_ms: u64, max_ms: u64) {
        let wait = first_ms.saturating_mul(1u64 << self.errors.min(16)).min(max_ms);
        self.wait_until_ms = e.at_ms.saturating_add(wait);
        self.errors += 1;
        self.last_error = Some(e);
    }

    pub fn note_ok(&mut self) {
        self.errors = 0;
        self.last_error = None;
    }

    /// Whether Tesla would not give the PDF of `key` [`PDF_TRIES`] times: asked for only once a month from then on.
    pub fn pdf_given_up(&self, key: &str) -> bool {
        self.pdf_failed.get(key).is_some_and(|(_, tries)| *tries >= PDF_TRIES)
    }

    /// The clock went back by `back_ms`: what is due moves back as far.
    pub fn clock_back(&mut self, back_ms: u64) {
        let earlier = |t: &mut u64| *t = t.saturating_sub(back_ms);
        earlier(&mut self.next_check_ms);
        earlier(&mut self.wait_until_ms);
        if let Some(t) = &mut self.last_check_ms {
            earlier(t);
        }
        // (a PDF given up by an older server is due, not to come)
        self.pdf_failed.values_mut().filter(|(t, _)| *t != u64::MAX).for_each(|(t, _)| earlier(t));
    }

    /// Nothing is due later than it could have been set at `now_ms` (the saved times of a clock that ran ahead):
    /// the check within `check_ms`, the wait within `wait_ms`; a PDF further off than its longest wait is due.
    pub fn cap(&mut self, now_ms: u64, check_ms: u64, wait_ms: u64) {
        self.next_check_ms = self.next_check_ms.min(now_ms.saturating_add(check_ms));
        self.wait_until_ms = self.wait_until_ms.min(now_ms.saturating_add(wait_ms));
        let late = now_ms.saturating_add(PDF_RETRY_LATE_MS);
        self.pdf_failed.values_mut().filter(|(t, _)| *t > late).for_each(|(t, _)| *t = now_ms);
    }

    /// A DC charge ended at `now_ms`: look for its invoice `after_ms` later (Tesla makes it when the cable is
    /// unlatched and the session is billed).
    pub fn soon(&mut self, now_ms: u64, after_ms: u64) {
        self.next_check_ms = self.next_check_ms.min(now_ms + after_ms);
    }
}

/// A page of the history: its sessions, and how many records it held (a short page is the last).
#[derive(Debug, Clone, PartialEq)]
pub struct Page {
    pub sessions: Vec<Session>,
    pub records: usize,
}

fn text(v: &Value, k: &str) -> Option<String> {
    match v.get(k)? {
        Value::String(s) => Some(s.trim().chars().filter(|c| !c.is_control()).take(200).collect::<String>()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
    .filter(|s| !s.is_empty())
}

fn num(v: &Value, k: &str) -> Option<f64> {
    match v.get(k)? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
    .filter(|x: &f64| x.is_finite())
}

fn round(v: f64, places: i32) -> f64 {
    let m = 10f64.powi(places);
    (v * m).round() / m
}

/// The records of a history answer: `{ data: [...] }`, `{ response: { data: [...] } }` or `{ response: [...] }`; a
/// `data` of `null` holds none.
fn records(v: &Value) -> Option<&Vec<Value>> {
    static NONE: Vec<Value> = Vec::new();
    let data = v.get("data").or_else(|| v.get("response").and_then(|r| r.get("data")));
    if data.is_some_and(Value::is_null) {
        return Some(&NONE);
    }
    v.get("data")
        .and_then(Value::as_array)
        .or_else(|| v.get("response").and_then(|r| r.get("data")).and_then(Value::as_array))
        .or_else(|| v.get("response").and_then(Value::as_array))
        .or_else(|| v.as_array())
}

/// Reads a history page. `None`: not a history answer.
pub fn page(v: &Value) -> Option<Page> {
    let recs = records(v)?;
    Some(Page { records: recs.len(), sessions: recs.iter().filter_map(session).collect() })
}

/// One record of the history (none without an id or a start time).
pub fn session(r: &Value) -> Option<Session> {
    let id = text(r, "sessionId").or_else(|| text(r, "id"))?;
    let (start_ms, offset) = text(r, "chargeStartDateTime").as_deref().and_then(parse_time_offset)?;
    let stop = text(r, "chargeStopDateTime").as_deref().and_then(parse_time);
    let unlatch = text(r, "unlatchDateTime").as_deref().and_then(parse_time);
    let end_ms = stop.or(unlatch).unwrap_or(start_ms).max(start_ms);
    let mut fees = Vec::new();
    for f in r.get("fees").and_then(Value::as_array).into_iter().flatten() {
        let kind = match text(f, "feeType").map(|t| t.to_ascii_uppercase()).as_deref() {
            Some("CHARGING") => "charging",
            Some("PARKING" | "IDLE" | "CONGESTION") => "idle",
            _ => "other",
        };
        // what is owed after credits (free Supercharging), else what was due
        let Some(amount) = num(f, "netDue").or_else(|| num(f, "totalDue")) else { continue };
        // billed in steps (the base, then tiers: by the minute, a tier for each band of the car's power): the rate of
        // the one step used, else what was due over all of them
        let steps: Vec<(f64, Option<f64>)> = [
            ("usageBase", "rateBase"),
            ("usageTier1", "rateTier1"),
            ("usageTier2", "rateTier2"),
            ("usageTier3", "rateTier3"),
            ("usageTier4", "rateTier4"),
        ]
        .iter()
        .filter_map(|(u, r)| num(f, u).filter(|u| *u > 0.0).map(|u| (u, num(f, r))))
        .collect();
        let usage: f64 = steps.iter().map(|s| s.0).sum();
        let rate = match steps.as_slice() {
            [] => num(f, "rateBase"),
            [(_, r)] => r.or_else(|| num(f, "rateBase")),
            _ => num(f, "totalDue").or(Some(amount)).map(|due| round(due / usage, 5)),
        };
        let unit = text(f, "uom").map(|u| u.to_ascii_lowercase()).map(|u| match u.as_str() {
            "kwh" => "kwh".to_string(),
            "min" | "mins" | "minute" | "minutes" => "min".to_string(),
            other => other.chars().take(8).collect(),
        });
        fees.push(Fee {
            kind: kind.into(),
            amount: round(amount, 2),
            rate,
            usage: (usage > 0.0).then(|| round(usage, 3)),
            unit,
            currency: text(f, "currencyCode").map(|c| c.to_ascii_uppercase()).filter(|c| c.len() == 3),
        });
    }
    // a fee that is owed nothing and billed nothing says nothing
    fees.retain(|f| f.amount != 0.0 || f.usage.is_some_and(|u| u > 0.0));
    // (a record whose fees name no currency: the record's own, else the country's)
    let currency = fees
        .iter()
        .find_map(|f| f.currency.clone())
        .or_else(|| text(r, "currencyCode").map(|c| c.to_ascii_uppercase()).filter(|c| c.len() == 3))
        .or_else(|| text(r, "countryCode").and_then(|c| currency_of_country(&c)).map(str::to_string));
    let total = (!fees.is_empty()).then(|| round(fees.iter().map(|f| f.amount).sum(), 2));
    let sum_of = |kind: &str, unit: &str| {
        let v: Vec<f64> =
            fees.iter().filter(|f| f.kind == kind && f.unit.as_deref() == Some(unit)).filter_map(|f| f.usage).collect();
        (!v.is_empty()).then(|| round(v.iter().sum(), 3))
    };
    let kwh_billed = sum_of("charging", "kwh");
    let minutes_billed = sum_of("charging", "min");
    let invoice =
        r.get("invoices").and_then(Value::as_array).and_then(|a| a.iter().find(|i| text(i, "contentId").is_some()));
    Some(Session {
        id,
        vin: text(r, "vin").filter(|v| v.len() == 17).map(crate::FullVin::new),
        site: text(r, "siteLocationName"),
        lat: None,
        lon: None,
        country_code: text(r, "countryCode").filter(|c| c.len() == 2),
        start_ms,
        end_ms,
        currency,
        total,
        kwh_billed,
        minutes_billed,
        fees,
        invoice_id: invoice
            .and_then(|i| text(i, "contentId"))
            .filter(|c| c.len() <= 120 && c.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))),
        invoice_name: invoice.and_then(|i| text(i, "fileName")),
        local_times: !offset,
    })
}

/// The currency of a country Tesla has Superchargers in (ISO 3166 alpha-2), for a record that names none.
pub fn currency_of_country(cc: &str) -> Option<&'static str> {
    const EURO: &[&str] = &[
        "AT", "BE", "CY", "DE", "EE", "ES", "FI", "FR", "GR", "HR", "IE", "IT", "LT", "LU", "LV", "MT", "NL", "PT",
        "SI", "SK",
    ];
    let cc = cc.trim().to_ascii_uppercase();
    if EURO.contains(&cc.as_str()) {
        return Some("EUR");
    }
    Some(match cc.as_str() {
        "US" | "PR" => "USD",
        "CA" => "CAD",
        "MX" => "MXN",
        "GB" => "GBP",
        "NO" => "NOK",
        "SE" => "SEK",
        "DK" => "DKK",
        "IS" => "ISK",
        "CH" | "LI" => "CHF",
        "PL" => "PLN",
        "CZ" => "CZK",
        "HU" => "HUF",
        "RO" => "RON",
        "TR" => "TRY",
        "IL" => "ILS",
        "AE" => "AED",
        "SA" => "SAR",
        "AU" => "AUD",
        "NZ" => "NZD",
        "JP" => "JPY",
        "KR" => "KRW",
        "CN" => "CNY",
        "HK" => "HKD",
        "MO" => "MOP",
        "TW" => "TWD",
        "SG" => "SGD",
        "MY" => "MYR",
        "TH" => "THB",
        "PH" => "PHP",
        "CL" => "CLP",
        _ => return None,
    })
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// An RFC 3339 time (`2026-07-27T11:43:45-07:00`, `...Z`, fractions of a second taken) as ms since the epoch. A time
/// with no offset is read as if UTC ([`parse_time_offset`] says which it was).
pub fn parse_time(s: &str) -> Option<u64> {
    parse_time_offset(s).map(|t| t.0)
}

/// [`parse_time`], and whether the time named its offset (`Z` or `+hh:mm`): false for a local time with none, read
/// as if UTC.
pub fn parse_time_offset(s: &str) -> Option<(u64, bool)> {
    let b = s.trim().as_bytes();
    let digits = |r: std::ops::Range<usize>| -> Option<i64> {
        let part = b.get(r)?;
        part.iter().all(u8::is_ascii_digit).then(|| part.iter().fold(0i64, |a, d| a * 10 + i64::from(d - b'0')))
    };
    if b.len() < 19
        || b[4] != b'-'
        || b[7] != b'-'
        || !(b[10] == b'T' || b[10] == b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let (y, mo, d) = (digits(0..4)?, digits(5..7)?, digits(8..10)?);
    let (h, mi, sec) = (digits(11..13)?, digits(14..16)?, digits(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    let mut i = 19;
    let mut ms = 0i64;
    if b.get(i) == Some(&b'.') {
        i += 1;
        let start = i;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        let frac = &b[start..i];
        for (k, c) in frac.iter().take(3).enumerate() {
            ms += i64::from(c - b'0') * [100, 10, 1][k];
        }
    }
    let offset_s = match b.get(i) {
        None => 0,
        Some(b'Z' | b'z') => 0,
        Some(sign @ (b'+' | b'-')) => {
            let oh = digits(i + 1..i + 3)?;
            let om = if b.get(i + 3) == Some(&b':') { digits(i + 4..i + 6)? } else { digits(i + 3..i + 5)? };
            let o = oh * 3600 + om * 60;
            if *sign == b'+' { o } else { -o }
        }
        _ => return None,
    };
    let secs = days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + sec - offset_s;
    u64::try_from(secs * 1000 + ms).ok().map(|t| (t, b.get(i).is_some()))
}

/// The key a session is kept under: `tesla-<id>`, the id's characters other than letters, digits, `_`, `.` and `-`
/// dropped (none when nothing is left).
pub fn key_of(id: &str) -> Option<String> {
    let id: String = id.chars().filter(|c| c.is_ascii_alphanumeric() || "_.-".contains(*c)).take(120).collect();
    (!id.is_empty()).then(|| format!("tesla-{id}"))
}

/// The history path of a page. The VIN goes in the query because Tesla asks for it; it is checked to be one.
pub fn history_path(vin: &crate::FullVin, page: u32) -> Option<String> {
    let v = vin.expose();
    (v.len() == 17 && v.bytes().all(|b| b.is_ascii_alphanumeric())).then(|| {
        format!(
            "/mobile-app/charging/history?vin={v}&deviceLanguage=en&deviceCountry=US&operationName=getChargingHistoryV2\
             &pageNo={page}&pageSize={PAGE_SIZE}"
        )
    })
}

/// The path of an invoice's PDF (`id` as [`session`] checked it).
pub fn invoice_path(id: &str, vin: Option<&crate::FullVin>) -> Option<String> {
    let ok = !id.is_empty() && id.len() <= 120 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b));
    if !ok {
        return None;
    }
    let vin = vin.map(|v| v.expose()).filter(|v| v.len() == 17 && v.bytes().all(|b| b.is_ascii_alphanumeric()));
    Some(match vin {
        Some(v) => format!("/mobile-app/charging/invoice/{id}?deviceLanguage=en&deviceCountry=US&vin={v}"),
        None => format!("/mobile-app/charging/invoice/{id}?deviceLanguage=en&deviceCountry=US"),
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::json;

    #[test]
    fn times() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_time("2026-07-27T11:43:45-07:00"), parse_time("2026-07-27T18:43:45Z"));
        assert_eq!(parse_time("2026-07-27T18:43:45.250Z").unwrap() % 1000, 250);
        assert_eq!(parse_time("2026-07-27T20:43:45+0200"), parse_time("2026-07-27T18:43:45Z"));
        assert_eq!(parse_time("2026-02-30T00:00:00"), parse_time("2026-03-02T00:00:00Z"));
        assert!(parse_time("27/07/2026").is_none());
        assert!(parse_time("2026-07-27T25:00:00Z").is_none());
        // a time with no offset is said to be one
        assert_eq!(parse_time_offset("2026-07-27T18:43:45Z").map(|t| t.1), Some(true));
        assert_eq!(parse_time_offset("2026-07-27T11:43:45-07:00").map(|t| t.1), Some(true));
        assert_eq!(parse_time_offset("2026-07-27T18:43:45").map(|t| t.1), Some(false));
        assert_eq!(parse_time_offset("2026-07-27T18:43:45.5").map(|t| t.1), Some(false));
    }

    /// Made-up records of each shape a session can have: billed by the minute in tiers, free (a credit), billed
    /// nothing yet, with a congestion fee, with no currency on its fees, with local times.
    #[test]
    fn made_up_records_of_every_shape() {
        let rec = |fees: serde_json::Value| {
            json!({"sessionId": 42, "siteLocationName": "Made-up Supercharger", "countryCode": "US",
                "chargeStartDateTime": "2026-03-01T10:00:00Z", "chargeStopDateTime": "2026-03-01T10:30:00Z",
                "fees": fees})
        };
        // by the minute, two power tiers: the rate is what was due over the minutes
        let s = session(&rec(json!([{"feeType": "CHARGING", "currencyCode": "EUR", "rateBase": 0, "usageBase": 0,
            "rateTier1": 0.2, "usageTier1": 10, "rateTier2": 0.1, "usageTier2": 20, "totalDue": 4.0, "netDue": 4.0,
            "uom": "min"}])))
        .unwrap();
        assert_eq!((s.total, s.minutes_billed, s.kwh_billed), (Some(4.0), Some(30.0), None));
        assert_eq!(s.fees[0].rate, Some(0.13333));
        // one tier used: its own rate
        let s = session(&rec(json!([{"feeType": "CHARGING", "currencyCode": "EUR", "rateTier2": 0.31,
            "usageTier2": 12, "totalDue": 3.72, "netDue": 3.72, "uom": "kwh"}])))
        .unwrap();
        assert_eq!((s.fees[0].rate, s.kwh_billed), (Some(0.31), Some(12.0)));
        // free: billed energy, nothing owed after the credit
        let s = session(&rec(json!([{"feeType": "CHARGING", "currencyCode": "USD", "rateBase": 0.4, "usageBase": 20,
            "totalDue": 8.0, "netDue": 0, "uom": "kwh"}])))
        .unwrap();
        assert_eq!((s.total, s.kwh_billed, s.currency.as_deref()), (Some(0.0), Some(20.0), Some("USD")));
        // not billed yet: no total (read again later)
        let s = session(&rec(json!([]))).unwrap();
        assert_eq!(s.total, None);
        // a congestion fee is a fee for the time at the stall
        let s = session(&rec(json!([
            {"feeType": "CHARGING", "currencyCode": "USD", "rateBase": 0.5, "usageBase": 10, "totalDue": 5,
             "netDue": 5, "uom": "kwh"},
            {"feeType": "CONGESTION", "currencyCode": "USD", "rateBase": 1, "usageBase": 2, "totalDue": 2,
             "netDue": 2, "uom": "min"}])))
        .unwrap();
        assert_eq!((s.total, s.fees[1].kind.as_str()), (Some(7.0), "idle"));
        // no currency on the fees: the country's
        let s = session(&rec(json!([{"feeType": "CHARGING", "rateBase": 0.5, "usageBase": 10, "totalDue": 5,
            "netDue": 5, "uom": "kwh"}])))
        .unwrap();
        assert_eq!(s.currency.as_deref(), Some("USD"));
        assert_eq!(currency_of_country("de"), Some("EUR"));
        assert_eq!(currency_of_country("ZZ"), None);
        // local times are said to be
        let mut r = rec(json!([]));
        r["chargeStartDateTime"] = json!("2026-03-01T10:00:00");
        assert!(session(&r).unwrap().local_times);
        assert!(!session(&rec(json!([]))).unwrap().local_times);
    }

    #[test]
    fn a_made_up_record() {
        let r = json!({"sessionId": 1234567, "vin": "5YJ3E1EA0PF000001", "siteLocationName": "Made-up Supercharger",
            "chargeStartDateTime": "2026-07-27T11:43:45-07:00", "chargeStopDateTime": "2026-07-27T12:08:35-07:00",
            "unlatchDateTime": "2026-07-27T12:25:31-07:00", "countryCode": "US",
            "fees": [
                {"feeType": "CHARGING", "currencyCode": "USD", "rateBase": 0.46, "usageBase": 40, "usageTier1": 0,
                 "usageTier2": 0, "totalDue": 18.4, "netDue": 18.4, "uom": "kwh"},
                {"feeType": "PARKING", "currencyCode": "USD", "rateBase": 1.0, "usageBase": 3, "totalDue": 3,
                 "netDue": 3, "uom": "min"},
                {"feeType": "PARKING", "currencyCode": "USD", "pricingType": "NO_CHARGE", "totalDue": 0, "netDue": 0,
                 "uom": "min"}],
            "invoices": [{"fileName": "MADE-UP-1.pdf", "contentId": "made-up-1", "invoiceType": "IMMEDIATE"}]});
        let s = session(&r).unwrap();
        assert_eq!(s.id, "1234567");
        assert_eq!(s.fees.len(), 2);
        assert_eq!(s.total, Some(21.4));
        assert_eq!(s.currency.as_deref(), Some("USD"));
        assert_eq!(s.kwh_billed, Some(40.0));
        assert_eq!(s.invoice_id.as_deref(), Some("made-up-1"));
        assert_eq!(s.end_ms - s.start_ms, (24 * 60 + 50) * 1000);
        assert!(!format!("{s:?}").contains("000001"));
        let p = page(&json!({"response": {"data": [r.clone(), {"nothing": 1}]}, "totalResults": 2})).unwrap();
        assert_eq!((p.records, p.sessions.len()), (2, 1));
        assert!(page(&json!({"data": [r]})).is_some());
        assert!(page(&json!({"error": "x"})).is_none());
    }

    #[test]
    fn paths_carry_only_checked_values() {
        let vin = crate::FullVin::new("5YJ3E1EA0PF000001");
        assert!(history_path(&vin, 3).unwrap().contains("&pageNo=3&pageSize=25"));
        assert!(history_path(&crate::FullVin::new("5YJ3E1EA0PF00000&"), 0).is_none());
        assert!(invoice_path("../x", None).is_none());
        assert_eq!(
            invoice_path("made-up-1", None).as_deref(),
            Some("/mobile-app/charging/invoice/made-up-1?deviceLanguage=en&deviceCountry=US")
        );
    }

    #[test]
    fn progress_waits_longer_after_each_error() {
        let mut p = Progress::default();
        p.note_error(ErrorInfo { code: "x".into(), message: "x".into(), at_ms: 0 }, 1000, 10_000);
        assert_eq!(p.wait_until_ms, 1000);
        p.note_error(ErrorInfo { code: "x".into(), message: "x".into(), at_ms: 0 }, 1000, 10_000);
        assert_eq!(p.wait_until_ms, 2000);
        p.note_ok();
        assert_eq!(p.errors, 0);
        p.next_check_ms = u64::MAX;
        p.soon(100, 50);
        assert_eq!(p.next_check_ms, 150);
        assert_eq!(p.backfill_word(&["1".into()]), "off");
    }

    #[test]
    fn saved_times_follow_the_clock_and_a_pdf_given_up_is_due() {
        const DAY: u64 = 86_400_000;
        let now = 1_800_000_000_000;
        let mut p = Progress { next_check_ms: now + DAY, wait_until_ms: now + 1000, ..Progress::default() };
        p.last_check_ms = Some(now);
        p.pdf_failed.insert("later".into(), (now + DAY, 1));
        p.pdf_failed.insert("given-up".into(), (u64::MAX, PDF_TRIES));
        assert!(p.pdf_given_up("given-up") && !p.pdf_given_up("later") && !p.pdf_given_up("none"));
        p.clock_back(DAY);
        assert_eq!((p.next_check_ms, p.wait_until_ms, p.last_check_ms), (now, now + 1000 - DAY, Some(now - DAY)));
        assert_eq!(p.pdf_failed["later"], (now, 1));
        // saved by a clock a year ahead: not later than they could be set now
        p.next_check_ms = now + 365 * DAY;
        p.wait_until_ms = now + 365 * DAY;
        p.pdf_failed.insert("ahead".into(), (now + 365 * DAY, 2));
        p.cap(now, DAY, 2 * DAY);
        assert_eq!((p.next_check_ms, p.wait_until_ms), (now + DAY, now + 2 * DAY));
        assert_eq!((p.pdf_failed["ahead"], p.pdf_failed["given-up"]), ((now, 2), (now, PDF_TRIES)));
        assert_eq!(p.pdf_failed["later"], (now, 1), "what is due stays as it is");
    }

    #[test]
    fn a_vehicle_matched_after_its_history_was_read_is_read_again() {
        let done = |car| Backfill { next_page: 3, done: true, car, read_as: READ_AS, ..Default::default() };
        let mut p = Progress::default();
        p.backfill.insert("1001".into(), done(Some(None))); // read while not matched
        p.backfill.insert("1002".into(), done(Some(Some(7)))); // read for car 7, still car 7
        p.backfill.insert("1003".into(), done(None)); // saved before the car was kept: read again once
        let again = p.rematched(&[("1001".into(), Some(7)), ("1002".into(), Some(7)), ("1003".into(), Some(8))]);
        assert_eq!(again, vec!["1001".to_string(), "1003".to_string()]);
        assert!(!p.backfill.contains_key("1001") && !p.backfill.contains_key("1003"));
        assert!(p.backfill["1002"].done);
        // the same match again: nothing more to read
        p.backfill.insert("1001".into(), done(Some(Some(7))));
        assert!(p.rematched(&[("1001".into(), Some(7)), ("1002".into(), Some(7))]).is_empty());
        // unmatched again (left out or another car): read again for the new state
        assert_eq!(p.rematched(&[("1002".into(), None)]), vec!["1002".to_string()]);
        assert!(p.backfilling(&["1002".into()]));
        // read an older way (saved before `read_as`): read again once, then not again
        let mut old = done(Some(Some(7)));
        old.read_as = 0;
        p.backfill.insert("1004".into(), old);
        assert_eq!(p.rematched(&[("1004".into(), Some(7))]), vec!["1004".to_string()]);
        p.backfill.insert("1004".into(), done(Some(Some(7))));
        assert!(p.rematched(&[("1004".into(), Some(7))]).is_empty());
        let saved: Backfill = serde_json::from_str(r#"{"next_page":3,"done":true,"car":7}"#).unwrap();
        assert_eq!(saved.read_as, 0);
    }
}
