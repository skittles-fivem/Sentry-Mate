//! The charging costs TeslaFi lists, read only when an admin turned them on (`/integrations/teslafi` `invoices`).
//!
//! TeslaFi's documented API (`feed.php`) has no command for charges, costs or invoices; TeslaFi fetches Tesla's
//! Supercharger invoices for its own pages, but no public TeslaFi document gives a way to download them. Its charge
//! log can be read as `history.php?command=charges&dateFrom=YYYY-MM-DD&dateTo=YYYY-MM-DD` (the same token, in the
//! `Authorization` header): this crate takes from each charge the cost TeslaFi lists (`cost`, else `chargeCost`,
//! `totalCost`, `superchargerCost`), its times, place and energy, and never a PDF. A charge with no cost (none, 0 or
//! below 0) is left out; a cost is read with either decimal mark (`12.50`, `12,50`).
//! The path is built from numbers only (two dates): no text from anywhere goes into it.
//!
//! The backfill reads the log [`CHUNK_DAYS`] at a time back from today to [`OLDEST_DAY`]: months with no charge (a
//! car stored, TeslaFi paused) do not end it, as older charges may be before them. A window whose answer is larger
//! than [`crate::http::HISTORY_CAP`] is asked again in halves (down to a day), and the window doubles again after each
//! answer that fits (back to a size found too large only after a few fit in a row). A single day larger than that is
//! passed over and kept ([`Progress::skipped_days`]): its error stays until a read of it works, and once the backfill
//! is done each such day is asked alone again, one a day. Then the last [`CHECK_DAYS`] days once a day, and soon after
//! a charge ends; after a longer stop, everything since the last good check, in the same windows
//! ([`Progress::window`]). A history read for another car, or by an older server ([`READ_AS`]), is read again
//! ([`Progress::read_for`]). One request per tick, in the poller's gap ([`crate::poller`]); TeslaFi's 429 is waited out
//! there as for the polls.

use crate::api::FeedError;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const CHUNK_DAYS: i64 = 90;
pub const CHECK_DAYS: i64 = 14;
/// Answers that fit in a row before a window grows back to a size found too large ([`Progress::failed_days`]).
pub const FITS_BEFORE_RETRY: u32 = 4;
/// The first day the backfill reaches back to (days since the epoch of 2012-01-01).
pub const OLDEST_DAY: i64 = 15_340;
/// How the log is read now: one read an older way ([`Progress::read_as`]) is read again once. 1: back to
/// [`OLDEST_DAY`] (before, half a year with no charge ended it), and every day since the last good check (before, the
/// last [`CHECK_DAYS`] only).
pub const READ_AS: u32 = 1;

/// The TeslaFi car the log is read for: the costs carry it and the car it is matched to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reader {
    /// `fv1`, `fv2`, ...
    pub vehicle: String,
    /// The car it was matched to when the log was read for it: another match reads the log again.
    pub car: model::CarId,
    /// The first day (since the epoch) read again then: [`OLDEST_DAY`] when the whole log was read for it, else that
    /// of its first check (the costs before it are another TeslaFi car's).
    pub first_day: i64,
}

/// How far TeslaFi's costs are read, saved with the account's pacing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    /// The backfill reads back from this day (days since the epoch; none: not started).
    #[serde(default)]
    pub backfill_before: Option<i64>,
    #[serde(default)]
    pub backfill_done: bool,
    /// How the log was read ([`READ_AS`]; 0 in a progress saved before this was kept).
    #[serde(default)]
    pub read_as: u32,
    /// The car the log was read for last.
    #[serde(default)]
    pub reader: Option<Reader>,
    /// The log is read up to this day (days since the epoch): the day the backfill started, then the last day of the
    /// checks.
    #[serde(default)]
    pub read_to: Option<i64>,
    /// The next day of a check too long for one window, while it goes on, or of a log read again
    /// ([`Progress::read_for`]).
    #[serde(default)]
    pub check_from: Option<i64>,
    /// Days the backfill asks for at once, when fewer than [`CHUNK_DAYS`] (TeslaFi's answer for more was larger than
    /// [`crate::http::HISTORY_CAP`]); doubled again after each answer that fit.
    #[serde(default)]
    pub chunk_days: Option<i64>,
    /// The last window found too large (days): the window grows back to it only after [`FITS_BEFORE_RETRY`] answers
    /// in a row fit at the size below, not at the next one (a stretch dense all along asked every other time in a
    /// window too large to read).
    #[serde(default)]
    pub failed_days: Option<i64>,
    /// Answers in a row that fit since the window last changed.
    #[serde(default)]
    pub fits: u32,
    /// Days whose log alone was larger than [`crate::http::HISTORY_CAP`] (days since the epoch): passed over, their
    /// costs not read, and said so ([`Progress::skipped_error`]) until a later read of them works.
    #[serde(default)]
    pub skipped_days: Vec<i64>,
    /// The last day passed over that was asked alone again, and when (`(today, day)`, days since the epoch).
    #[serde(default)]
    pub retried: Option<(i64, i64)>,
    #[serde(default)]
    pub last_check_ms: Option<u64>,
    #[serde(default)]
    pub next_check_ms: u64,
    #[serde(default)]
    pub wait_until_ms: u64,
    #[serde(default)]
    pub errors: u32,
    #[serde(default)]
    pub last_error: Option<crate::store::ErrorInfo>,
    #[serde(default)]
    pub day: u64,
    #[serde(default)]
    pub requests_today: u64,
    /// Charges with a cost read so far.
    #[serde(default)]
    pub found: u64,
}

impl Progress {
    pub fn backfill_word(&self) -> &'static str {
        match (self.backfill_before, self.backfill_done) {
            (None, _) => "off",
            (Some(_), done) if !done || self.check_from.is_some() => "running",
            _ => "done",
        }
    }

    /// Whether the log was read for another car than the one `vehicle` is matched to now, or an older way
    /// ([`READ_AS`]).
    pub fn read_otherwise(&self, vehicle: &str, car: model::CarId) -> bool {
        self.backfill_before.is_some()
            && (self.read_as < READ_AS || self.reader.as_ref().is_some_and(|r| r.vehicle == vehicle && r.car != car))
    }

    /// Notes that the log is read for `vehicle`, matched to `car`, from now on. One read otherwise
    /// ([`Progress::read_otherwise`]) is read again (the costs are kept one per charge: those read again take the place
    /// of the old ones). The log does not say which car a charge was of, and the costs of a car sold must not all
    /// become the present one's: another match reads again only from the first day read for `vehicle`, and for an
    /// account with `several` cars an older server's backfill goes on from where it ended instead.
    pub fn read_for(&mut self, vehicle: &str, car: model::CarId, several: bool, today: i64) {
        let older = self.backfill_before.is_some() && self.read_as < READ_AS;
        let known = self.reader.as_ref().filter(|r| !older && r.vehicle == vehicle).map(|r| (r.car, r.first_day));
        let first_day = if let Some((read_for, first_day)) = known {
            if read_for != car && self.backfill_before.is_some() {
                self.read_again(first_day);
            }
            first_day
        } else {
            // what was being read again for another car is not read on for this one
            self.check_from = None;
            self.backfill_done = self.backfill_before.is_some_and(|d| d <= OLDEST_DAY);
            if older {
                self.read_to = self.last_check_ms.map(|t| (t / 86_400_000) as i64);
            }
            let again = older && !several;
            if again {
                self.read_again(OLDEST_DAY);
            }
            let whole = again || self.backfill_before.is_none();
            if whole { OLDEST_DAY } else { self.check_start(today) }
        };
        self.read_as = READ_AS;
        self.reader = Some(Reader { vehicle: vehicle.to_string(), car, first_day });
    }

    /// Reads the log again from `first_day` on, as a check: at once, or after a backfill it does not cover.
    fn read_again(&mut self, first_day: i64) {
        self.check_from = Some(first_day);
        self.next_check_ms = 0;
        if first_day <= OLDEST_DAY {
            self.backfill_done = true;
        }
    }

    /// The first day of the next check: [`CHECK_DAYS`] before the first day not read yet.
    fn check_start(&self, today: i64) -> i64 {
        (self.read_to.map_or(today, |d| (d + 1).min(today)) - CHECK_DAYS).max(OLDEST_DAY)
    }

    /// The days to ask for next, first and last: the backfill's next window back, or the check's: the last
    /// [`CHECK_DAYS`] days, from as long before the last good check when that was not a day ago, a window at a time.
    pub fn window(&self, today: i64) -> (i64, i64) {
        let chunk = self.chunk_days.unwrap_or(CHUNK_DAYS).clamp(1, CHUNK_DAYS);
        if self.backfill_done {
            let from = self.check_from.unwrap_or_else(|| self.check_start(today));
            let from = from.clamp(OLDEST_DAY, today.max(OLDEST_DAY));
            (from, (from + chunk - 1).min(today))
        } else {
            let before = self.backfill_before.unwrap_or(today + 1);
            ((before - chunk).max(OLDEST_DAY), before - 1)
        }
    }

    /// The window `from..=to` ([`Progress::window`]) is read, or a day passed over: the next one follows, or the
    /// backfill or the check is done, and the next check is `check_ms` later.
    pub fn window_done(&mut self, (from, to): (i64, i64), today: i64, now_ms: u64, check_ms: u64) {
        if !self.backfill_done {
            self.backfill_before = Some(from);
            if from > OLDEST_DAY {
                return;
            }
            self.backfill_done = true;
        } else if to < today {
            self.check_from = Some(to + 1);
            self.read_to = self.read_to.max(Some(to));
            return;
        } else {
            self.check_from = None;
            self.read_to = Some(today);
            // (a backfill cut short by a read of the whole log again is done with it)
            self.backfill_before = Some(OLDEST_DAY);
        }
        self.last_check_ms = Some(now_ms);
        // (days to read again wait for the backfill only)
        self.next_check_ms = if self.check_from.is_some() { now_ms } else { now_ms + check_ms };
    }

    /// The day passed over to ask alone again `today`, once the backfill is done: one a day, each in turn, and none
    /// that the day's check reads anyway.
    pub fn retry_due(&self, today: i64) -> Option<i64> {
        if !self.backfill_done || self.retried.is_some_and(|(on, _)| on == today) {
            return None;
        }
        let old = self.skipped_days.iter().copied().filter(|d| *d < today - CHECK_DAYS);
        let after = self.retried.map(|(_, d)| d);
        old.clone().find(|d| after.is_some_and(|a| *d > a)).or_else(|| old.min())
    }

    /// The error that stays while days are passed over ([`Progress::skipped_days`]).
    pub fn skipped_error(&self, at_ms: u64) -> Option<crate::store::ErrorInfo> {
        let (first, last) = (self.skipped_days.first()?, self.skipped_days.last()?);
        let n = self.skipped_days.len();
        let which =
            if n == 1 { date(*first) } else { format!("{n} days between {} and {}", date(*first), date(*last)) };
        Some(crate::store::ErrorInfo {
            code: "too_large".into(),
            message: format!(
                "TeslaFi's charge log of {which} is larger than {} MB: the costs of {} are not read",
                crate::http::HISTORY_CAP >> 20,
                if n == 1 { "that day" } else { "those days" }
            ),
            at_ms,
        })
    }

    pub fn note_error(&mut self, e: crate::store::ErrorInfo, first_ms: u64, max_ms: u64) {
        let wait = first_ms.saturating_mul(1u64 << self.errors.min(16)).min(max_ms);
        self.wait_until_ms = e.at_ms.saturating_add(wait);
        self.errors += 1;
        self.last_error = Some(e);
    }
}

fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `YYYY-MM-DD` of a day since the epoch.
pub fn date(days: i64) -> String {
    let (y, m, d) = civil(days);
    format!("{y:04}-{m:02}-{d:02}")
}

/// The path of the charges of `[from_day, to_day]` (days since the epoch): numbers only.
pub fn path(from_day: i64, to_day: i64) -> String {
    format!("/history.php?command=charges&dateFrom={}&dateTo={}", date(from_day), date(to_day))
}

/// The records of an answer: an array, or one under `data`, `charges`, `items` or `results` (a token TeslaFi does not
/// take, or anything else, is an error).
pub fn records(status: u16, retry_after_s: Option<u64>, body: &[u8]) -> Result<Vec<Value>, FeedError> {
    match status {
        200 => {}
        401 => return Err(FeedError::Refused),
        403 => return Err(crate::api::forbidden(body)),
        404 | 410 => return Err(FeedError::NotEnabled),
        429 => return Err(FeedError::RateLimited { retry_after_s }),
        300..=399 => return Err(FeedError::Redirect),
        s => return Err(FeedError::Server(s)),
    }
    let text = String::from_utf8_lossy(body);
    let t = text.trim_start();
    if t.starts_with("This command is not enabled") {
        return Err(FeedError::NotEnabled);
    }
    let v: Value = serde_json::from_str(t).map_err(|_| FeedError::NotData)?;
    if let Some(r) = v.get("response")
        && r.get("result").and_then(Value::as_str).is_some_and(|x| x.eq_ignore_ascii_case("unauthorized"))
    {
        return Err(FeedError::Refused);
    }
    let list = v
        .as_array()
        .or_else(|| ["data", "charges", "items", "results"].iter().find_map(|k| v.get(*k).and_then(Value::as_array)));
    list.cloned().ok_or(FeedError::NotData)
}

fn text(v: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| match v.get(*k)? {
        Value::String(s) => {
            Some(s.trim().chars().filter(|c| !c.is_control()).take(200).collect::<String>()).filter(|s| !s.is_empty())
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    })
}

fn num(v: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter()
        .find_map(|k| match v.get(*k)? {
            Value::Number(n) => n.as_f64(),
            // either decimal mark, as for a cost on the same row ([`amount`])
            Value::String(s) => amount(s),
            _ => None,
        })
        .filter(|x| x.is_finite())
}

/// An amount of money as text: a currency sign before it, and either mark for the decimals (`12.50`, `12,50`,
/// `1,234.56`, `1.234,56`). Where both marks are there the last one is the decimal mark; a lone comma is one unless
/// exactly three digits follow it (`1,234`: a thousand), as are several of the same mark.
fn amount(s: &str) -> Option<f64> {
    let s = s.trim().trim_start_matches(['$', '\u{20ac}', '\u{a3}']).trim_start();
    let decimal = match (s.rfind('.'), s.rfind(',')) {
        (Some(d), Some(c)) => Some(if d > c { '.' } else { ',' }),
        (Some(_), None) => (s.matches('.').count() == 1).then_some('.'),
        (None, Some(c)) => (s.matches(',').count() == 1 && s.len() - c - 1 != 3).then_some(','),
        (None, None) => None,
    };
    let plain: String = s
        .chars()
        .filter(|c| Some(*c) == decimal || !matches!(c, '.' | ','))
        .map(|c| if c == ',' { '.' } else { c })
        .collect();
    plain.parse().ok()
}

/// The cost a charge lists: the first of `keys` with an amount over nothing (TeslaFi's 0 is "no cost given", and a
/// cost below nothing is none).
fn money(v: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|k| {
        let x = match v.get(*k)? {
            Value::Number(n) => n.as_f64(),
            Value::String(s) => amount(s),
            _ => None,
        };
        x.filter(|x| x.is_finite() && *x > 0.0)
    })
}

/// One charge of TeslaFi's log as a session, when it lists a cost (local times in the account's zone `tz`).
pub fn session(r: &Value, tz: chrono_tz::Tz) -> Option<tesla::invoices::Session> {
    let id = text(r, &["id", "chargeId", "charge_id", "data_id"])?;
    let cost = money(r, &["cost", "chargeCost", "totalCost", "superchargerCost", "supercharger_cost"])?;
    let start_ms =
        text(r, &["startDate", "start_date", "date", "start"]).and_then(|s| import::teslafi::feed::local_ms(&s, tz))?;
    let end_ms = text(r, &["endDate", "end_date", "end"])
        .and_then(|s| import::teslafi::feed::local_ms(&s, tz))
        .or_else(|| num(r, &["duration", "durationMinutes"]).map(|m| start_ms + (m.max(0.0) * 60_000.0) as u64))
        .unwrap_or(start_ms)
        .max(start_ms);
    let kwh = num(r, &["totalEnergyAdded", "energyAdded", "chargerKWH", "energy_added"]).filter(|k| *k > 0.0);
    let currency = text(r, &["currency", "currencyCode"]).map(|c| c.to_ascii_uppercase()).filter(|c| c.len() == 3);
    let lat = num(r, &["latitude", "lat"]).filter(|l| l.abs() <= 90.0);
    let lon = num(r, &["longitude", "lon", "lng"]).filter(|l| l.abs() <= 180.0);
    let (lat, lon) = match (lat, lon) {
        (Some(a), Some(b)) => (Some(a), Some(b)),
        _ => (None, None),
    };
    let amount = (cost * 100.0).round() / 100.0;
    Some(tesla::invoices::Session {
        id,
        vin: None,
        site: text(r, &["locationName", "location", "address"]),
        lat,
        lon,
        country_code: None,
        start_ms,
        end_ms,
        fees: vec![tesla::invoices::Fee {
            kind: "charging".into(),
            amount,
            rate: None,
            usage: kwh,
            unit: kwh.map(|_| "kwh".into()),
            currency: currency.clone(),
        }],
        currency,
        total: Some(amount),
        kwh_billed: None,
        minutes_billed: None,
        invoice_id: None,
        invoice_name: None,
        local_times: false,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::json;

    #[test]
    fn dates_and_the_path() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(OLDEST_DAY), "2012-01-01");
        assert_eq!(date(20_600), "2026-05-27");
        assert_eq!(path(20_500, 20_590), "/history.php?command=charges&dateFrom=2026-02-16&dateTo=2026-05-17");
    }

    #[test]
    fn another_car_does_not_go_on_with_a_log_read_again_for_the_one_before() {
        let today = 20_801;
        let mut p = Progress {
            backfill_before: Some(20_600),
            backfill_done: true,
            last_check_ms: Some(20_800 * 86_400_000),
            ..Progress::default()
        };
        p.read_for("fv1", 7, false, today);
        assert_eq!(p.backfill_word(), "running");
        let first = p.window(today);
        assert_eq!(first, (OLDEST_DAY, OLDEST_DAY + CHUNK_DAYS - 1));
        p.window_done(first, today, 0, 0);
        // the older days never read, then the checks from the last one on
        p.read_for("fv2", 8, true, today);
        assert_eq!(p.window(today), (20_600 - CHUNK_DAYS, 20_599));
        assert_eq!(p.reader.as_ref().map(|r| r.first_day), Some(today - CHECK_DAYS));
        // matched to another car meanwhile: its own days again once the backfill is done
        p.read_for("fv2", 9, true, today);
        p.window_done((OLDEST_DAY, 20_599), today, 5, 100);
        assert_eq!((p.window(today), p.next_check_ms), ((today - CHECK_DAYS, today), 5));
        p.window_done((today - CHECK_DAYS, today), today, 6, 100);
        assert_eq!((p.backfill_word(), p.next_check_ms), ("done", 106));
    }

    #[test]
    fn made_up_charges() {
        let tz = chrono_tz::Tz::UTC;
        let r = json!({"id": 77, "startDate": "2026-07-04 03:00:00", "endDate": "2026-07-04 03:40:00",
                       "locationName": "Made-up Supercharger", "cost": "12.345", "totalEnergyAdded": 41.2,
                       "latitude": 45.0, "longitude": 7.0});
        let s = session(&r, tz).unwrap();
        assert_eq!(s.total, Some(12.35));
        assert_eq!(s.end_ms - s.start_ms, 40 * 60_000);
        assert_eq!(s.lat, Some(45.0));
        assert!(s.currency.is_none());
        assert!(session(&json!({"id": 1, "startDate": "2026-07-04 03:00:00"}), tz).is_none());
        assert_eq!(records(200, None, br#"{"data": [1, 2]}"#).unwrap().len(), 2);
        assert_eq!(records(200, None, b"[]").unwrap().len(), 0);
        assert_eq!(records(401, None, b""), Err(FeedError::Refused));
        assert_eq!(records(403, None, b""), Err(FeedError::Forbidden));
        assert_eq!(records(200, None, br#"{"response":{"result":"unauthorized"}}"#), Err(FeedError::Refused));
        assert_eq!(records(200, None, b"<html>"), Err(FeedError::NotData));
    }

    #[test]
    fn a_cost_is_read_as_written() {
        let tz = chrono_tz::Tz::UTC;
        let total = |cost: Value| {
            session(&json!({"id": 77, "startDate": "2026-07-04 03:00:00", "cost": cost}), tz).map(|s| s.total.unwrap())
        };
        // a decimal comma is a decimal comma, not a thousands mark
        for (text, want) in [
            ("12,50", 12.5),
            ("\u{20ac}12,50", 12.5),
            ("12,5", 12.5),
            ("0,75", 0.75),
            ("1.234,56", 1234.56),
            ("1,234.56", 1234.56),
            ("$1,234", 1234.0),
            ("1,234,567.5", 1_234_567.5),
            ("12.50", 12.5),
            ("12.345", 12.35),
            ("7", 7.0),
        ] {
            assert_eq!(total(json!(text)), Some(want), "{text}");
        }
        assert_eq!(total(json!(12.5)), Some(12.5));
        // no cost, a cost of nothing and a cost below nothing are no cost: the charge is left out
        for none in
            [json!("0"), json!("0.00"), json!("0,00"), json!(0), json!("-3.20"), json!(-3.2), json!(""), json!("free")]
        {
            assert_eq!(total(none.clone()), None, "{none}");
        }
        // a cost of nothing under one name does not hide a cost under another
        let r = json!({"id": 77, "startDate": "2026-07-04 03:00:00", "cost": "0.00", "superchargerCost": "9,90"});
        assert_eq!(session(&r, tz).unwrap().total, Some(9.9));
    }
}
