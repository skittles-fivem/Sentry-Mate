//! Supercharger invoices: the paid charging sessions an input read from Tesla's charging history (the Tesla API
//! input) or from TeslaFi, kept as raw input, and the PDF of each invoice.
//!
//! - **Kept as raw input**, sealed in the engine's key/value store (the db seals everything with the vault):
//!   `invoices/sessions` holds every session, one per `key` (`tesla-<session id>`), so the same session read again
//!   (a page read twice, the daily check, a restart in the middle of a backfill) is one session; `invoices/pdf/<key>`
//!   holds an invoice's PDF, one per invoice id. A rebuild of a car's history never touches them.
//! - **Matched when read**, never stored with the charge: a session goes, in each source of rows (live, TeslaMate,
//!   TeslaFi), to the car's DC charge that overlaps it in time the most (one that meets it only within
//!   [`TIME_SLACK_MS`] at each end comes after any that truly overlaps it), within [`NEAR_M`] of where the session
//!   was when both positions are known. So whichever row of the visit the lists show
//!   (the live one, or the import's where it is shown instead) has the invoice. A charge split in two rows of one
//!   source (each mostly inside the session) shares the session, its total spread by the energy each part added
//!   ([`Part::share`]), so the parts add up to the invoice. A row no input said the kind of is DC enough when it lies
//!   inside the session (a short stop with too little power to tell). Charges are rebuilt with new ids from their
//!   start, so a match kept with a charge could go stale; worked out from the sessions and the charges as they are, a
//!   full rebuild re-matches by itself. The matches of a car are kept in memory while its data and the sessions stay
//!   the same ([`Engine::memo`]).
//! - **What a charge costs**: a matched session's total (the sum of its sessions, when the car was plugged in twice
//!   in one charge) is the charge's cost, source `tesla_invoice` (or `teslafi`), over a place price or free
//!   Supercharging; a cost an admin typed ([`crate::costs::set_manual`]) wins over it. A session with no charge is
//!   listed ([`Engine::invoices`]), never dropped.
//! - **With its tax**: Tesla's charging history gives the fees before tax; the invoice's PDF is read for its subtotal,
//!   tax and total ([`tesla::invoice_pdf`]) when it is kept, and the kept ones a server had not read yet once after
//!   it starts ([`Engine::invoice_read_pdfs`]). A session's total is then the billed one ([`Session::billed_total`]);
//!   one whose PDF is missing or unreadable keeps the history's, before tax, and says why ([`tax_unread`]).
//! - **One visit read by two inputs** (a car with both the Tesla API and TeslaFi) is two sessions of one charge at
//!   the same time: only one counts ([`counted`]), Tesla's own (it has the invoice) before TeslaFi's. The other
//!   stays listed with the charge, its cost not used.

use crate::records::{self, CostEntry, CostPart};
use crate::{Engine, Result, lock, now_ms};
use model::{CarId, Charge, ChargeKind, Source};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// The key/value namespace.
pub const NS: &str = "invoices";
const SESSIONS: &str = "sessions";

/// A session and a charge overlap if they come this close at either end (ms): the car's data and Tesla's clock
/// differ, and Tesla's session ends when the cable is unlatched.
pub const TIME_SLACK_MS: u64 = 10 * 60_000;
/// A session and a charge are at the same site when this close (m), where both positions are known.
pub const NEAR_M: f64 = 400.0;
/// The largest PDF kept (bytes).
pub const MAX_PDF: usize = 4 << 20;
/// The most sessions kept (a long life of Supercharging is a few thousand); a new one past them is an error.
pub const MAX_SESSIONS: usize = 50_000;

/// One fee of a session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fee {
    /// `charging`, `idle` (parking after the charge) or `other`.
    pub kind: String,
    /// What is owed for it, in the session's currency.
    pub amount: f64,
    /// The price per unit, where given.
    #[serde(default)]
    pub rate: Option<f64>,
    /// How much was billed (`unit`), where given.
    #[serde(default)]
    pub usage: Option<f64>,
    /// `kwh` or `min`, where given.
    #[serde(default)]
    pub unit: Option<String>,
}

/// One paid charging session, as an input read it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    /// `<source>-<the source's id for it>` ([`key_for`]): one session, however often it is read.
    pub key: String,
    /// `tesla` or `teslafi`.
    pub source: String,
    /// The input's account it was read with (`ta1`, `fa1`).
    pub account: String,
    /// The account's vehicle (`tv1`), where the session named one this server knows.
    #[serde(default)]
    pub vehicle: Option<String>,
    /// The car that vehicle is matched to when the session was read (none: not matched, listed as unmatched).
    #[serde(default)]
    pub car: Option<CarId>,
    /// Tesla's id of the invoice PDF (none: no invoice, or the source gives no PDFs).
    #[serde(default)]
    pub invoice_id: Option<String>,
    /// The invoice's own file name, where given (shown, and used in the zip when it is a plain name).
    #[serde(default)]
    pub invoice_name: Option<String>,
    /// The Supercharger's name.
    #[serde(default)]
    pub site: Option<String>,
    #[serde(default)]
    pub lat: Option<f64>,
    #[serde(default)]
    pub lon: Option<f64>,
    #[serde(default)]
    pub country_code: Option<String>,
    pub start_ms: u64,
    pub end_ms: u64,
    /// The total owed, in `currency`.
    #[serde(default)]
    pub total: Option<f64>,
    #[serde(default)]
    pub currency: Option<String>,
    /// The energy billed (kWh), where billed by energy.
    #[serde(default)]
    pub kwh_billed: Option<f64>,
    /// The minutes billed, where billed by time.
    #[serde(default)]
    pub minutes_billed: Option<f64>,
    #[serde(default)]
    pub fees: Vec<Fee>,
    /// When this server first read it, and last read a change to it.
    pub first_seen_ms: u64,
    pub updated_ms: u64,
    /// The PDF is kept (`invoices/pdf/<key>`).
    #[serde(default)]
    pub pdf: bool,
    /// Its size, bytes.
    #[serde(default)]
    pub pdf_bytes: u64,
    /// The version of the PDF reader ([`PDF_READ`]) the kept PDF was last read with (0: not read yet). A server that
    /// reads PDFs better reads every kept one again ([`Engine::invoice_read_pdfs`]).
    #[serde(default)]
    pub pdf_read: u32,
    /// What the invoice billed, tax included, as its PDF prints it (none: no PDF yet, not read yet, or not readable).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taxed: Option<Taxed>,
}

/// The amounts an invoice's PDF prints: `subtotal + tax = total` (the history's `total` is the subtotal).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Taxed {
    pub subtotal: f64,
    pub tax: f64,
    pub total: f64,
}

/// The version of the PDF reader ([`tesla::invoice_pdf`]): raised when it reads more, so every server reads its kept
/// PDFs again once ([`Engine::invoice_read_pdfs`]).
pub const PDF_READ: u32 = 1;

/// What a PDF's amounts are for a session: taken when they are its subtotal (to the cent of each fee) in its currency.
pub fn taxed_from(s: &Session, a: &tesla::invoice_pdf::Amounts) -> Option<Taxed> {
    let cur_ok = match (&a.currency, &s.currency) {
        (Some(p), Some(h)) => p.eq_ignore_ascii_case(h),
        _ => true,
    };
    let t = Taxed { subtotal: a.subtotal, tax: a.tax, total: a.total };
    (cur_ok && subtotal_fits(s, &t)).then_some(t)
}

fn subtotal_fits(s: &Session, t: &Taxed) -> bool {
    let Some(total) = s.total else { return false };
    let slack = 0.01 * s.fees.len().max(1) as f64 + 1e-9;
    [t.subtotal, t.tax, t.total].iter().all(|v| v.is_finite()) && t.tax >= 0.0 && (t.subtotal - total).abs() <= slack
}

impl Session {
    /// The idle fees (parking after the charge), summed.
    pub fn idle_fee(&self) -> Option<f64> {
        let v: Vec<f64> = self.fees.iter().filter(|f| f.kind == "idle").map(|f| f.amount).collect();
        (!v.is_empty()).then(|| crate::costs::round2(v.iter().sum()))
    }

    /// The invoice's amounts, when read and still the history's subtotal (a history read again that changed the
    /// fees leaves them out until the PDF is read again).
    pub fn taxed_ok(&self) -> Option<Taxed> {
        self.taxed.filter(|t| subtotal_fits(self, t))
    }

    /// What was billed: the invoice's total with tax where its PDF gave it, else the history's total (before tax).
    pub fn billed_total(&self) -> Option<f64> {
        match self.taxed_ok() {
            Some(t) => Some(t.total),
            None => self.total,
        }
    }

    /// The cost source a matched charge shows.
    pub fn cost_source(&self) -> &'static str {
        if self.source == "teslafi" { "teslafi" } else { "tesla_invoice" }
    }
}

/// What an upsert did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Upserted {
    pub new: u64,
    pub changed: u64,
    pub same: u64,
    /// New ones there was no room for ([`MAX_SESSIONS`]).
    pub left_out: u64,
}

/// A session and the charge it went to (none: not matched).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Listed {
    pub session: Session,
    /// The charge the lists show it with: of the rows it went to, one the lists show (`source=all`), else the
    /// best one.
    pub charge: Option<u64>,
    /// It went only to rows the lists hide (an import's row where live data covers the time, or the other way round
    /// where that overlap was flipped): the charge shown for the visit has no row of it.
    pub hidden: bool,
}

/// A session's part of a charge.
#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    pub key: String,
    /// The share of the session's total that is the charge's: 1 but for a charge split in two rows of one source.
    pub share: f64,
}

/// A row a session went to.
#[derive(Debug, Clone, PartialEq)]
pub struct Matched {
    pub charge: u64,
    pub source: Source,
    pub inputs: model::Inputs,
    pub start_ms: u64,
    pub share: f64,
}

/// A car's matches: each charge's sessions, and each session's rows (live first, then by the share, largest first).
#[derive(Debug, Clone, Default)]
pub struct Matches {
    pub by_charge: HashMap<u64, Vec<Part>>,
    pub by_session: HashMap<String, Vec<Matched>>,
}

fn pdf_key(key: &str) -> String {
    format!("pdf/{key}")
}

/// A key as an input may give it: the source, `-`, and the source's id (letters, digits, `_`, `.`, `-`; at most 120),
/// so it goes in a path as it is.
pub fn key_ok(key: &str) -> bool {
    let id = key.strip_prefix("teslafi-").or_else(|| key.strip_prefix("tesla-"));
    id.is_some_and(|id| {
        !id.is_empty() && id.len() <= 120 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    })
}

/// The key of a session: `tesla-<id>` / `teslafi-<id>`, the id's other characters dropped (none when nothing is
/// left).
pub fn key_for(source: &str, id: &str) -> Option<String> {
    let id: String = id.chars().filter(|c| c.is_ascii_alphanumeric() || "_.-".contains(*c)).take(120).collect();
    let k = format!("{source}-{id}");
    key_ok(&k).then_some(k)
}

/// Whether bytes are a PDF.
pub fn is_pdf(bytes: &[u8]) -> bool {
    bytes.len() > 8 && bytes.starts_with(b"%PDF-")
}

fn read_all(e: &Engine) -> Result<BTreeMap<String, Session>> {
    Ok(records::get(&e.inner.db, NS, SESSIONS)?.unwrap_or_default())
}

/// Deletes the removed `car`'s sessions and their PDFs (one no car was found for stays: it may be another's). No
/// engine runs. Safe to do again.
pub(crate) fn forget_car(db: &db::Db, car: CarId) -> Result<()> {
    let Some(mut all) = records::get::<BTreeMap<String, Session>>(db, NS, SESSIONS)? else { return Ok(()) };
    let its: Vec<String> = all.iter().filter(|(_, s)| s.car == Some(car)).map(|(k, _)| k.clone()).collect();
    if its.is_empty() {
        return Ok(());
    }
    // (the PDFs first: the sessions say which are its)
    for k in &its {
        db.kv().delete(NS, &pdf_key(k))?;
        all.remove(k);
    }
    records::put(db, NS, SESSIONS, &all)
}

/// The same session with nothing new: the times this server read it set aside.
fn same(a: &Session, b: &Session) -> bool {
    let strip = |s: &Session| Session {
        first_seen_ms: 0,
        updated_ms: 0,
        pdf: false,
        pdf_bytes: 0,
        pdf_read: 0,
        taxed: None,
        ..s.clone()
    };
    strip(a) == strip(b)
}

/// Puts `sessions` into `all` ([`Engine::invoice_upsert`]), which holds `most` at most: what it did, and the cars'
/// times whose costs may have changed.
fn merge(
    all: &mut BTreeMap<String, Session>,
    sessions: &[Session],
    now: u64,
    most: usize,
) -> (Upserted, Vec<(CarId, u64, u64)>) {
    let mut out = Upserted::default();
    let mut touched = Vec::new();
    for s in sessions {
        if !key_ok(&s.key) || s.start_ms == 0 || s.end_ms < s.start_ms {
            continue;
        }
        let mut s = s.clone();
        match all.get_mut(&s.key) {
            Some(old) => {
                // (another account that does not know whose it is: the car known stays)
                if s.vehicle.is_none() && s.car.is_none() && old.car.is_some() && s.account != old.account {
                    out.same += 1;
                    continue;
                }
                // (read again with no invoice named: the one known stays)
                if s.invoice_id.is_none() {
                    s.invoice_id.clone_from(&old.invoice_id);
                    s.invoice_name = s.invoice_name.or_else(|| old.invoice_name.clone());
                }
                // (nor is what it cost forgotten when Tesla lists it again without its fees)
                if s.source == "tesla" && s.fees.is_empty() && s.total.is_none() && old.total.is_some() {
                    s.fees.clone_from(&old.fees);
                    s.currency.clone_from(&old.currency);
                    (s.total, s.kwh_billed, s.minutes_billed) = (old.total, old.kwh_billed, old.minutes_billed);
                }
                if same(old, &s) {
                    out.same += 1;
                    continue;
                }
                // another invoice than the one kept: its PDF is still to come. What the kept PDF says stays with the
                // session until then (the daily read of the history gives no tax), as long as it fits the fees
                // ([`Session::taxed_ok`])
                let other = old.invoice_id.is_some() && old.invoice_id != s.invoice_id;
                let kept_pdf = old.pdf && !other;
                touched.extend(old.car.map(|c| (c, old.start_ms, old.end_ms)));
                touched.extend(s.car.map(|c| (c, s.start_ms, s.end_ms)));
                *old = Session {
                    first_seen_ms: old.first_seen_ms,
                    updated_ms: now,
                    pdf: kept_pdf,
                    pdf_bytes: if kept_pdf { old.pdf_bytes } else { 0 },
                    pdf_read: if kept_pdf { old.pdf_read } else { 0 },
                    taxed: old.taxed,
                    ..s
                };
                out.changed += 1;
            }
            None => {
                if all.len() >= most {
                    out.left_out += 1;
                    continue;
                }
                touched.extend(s.car.map(|c| (c, s.start_ms, s.end_ms)));
                let new = Session {
                    first_seen_ms: now,
                    updated_ms: now,
                    pdf: false,
                    pdf_bytes: 0,
                    pdf_read: 0,
                    taxed: None,
                    ..s
                };
                all.insert(new.key.clone(), new);
                out.new += 1;
            }
        }
    }
    (out, touched)
}

impl Engine {
    pub(crate) fn invoice_stamp(&self) -> u64 {
        self.inner.invoice_gen.load(std::sync::atomic::Ordering::Acquire)
    }

    fn invoice_bump(&self) {
        // (one step under the lock: whoever sees the new stamp finds nothing kept from before it)
        let mut kept = lock(&self.inner.invoice_all);
        self.inner.invoice_gen.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        *kept = None;
    }

    /// Every session kept (in memory while none changes).
    pub fn invoice_sessions(&self) -> Result<Arc<BTreeMap<String, Session>>> {
        if let Some(s) = lock(&self.inner.invoice_all).clone() {
            return Ok(s);
        }
        // a read that a write overtook is not kept: kept, it would hide the write's sessions until the next one
        // (a charge's invoices gone from its page while its matches are worked out again)
        let stamp = self.invoice_stamp();
        let all = Arc::new(read_all(self)?);
        let mut kept = lock(&self.inner.invoice_all);
        if self.invoice_stamp() == stamp {
            *kept = Some(all.clone());
        }
        Ok(all)
    }

    /// Keeps sessions an input read: new ones added, changed ones replaced (what this server knows of the PDF kept,
    /// and of the invoice when the session names none any more), the same ones left. Sessions with a bad key or no
    /// time are left out. An error when [`MAX_SESSIONS`] are kept and a new one found no room: the others are kept.
    pub fn invoice_upsert(&self, sessions: &[Session]) -> Result<Upserted> {
        // (it writes the db, from an input's poller or a page: none once the engine is stopping, and a stop waits for
        // one under way, [`Engine::hold_writer`])
        let Some(_writer) = self.writer() else { return Err(crate::Error::Other(crate::STOPPED_HERE.into())) };
        let _one = lock(&self.inner.invoice_write);
        let mut all = read_all(self)?;
        let mut touched: Vec<(CarId, u64, u64)> = Vec::new();
        let mut back = false;
        // a PDF an older server let go when its session was read again with no invoice named: still in the store
        for s in sessions {
            let lost = |o: &&mut Session| o.source == "tesla" && !o.pdf && o.invoice_id.is_none();
            let Some(old) = all.get_mut(&s.key).filter(lost) else { continue };
            let Some(bytes) = self.inner.db.kv().get(NS, &pdf_key(&s.key))?.filter(|b| is_pdf(b)) else { continue };
            old.pdf = true;
            old.pdf_bytes = bytes.len() as u64;
            old.pdf_read = PDF_READ;
            old.taxed = tesla::invoice_pdf::read(&bytes).and_then(|a| taxed_from(old, &a));
            touched.extend(old.car.map(|c| (c, old.start_ms, old.end_ms)));
            back = true;
        }
        let (out, changed) = merge(&mut all, sessions, now_ms(), MAX_SESSIONS);
        touched.extend(changed);
        if out.new + out.changed > 0 || back {
            records::put(&self.inner.db, NS, SESSIONS, &all)?;
            self.invoice_bump();
            for (car, from, to) in touched {
                self.emit_invoice_rows(car, from, to);
            }
            // the places' prices from invoices, with these sessions
            self.invoice_prices_soon();
        }
        if out.left_out > 0 {
            tracing::warn!(left_out = out.left_out, most = MAX_SESSIONS, "no room for new charging sessions");
            let n = out.left_out;
            return Err(crate::Error::Other(format!("no room for {n} new sessions: {MAX_SESSIONS} are kept already")));
        }
        Ok(out)
    }

    /// The charges of a car around a session changed their cost.
    fn emit_invoice_rows(&self, car: CarId, from: u64, to: u64) {
        // (a charge no session is matched to any more takes its place's price)
        self.place_costs_in(car, from.saturating_sub(TIME_SLACK_MS), to + TIME_SLACK_MS);
        self.emit(crate::Event::Rows {
            car,
            kinds: vec!["charges"],
            from_ms: from.saturating_sub(TIME_SLACK_MS),
            to_ms: to + TIME_SLACK_MS,
        });
    }

    /// Keeps a session's invoice PDF, and reads what it billed with tax ([`Taxed`]). `false`: no such session, or not
    /// a PDF (nothing kept).
    pub fn invoice_put_pdf(&self, key: &str, bytes: &[u8]) -> Result<bool> {
        if !is_pdf(bytes) || bytes.len() > MAX_PDF {
            return Ok(false);
        }
        // (read before the lock: a PDF is read in well under a millisecond, but nothing waits on it)
        let amounts = tesla::invoice_pdf::read(bytes);
        // (it writes the db, from an input's poller or a page: none once the engine is stopping, and a stop waits for
        // one under way, [`Engine::hold_writer`])
        let Some(_writer) = self.writer() else { return Err(crate::Error::Other(crate::STOPPED_HERE.into())) };
        let _one = lock(&self.inner.invoice_write);
        let mut all = read_all(self)?;
        let Some(s) = all.get_mut(key) else { return Ok(false) };
        self.inner.db.kv().put(NS, &pdf_key(key), bytes)?;
        s.pdf = true;
        s.pdf_bytes = bytes.len() as u64;
        s.pdf_read = PDF_READ;
        s.taxed = amounts.as_ref().and_then(|a| taxed_from(s, a));
        let at = s.car.map(|c| (c, s.start_ms, s.end_ms));
        records::put(&self.inner.db, NS, SESSIONS, &all)?;
        self.invoice_bump();
        if let Some((car, from, to)) = at {
            self.emit_invoice_rows(car, from, to);
        }
        self.invoice_prices_soon();
        Ok(true)
    }

    /// Reads, once, the kept PDFs not read with this version of the reader ([`PDF_READ`]): what each billed with tax
    /// ([`Taxed`]), so the costs already shown get it after an update, with nothing for anyone to do. A PDF that
    /// cannot be read is marked read all the same (its cost stays the history's, before tax) until a newer reader.
    /// Done in batches, each kept at once: a restart in the middle carries on where it stopped; a second run finds
    /// nothing to do. Returns how many sessions got their tax.
    pub fn invoice_read_pdfs(&self) -> Result<u64> {
        const BATCH: usize = 50;
        let mut got = 0;
        loop {
            let Some(_writer) = self.writer() else { return Ok(got) };
            let _one = lock(&self.inner.invoice_write);
            let mut all = read_all(self)?;
            let todo: Vec<String> =
                all.values().filter(|s| s.pdf && s.pdf_read < PDF_READ).map(|s| s.key.clone()).take(BATCH).collect();
            if todo.is_empty() {
                return Ok(got);
            }
            let mut touched: Vec<(CarId, u64, u64)> = Vec::new();
            for key in &todo {
                let bytes = self.inner.db.kv().get(NS, &pdf_key(key))?.filter(|b| is_pdf(b));
                let Some(s) = all.get_mut(key) else { continue };
                let before = s.taxed_ok();
                s.pdf_read = PDF_READ;
                match bytes {
                    Some(b) => s.taxed = tesla::invoice_pdf::read(&b).and_then(|a| taxed_from(s, &a)),
                    // (marked kept, but not there: downloaded again)
                    None => {
                        s.pdf = false;
                        s.pdf_bytes = 0;
                        s.taxed = None;
                    }
                }
                if s.taxed.is_some() {
                    got += 1;
                }
                if s.taxed_ok() != before {
                    touched.extend(s.car.map(|c| (c, s.start_ms, s.end_ms)));
                }
            }
            records::put(&self.inner.db, NS, SESSIONS, &all)?;
            self.invoice_bump();
            for (car, from, to) in touched {
                self.emit_invoice_rows(car, from, to);
            }
        }
    }

    /// A session's PDF, when kept.
    pub fn invoice_pdf(&self, key: &str) -> Result<Option<Vec<u8>>> {
        if !key_ok(key) {
            return Ok(None);
        }
        Ok(self.inner.db.kv().get(NS, &pdf_key(key))?.filter(|b| is_pdf(b)))
    }

    /// The sessions of an input's account whose invoice is not kept yet: `(key, invoice id, vehicle)`, oldest first.
    pub fn invoice_pdfs_wanted(&self, source: &str, account: &str) -> Result<Vec<(String, String, Option<String>)>> {
        let all = self.invoice_sessions()?;
        let mut v: Vec<&Session> = all
            .values()
            .filter(|s| s.source == source && s.account == account && !s.pdf && s.invoice_id.is_some())
            .collect();
        v.sort_by_key(|s| s.start_ms);
        Ok(v.into_iter().filter_map(|s| Some((s.key.clone(), s.invoice_id.clone()?, s.vehicle.clone()))).collect())
    }

    /// Whether a session is kept already (an input reading new sessions stops at the first page it knows whole).
    pub fn invoice_known(&self, key: &str) -> Result<bool> {
        Ok(self.invoice_sessions()?.contains_key(key))
    }

    /// The sessions of a car matched to its charges ([`Matches`]).
    pub(crate) fn invoice_matches(&self, car: CarId) -> Result<Arc<Matches>> {
        let stamp = self.invoice_stamp();
        self.memo(car, "invoice-matches", crate::memo::On::All, stamp, || match_car(self, car))
    }

    /// The sessions matched to a charge with the share of each that is the charge's (none when it has none).
    pub fn invoice_parts_of(&self, car: CarId, charge: u64) -> Result<Vec<(Session, f64)>> {
        let m = self.invoice_matches(car)?;
        let Some(parts) = m.by_charge.get(&charge) else { return Ok(Vec::new()) };
        let all = self.invoice_sessions()?;
        Ok(parts.iter().filter_map(|p| all.get(&p.key).map(|s| (s.clone(), p.share))).collect())
    }

    /// What a charge matched to Supercharger sessions is called ("Tesla Supercharger, <site>", as TeslaMate's names
    /// read): the site of the session with the largest share of it that names one; `None` when it has none. Worked
    /// out when read (never stored), so it follows the matches as they change.
    pub fn invoice_site_of(&self, car: CarId, charge: u64) -> Result<Option<String>> {
        Ok(site_of(&self.invoice_parts_of(car, charge)?))
    }

    /// The sessions matched to a charge (none when it has none).
    pub fn invoice_sessions_of(&self, car: CarId, charge: u64) -> Result<Vec<Session>> {
        Ok(self.invoice_parts_of(car, charge)?.into_iter().map(|(s, _)| s).collect())
    }

    /// The cost a charge has from its invoices: the sum of its sessions (each its share, [`Part::share`]) in their
    /// currency (sessions in another currency than the first, or without a total, are left out of it).
    pub fn invoice_cost(&self, car: CarId, ch: &Charge) -> Result<Option<CostEntry>> {
        let mut sessions: Vec<Session> =
            self.invoice_parts_of(car, ch.id)?.into_iter().map(|(s, share)| scaled(&s, share)).collect();
        if sessions.iter().any(|s| s.currency.is_none() && s.total.is_some()) {
            // TeslaFi's log names no currency: the place's price's, else the first priced place's
            let places = self.places();
            let here = ch.position.as_ref().and_then(|p| places.place_at(p.lat, p.lon)).and_then(|p| p.price.as_ref());
            let cur = here.or_else(|| places.all().iter().find_map(|p| p.price.as_ref())).map(|p| p.currency.clone());
            for s in sessions.iter_mut().filter(|s| s.currency.is_none()) {
                s.currency.clone_from(&cur);
            }
        }
        Ok(cost_of(&sessions))
    }

    /// The grid energy a charge has from its invoices ([`billed_grid_kwh`] of its sessions, each its share): for a
    /// charge whose grid side was not measured. Worked out when read (never stored).
    pub fn invoice_grid_kwh(&self, car: CarId, ch: &Charge) -> Result<Option<f64>> {
        let sessions: Vec<Session> =
            self.invoice_parts_of(car, ch.id)?.into_iter().map(|(s, share)| scaled(&s, share)).collect();
        Ok(billed_grid_kwh(&sessions))
    }

    /// Every session kept with the charge it went to, newest first, of the cars given (`None`: all, unmatched ones
    /// included), starting in `[from_ms, to_ms)`.
    pub fn invoices(&self, cars: Option<&[CarId]>, from_ms: u64, to_ms: u64) -> Result<Vec<Listed>> {
        let all = self.invoice_sessions()?;
        let mut by_car: HashMap<CarId, (Arc<Matches>, Option<crate::query::system::Shown>)> = HashMap::new();
        let mut out = Vec::new();
        for s in all.values() {
            if s.start_ms < from_ms || s.start_ms >= to_ms {
                continue;
            }
            if let Some(cs) = cars
                && !s.car.is_some_and(|c| cs.contains(&c))
            {
                continue;
            }
            let (charge, hidden) = match s.car {
                Some(car) => {
                    if let std::collections::hash_map::Entry::Vacant(v) = by_car.entry(car) {
                        let m = self.invoice_matches(car)?;
                        // (a car the lists cannot say for: every row counts as shown)
                        let shown = crate::query::system::Shown::new(self, car, None).ok();
                        v.insert((m, shown));
                    }
                    match by_car.get(&car) {
                        Some((m, shown)) => {
                            let rows = m.by_session.get(&s.key).map(Vec::as_slice).unwrap_or_default();
                            let seen =
                                |r: &&Matched| shown.as_ref().is_none_or(|sh| sh.keep(r.source, r.inputs, r.start_ms));
                            match (rows.iter().find(seen), rows.first()) {
                                (Some(r), _) => (Some(r.charge), false),
                                (None, Some(r)) => (Some(r.charge), true),
                                (None, None) => (None, false),
                            }
                        }
                        None => (None, false),
                    }
                }
                None => (None, false),
            };
            out.push(Listed { session: s.clone(), charge, hidden });
        }
        out.sort_by(|a, b| b.session.start_ms.cmp(&a.session.start_ms).then_with(|| a.session.key.cmp(&b.session.key)));
        Ok(out)
    }
}

/// Whose word on a visit counts first: Tesla's own charging history (the invoice), then any other input's.
fn rank(s: &Session) -> u8 {
    u8::from(s.source != "tesla")
}

/// The sessions of one charge that count toward its cost: a session at the same time as one of an input that ranks
/// before it (Tesla's own before TeslaFi's) is the same visit read twice, and is left out. Sessions of one input
/// all count (the car plugged in twice in one charge), as do sessions of two inputs at different times.
pub fn counted(sessions: &[Session]) -> Vec<&Session> {
    let meet = |a: &Session, b: &Session| {
        a.start_ms <= b.end_ms.max(b.start_ms + 1) && b.start_ms <= a.end_ms.max(a.start_ms + 1)
    };
    sessions.iter().filter(|s| !sessions.iter().any(|o| rank(o) < rank(s) && meet(o, s))).collect()
}

/// The grid energy a charge's sessions billed by the kWh (kWh, to 3 decimals): the sum of the kWh of the sessions that
/// count ([`counted`]) when every one of them billed its charging by the kWh only (a kWh figure above 0, no minutes, and
/// its charging fees all by the kWh). `None` when any is billed by the minute (or both), names no unit or kWh (a
/// TeslaFi log), or there is none: the energy stays unknown rather than half known.
pub fn billed_grid_kwh(sessions: &[Session]) -> Option<f64> {
    let counted = counted(sessions);
    if counted.is_empty() {
        return None;
    }
    let mut sum = 0.0;
    for s in counted {
        let kwh = s.kwh_billed.filter(|k| k.is_finite() && *k > 0.0)?;
        if s.minutes_billed.is_some_and(|m| m != 0.0) {
            return None;
        }
        let mut charging = s.fees.iter().filter(|f| f.kind == "charging").peekable();
        charging.peek()?;
        if !charging.all(|f| f.unit.as_deref() == Some("kwh")) {
            return None;
        }
        sum += kwh;
    }
    Some((sum * 1000.0).round() / 1000.0)
}

/// A session's part of a charge: its total, fees and what was billed times `share` (the session itself at 1).
pub fn scaled(s: &Session, share: f64) -> Session {
    if share == 1.0 {
        return s.clone();
    }
    Session {
        total: s.total.map(|t| t * share),
        taxed: s.taxed.map(|t| Taxed { subtotal: t.subtotal * share, tax: t.tax * share, total: t.total * share }),
        kwh_billed: s.kwh_billed.map(|k| k * share),
        minutes_billed: s.minutes_billed.map(|m| m * share),
        fees: s
            .fees
            .iter()
            .map(|f| Fee { amount: f.amount * share, usage: f.usage.map(|u| u * share), ..f.clone() })
            .collect(),
        ..s.clone()
    }
}

/// What sessions billed by the kWh ([`crate::records::Billed`]): the kWh billed (none when none gives any), and the
/// price of their charging billed by the kWh at a rate the invoice gives: that rate where they share one and their
/// fees are it times their kWh (to the cent of each fee: the unit price the invoice prints), else the fees over their
/// kWh (credits, tiers or rates that differ; 0 for a free session). Where an invoice's PDF gave its tax, the price is
/// with it: each session's charging fees times its total over its subtotal, over their kWh (`with_tax`, the price
/// before tax kept as `rate_before_tax`).
pub fn billed_of(sessions: &[&Session]) -> Option<crate::records::Billed> {
    let kwh: f64 = sessions.iter().filter_map(|s| s.kwh_billed).filter(|k| k.is_finite() && *k > 0.0).sum();
    let (mut paid, mut paid_taxed, mut fee_kwh, mut n) = (0.0, 0.0, 0.0, 0usize);
    let mut rates: Vec<f64> = Vec::new();
    let mut with_tax = false;
    for s in sessions {
        // (the share of the session's fees its tax adds: its total over its subtotal)
        let factor = match (s.taxed_ok(), s.total) {
            (Some(t), Some(sub)) if sub > 0.0 => {
                with_tax = true;
                t.total / sub
            }
            _ => 1.0,
        };
        for f in &s.fees {
            if f.kind == "charging" && f.unit.as_deref() == Some("kwh") && f.rate.is_some() {
                let Some(u) = f.usage.filter(|u| u.is_finite() && *u > 0.0) else { continue };
                paid += f.amount;
                paid_taxed += f.amount * factor;
                fee_kwh += u;
                n += 1;
                rates.extend(f.rate);
            }
        }
    }
    let one_rate = rates
        .first()
        .copied()
        .filter(|r| r.is_finite() && *r > 0.0 && rates.iter().all(|x| (x - r).abs() < 1e-9))
        .filter(|r| (r * fee_kwh - paid).abs() <= 0.005 * n as f64 + 1e-9);
    let round5 = |v: f64| (v * 100_000.0).round() / 100_000.0;
    let before = (fee_kwh > 0.0 && paid.is_finite()).then(|| one_rate.unwrap_or_else(|| round5(paid / fee_kwh)));
    let taxed = (with_tax && fee_kwh > 0.0 && paid_taxed.is_finite()).then(|| round5(paid_taxed / fee_kwh));
    let kwh = (kwh * 1000.0).round() / 1000.0;
    (kwh > 0.0).then_some(match taxed {
        Some(rate) => {
            crate::records::Billed { kwh, rate: Some(rate), rate_before_tax: before, with_tax: true, ..NO_TAX }
        }
        None => crate::records::Billed { kwh, rate: before, ..NO_TAX },
    })
}

/// A [`crate::records::Billed`] of nothing, with no tax.
const NO_TAX: crate::records::Billed = crate::records::Billed {
    kwh: 0.0,
    rate: None,
    with_tax: false,
    rate_before_tax: None,
    tax: None,
    tax_unread: None,
};

/// Why a session's tax is not in its cost (none: it is, or it is not an invoice of Tesla's).
pub fn tax_unread(s: &Session) -> Option<crate::records::TaxUnread> {
    use crate::records::TaxUnread;
    if s.source != "tesla" || s.taxed_ok().is_some() || s.total.is_none() {
        return None;
    }
    Some(if !s.pdf {
        TaxUnread::NoPdf
    } else if s.pdf_read < PDF_READ {
        TaxUnread::NotRead
    } else {
        TaxUnread::Unreadable
    })
}

/// The cost of a charge's sessions: those that count ([`counted`]), added up, each as billed: with its tax where its
/// invoice's PDF gave it ([`Session::billed_total`]), else the history's total before tax (`billed.tax_unread` says
/// why).
pub fn cost_of(sessions: &[Session]) -> Option<CostEntry> {
    let sessions = counted(sessions);
    let first = sessions.iter().find(|s| s.total.is_some() && s.currency.is_some())?;
    let currency = first.currency.clone()?;
    let mine: Vec<&Session> =
        sessions.iter().copied().filter(|s| s.total.is_some() && s.currency.as_deref() == Some(&currency)).collect();
    let amount: f64 = mine.iter().filter_map(|s| s.billed_total()).sum();
    if !amount.is_finite() {
        return None;
    }
    let amount = crate::costs::round2(amount);
    let mut parts: Vec<CostPart> = mine
        .iter()
        .flat_map(|s| s.fees.iter())
        .map(|f| CostPart {
            rate: Some(match f.kind.as_str() {
                "charging" => "Charging".to_string(),
                "idle" => "Idle fee".to_string(),
                _ => "Other fee".to_string(),
            }),
            per_kwh: if f.unit.as_deref() == Some("kwh") { f.rate.unwrap_or(0.0) } else { 0.0 },
            kwh: if f.unit.as_deref() == Some("kwh") { f.usage.unwrap_or(0.0) } else { 0.0 },
            cost: f.amount,
            from_kwh: None,
            to_kwh: None,
        })
        .collect();
    let taxes: Vec<f64> = mine.iter().filter_map(|s| s.taxed_ok().map(|t| t.tax)).collect();
    let tax = (!taxes.is_empty()).then(|| {
        let tax = crate::costs::round2(taxes.iter().sum());
        crate::records::TaxSplit { before_tax: crate::costs::round2(amount - tax), tax }
    });
    if let Some(t) = &tax {
        parts.push(CostPart {
            rate: Some("Tax".into()),
            per_kwh: 0.0,
            kwh: 0.0,
            cost: t.tax,
            from_kwh: None,
            to_kwh: None,
        });
    }
    // (of sessions whose tax is not known, the first reason: no PDF, then one not read yet, then one unreadable)
    let tax_unread = mine.iter().filter_map(|s| tax_unread(s)).min();
    let billed = match billed_of(&mine) {
        Some(b) => Some(crate::records::Billed { tax, tax_unread, ..b }),
        None if tax.is_some() || tax_unread.is_some() => Some(crate::records::Billed { tax, tax_unread, ..NO_TAX }),
        None => None,
    };
    Some(CostEntry {
        amount,
        currency,
        source: first.cost_source().to_string(),
        mode: None,
        entered: None,
        energy_basis: None,
        place: None,
        parts,
        session_fee: None,
        gap_ms: 0,
        cycle: None,
        of: None,
        billed,
        stood: None,
        at_ms: mine.iter().map(|s| s.updated_ms).max().unwrap_or(0),
    })
}

/// How much `[a0, a1]` and `[b0, b1]` overlap, each widened by the slack (ms; 0 when they do not meet).
fn overlap(a0: u64, a1: u64, b0: u64, b1: u64) -> u64 {
    let lo = a0.max(b0.saturating_sub(TIME_SLACK_MS));
    let hi = a1.max(a0 + 1).min(b1.max(b0 + 1) + TIME_SLACK_MS);
    hi.saturating_sub(lo)
}

/// How much `[a0, a1]` and `[b0, b1]` overlap as they are (ms; 0 when they do not meet).
fn inside(a0: u64, a1: u64, b0: u64, b1: u64) -> u64 {
    a1.min(b1).saturating_sub(a0.max(b0))
}

/// A charge a session can be: DC as listed (the stored kind, else the one its power or place tells,
/// [`crate::query::charges::kind_of`]), or a row no input said the kind of that lies inside the session (a short stop
/// with too little power to tell it is DC: the car charged then, and it was at the Supercharger); near enough where
/// both positions are known.
fn could_be(s: &Session, ch: &Charge, places: &crate::placing::Places) -> bool {
    let dc = crate::query::charges::kind_of(ch, places).kind == Some(ChargeKind::Dc)
        || ch.kind.is_none()
            && ch.start_ms + TIME_SLACK_MS >= s.start_ms
            && ch.end_ms <= s.end_ms.max(s.start_ms) + TIME_SLACK_MS;
    if !dc {
        return false;
    }
    match (s.lat.zip(s.lon), ch.position.as_ref()) {
        (Some((lat, lon)), Some(p)) => places::geo::distance_m(lat, lon, p.lat, p.lon) <= NEAR_M,
        _ => true,
    }
}

/// Energy added below this (kWh) is none: a part of a split charge that added no more drew none of the session.
const NO_ENERGY_KWH: f64 = 0.01;

/// The rows of one source a session goes to, with the share of it each has: the one it overlaps most (by the time
/// they truly share, then within the slack; else the earlier); a charge split in two rows that each lie mostly
/// inside the session has it spread over them by the energy each added (else by their time inside it), leaving out a
/// row known to have added none.
fn rows_of<'a>(s: &Session, rows: &[&'a Charge]) -> Vec<(&'a Charge, f64)> {
    let (s0, s1) = (s.start_ms, s.end_ms.max(s.start_ms + 1));
    let parts: Vec<(&Charge, u64)> = rows
        .iter()
        .map(|ch| (*ch, inside(ch.start_ms, ch.end_ms.max(ch.start_ms + 1), s0, s1)))
        .filter(|(ch, v)| *v > 0 && v.saturating_mul(2) >= ch.end_ms.saturating_sub(ch.start_ms).max(1))
        .collect();
    if parts.len() >= 2 {
        // a part known to have added nothing (a stop with no power) drew none of the session: no share of it
        let drew: Vec<(&Charge, u64, Option<f64>)> = parts
            .iter()
            .map(|(ch, v)| (*ch, *v, crate::query::charges::energy_added_of(ch).0.filter(|e| e.is_finite())))
            .filter(|(_, _, e)| !e.is_some_and(|e| e < NO_ENERGY_KWH))
            .collect();
        if let [(ch, _, _)] = drew.as_slice() {
            return vec![(*ch, 1.0)];
        }
        if drew.len() >= 2 {
            let by_energy = drew.iter().all(|(_, _, e)| e.is_some());
            let weights: Vec<f64> =
                drew.iter().map(|(_, v, e)| if by_energy { e.unwrap_or(0.0) } else { *v as f64 }).collect();
            let sum: f64 = weights.iter().sum();
            if sum > 0.0 {
                return drew.iter().zip(weights).map(|((ch, _, _), w)| (*ch, w / sum)).collect();
            }
        }
    }
    // the time they truly share first: the slack decides only between rows that share the same (none, mostly), or the
    // next charge a few minutes on would take the session of a stop shorter than the slack
    rows.iter()
        .map(|ch| {
            let shared = inside(ch.start_ms, ch.end_ms.max(ch.start_ms + 1), s0, s1);
            ((shared, overlap(ch.start_ms, ch.end_ms, s.start_ms, s.end_ms)), *ch)
        })
        .filter(|((_, near), _)| *near > 0)
        .max_by_key(|(v, ch)| (*v, std::cmp::Reverse(ch.start_ms)))
        .map(|(_, ch)| vec![(ch, 1.0)])
        .unwrap_or_default()
}

/// Works a car's matches out: each of its sessions to its rows ([`rows_of`]) in each source of rows, so the row of
/// the visit the lists show has it whichever source that is.
fn match_car(e: &Engine, car: CarId) -> Result<Matches> {
    let all = e.invoice_sessions()?;
    let mut mine: Vec<&Session> = all.values().filter(|s| s.car == Some(car)).collect();
    mine.sort_by_key(|s| (s.start_ms, s.key.clone()));
    let mut out = Matches::default();
    if mine.is_empty() {
        return Ok(out);
    }
    let places = e.places();
    // the car's charges around its sessions, read once per stretch of sessions close together
    let mut i = 0;
    while i < mine.len() {
        let from = mine[i].start_ms.saturating_sub(24 * 3_600_000);
        let mut j = i;
        let mut to = mine[i].end_ms;
        while j + 1 < mine.len() && mine[j + 1].start_ms <= to + 7 * 86_400_000 {
            j += 1;
            to = to.max(mine[j].end_ms);
        }
        let charges: Vec<Charge> = crate::pipeline::all_rows(&e.inner.db, car, from, to + TIME_SLACK_MS + 1, None)?;
        // (a place or an energy of an import that can't be right matches no invoice)
        let charges: Vec<Charge> = charges.into_iter().map(|ch| e.row_read(ch)).collect();
        for s in &mine[i..=j] {
            let mut rows: Vec<Matched> = Vec::new();
            for source in Source::ALL {
                let of: Vec<&Charge> =
                    charges.iter().filter(|ch| ch.source == source && could_be(s, ch, &places)).collect();
                for (ch, share) in rows_of(s, &of) {
                    out.by_charge.entry(ch.id).or_default().push(Part { key: s.key.clone(), share });
                    rows.push(Matched {
                        charge: ch.id,
                        source: ch.source,
                        inputs: ch.inputs,
                        start_ms: ch.start_ms,
                        share,
                    });
                }
            }
            rows.sort_by(|a, b| {
                (b.source == Source::Live).cmp(&(a.source == Source::Live)).then(b.share.total_cmp(&a.share))
            });
            if !rows.is_empty() {
                out.by_session.insert(s.key.clone(), rows);
            }
        }
        i = j + 1;
    }
    Ok(out)
}

/// The name of the site of the session with the largest share that names one ([`Engine::invoice_site_of`]): "Tesla
/// Supercharger, <site>", the site alone when it says it is a Supercharger already.
fn site_of(parts: &[(Session, f64)]) -> Option<String> {
    let best = parts
        .iter()
        .filter_map(|(s, share)| Some((s.site.as_deref().map(str::trim).filter(|t| !t.is_empty())?, *share)))
        .fold(None::<(&str, f64)>, |best, (site, share)| match best {
            Some((_, b)) if b >= share => best,
            _ => Some((site, share)),
        })?
        .0;
    Some(if best.to_ascii_lowercase().contains("supercharger") {
        best.to_string()
    } else {
        format!("Tesla Supercharger, {best}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_charge_is_named_by_its_largest_sessions_site() {
        let at = |site: Option<&str>| Session { site: site.map(str::to_string), ..s("tesla-1", Some(1.0), "USD") };
        assert_eq!(site_of(&[]), None);
        assert_eq!(site_of(&[(at(None), 1.0), (at(Some("  ")), 0.5)]), None);
        assert_eq!(
            site_of(&[(at(Some("Testville, XA - Made-up Road")), 0.3), (at(Some("Otherton, XA")), 0.7)]).as_deref(),
            Some("Tesla Supercharger, Otherton, XA")
        );
        // an empty site is passed over for one that names it, however small its share
        assert_eq!(
            site_of(&[(at(Some("")), 0.9), (at(Some(" Testville, XA ")), 0.1)]).as_deref(),
            Some("Tesla Supercharger, Testville, XA")
        );
        assert_eq!(site_of(&[(at(Some("Testville Supercharger")), 1.0)]).as_deref(), Some("Testville Supercharger"));
    }

    fn s(key: &str, total: Option<f64>, cur: &str) -> Session {
        Session {
            key: key.into(),
            source: "tesla".into(),
            account: "ta1".into(),
            vehicle: None,
            car: None,
            invoice_id: None,
            invoice_name: None,
            site: None,
            lat: None,
            lon: None,
            country_code: None,
            start_ms: 1,
            end_ms: 2,
            total,
            currency: Some(cur.into()),
            kwh_billed: Some(10.0),
            minutes_billed: None,
            fees: vec![Fee {
                kind: "idle".into(),
                amount: 1.5,
                rate: Some(0.5),
                usage: Some(3.0),
                unit: Some("min".into()),
            }],
            first_seen_ms: 0,
            updated_ms: 0,
            pdf: false,
            pdf_bytes: 0,
            pdf_read: 0,
            taxed: None,
        }
    }

    #[test]
    fn keys_and_pdfs() {
        assert!(key_ok("tesla-123"));
        assert!(key_ok("teslafi-a_b.c-9"));
        assert!(!key_ok("tesla-"));
        assert!(!key_ok("123"));
        assert!(!key_ok("tesla-1 2"));
        assert!(!key_ok("other-1"));
        assert_eq!(key_for("tesla", "12/34"), Some("tesla-1234".into()));
        assert_eq!(key_for("tesla", "//"), None);
        assert!(is_pdf(b"%PDF-1.4\n%made up"));
        assert!(!is_pdf(b"<html>"));
    }

    #[test]
    fn a_new_session_past_the_most_kept_is_told_not_dropped_unseen() {
        let mut all = BTreeMap::new();
        let (out, _) = merge(&mut all, &[s("tesla-1", Some(1.0), "EUR"), s("tesla-2", Some(2.0), "EUR")], 10, 2);
        assert_eq!((out.new, out.left_out), (2, 0));
        // full: a known one is still kept up to date
        let (out, _) = merge(&mut all, &[s("tesla-3", Some(3.0), "EUR"), s("tesla-1", Some(1.5), "EUR")], 20, 2);
        assert_eq!((out.new, out.changed, out.left_out), (0, 1, 1));
        assert_eq!((all.len(), all["tesla-1"].total), (2, Some(1.5)));
    }

    #[test]
    fn a_session_read_again_loses_neither_its_cost_nor_its_car() {
        let mut all = BTreeMap::new();
        let mut known = s("tesla-1", Some(5.0), "EUR");
        (known.account, known.vehicle, known.car) = ("ta1".into(), Some("tv1".into()), Some(7));
        merge(&mut all, std::slice::from_ref(&known), 10, 9);
        // listed again without its fees
        let bare = Session { fees: Vec::new(), total: None, kwh_billed: None, currency: None, ..known.clone() };
        let (out, _) = merge(&mut all, &[bare], 20, 9);
        assert_eq!((out.same, all["tesla-1"].total, all["tesla-1"].fees.len()), (1, Some(5.0), 1));
        // read with another account, that does not know the car
        let nobodys = Session { account: "ta2".into(), vehicle: None, car: None, ..known.clone() };
        let (out, _) = merge(&mut all, std::slice::from_ref(&nobodys), 30, 9);
        assert_eq!((out.same, all["tesla-1"].car, all["tesla-1"].account.as_str()), (1, Some(7), "ta1"));
        // the account it was read with takes back what it said of the car
        let (out, _) = merge(&mut all, &[Session { account: "ta1".into(), ..nobodys }], 40, 9);
        assert_eq!((out.changed, all["tesla-1"].car), (1, None));
    }

    #[test]
    fn a_charges_sessions_add_up_in_one_currency() {
        let c = cost_of(&[
            s("tesla-1", Some(10.0), "EUR"),
            s("tesla-2", Some(2.255), "EUR"),
            s("tesla-3", Some(9.0), "USD"),
        ])
        .unwrap_or_else(|| panic!("a cost"));
        assert_eq!(c.amount, 12.26);
        assert_eq!(c.currency, "EUR");
        assert_eq!(c.source, "tesla_invoice");
        assert_eq!(c.parts.len(), 2);
        assert!(cost_of(&[s("tesla-1", None, "EUR")]).is_none());
        assert_eq!(s("tesla-1", None, "EUR").idle_fee(), Some(1.5));
    }

    /// A made-up session billed `kwh` by the kWh (`min`: by the minute instead).
    fn billed(key: &str, source: &str, kwh: Option<f64>, min: Option<f64>, start: u64) -> Session {
        let fee = |unit: &str, usage: f64| Fee {
            kind: "charging".into(),
            amount: usage * 0.4,
            rate: Some(0.4),
            usage: Some(usage),
            unit: Some(unit.into()),
        };
        let mut fees: Vec<Fee> = Vec::new();
        fees.extend(kwh.map(|k| fee("kwh", k)));
        fees.extend(min.map(|m| fee("min", m)));
        Session {
            source: source.into(),
            start_ms: start,
            end_ms: start + 1000,
            kwh_billed: kwh,
            minutes_billed: min,
            fees,
            ..s(key, Some(5.0), "USD")
        }
    }

    #[test]
    fn grid_energy_comes_from_sessions_billed_by_the_kwh() {
        let two = [billed("tesla-1", "tesla", Some(12.0), None, 0), billed("tesla-2", "tesla", Some(8.5), None, 5000)];
        assert_eq!(billed_grid_kwh(&two), Some(20.5));
        // by the minute: unknown
        assert_eq!(billed_grid_kwh(&[billed("tesla-1", "tesla", None, Some(30.0), 0)]), None);
        // by the kWh and by the minute in one charge: unknown
        let mixed =
            [billed("tesla-1", "tesla", Some(12.0), None, 0), billed("tesla-2", "tesla", None, Some(30.0), 5000)];
        assert_eq!(billed_grid_kwh(&mixed), None);
        // one visit read by Tesla and TeslaFi: Tesla's kWh only
        let twin = [
            billed("tesla-1", "tesla", Some(12.0), None, 0),
            Session { kwh_billed: Some(13.0), ..billed("teslafi-9", "teslafi", None, None, 100) },
        ];
        assert_eq!(billed_grid_kwh(&twin), Some(12.0));
        // TeslaFi alone (no kWh, no units)
        assert_eq!(billed_grid_kwh(&[billed("teslafi-9", "teslafi", None, None, 0)]), None);
        // a split charge's share
        assert_eq!(billed_grid_kwh(&[scaled(&billed("tesla-1", "tesla", Some(12.0), None, 0), 0.5)]), Some(6.0));
        // nothing billed
        assert_eq!(billed_grid_kwh(&[billed("tesla-1", "tesla", Some(0.0), None, 0)]), None);
        assert_eq!(billed_grid_kwh(&[]), None);
        // a kWh figure but no charging fee naming a unit: unknown
        let bare = Session { fees: Vec::new(), ..billed("tesla-1", "tesla", Some(12.0), None, 0) };
        assert_eq!(billed_grid_kwh(&[bare]), None);
    }

    #[test]
    fn one_visit_read_by_two_inputs_counts_once() {
        let at = |key: &str, source: &str, start: u64, end: u64, total: f64| Session {
            source: source.into(),
            start_ms: start,
            end_ms: end,
            ..s(key, Some(total), "USD")
        };
        // the same visit from Tesla and from TeslaFi: Tesla's counts, whichever was read first
        let both = [at("teslafi-9", "teslafi", 1000, 9000, 20.5), at("tesla-1", "tesla", 2000, 9500, 20.0)];
        let c = cost_of(&both).unwrap_or_else(|| panic!("a cost"));
        assert_eq!((c.amount, c.source.as_str()), (20.0, "tesla_invoice"));
        assert_eq!(counted(&both).iter().map(|s| s.key.as_str()).collect::<Vec<_>>(), vec!["tesla-1"]);
        // plugged in twice, the second visit read by TeslaFi alone: both count
        let twice = [at("tesla-1", "tesla", 1000, 9000, 20.0), at("teslafi-9", "teslafi", 20_000, 30_000, 5.0)];
        assert_eq!(cost_of(&twice).map(|c| c.amount), Some(25.0));
        // TeslaFi alone
        let one = [at("teslafi-9", "teslafi", 1000, 9000, 20.5)];
        assert_eq!(cost_of(&one).map(|c| (c.amount, c.source)), Some((20.5, "teslafi".into())));
    }

    #[test]
    fn overlaps_with_slack() {
        assert!(overlap(0, 1000, 500, 2000) > 0);
        assert!(overlap(15 * 60_000, 40 * 60_000, 0, 10 * 60_000) > 0);
        assert_eq!(overlap(10 * 60_000 * 3, 10 * 60_000 * 4, 0, 60_000), 0);
    }

    #[test]
    fn a_session_can_be_a_charge_listed_dc_inferred_or_said() {
        let charger = model::Place {
            id: 1,
            name: "Made-up Charger".into(),
            kind: model::PlaceKind::Charger,
            lat: -30.5,
            lon: -140.2,
            radius_m: 100.0,
            price: None,
        };
        let places = crate::placing::Places::new(vec![charger], Default::default());
        let ch = |kind, power: Option<f64>, minutes: u64, lat: f64| Charge {
            id: 1,
            car: 1,
            start_ms: 0,
            end_ms: minutes * 60_000,
            position: Some(model::Position { t_ms: 0, lat, lon: -140.2, ..model::Position::default() }),
            place: None,
            address: None,
            kind,
            charger_phases_max: None,
            charger_voltage_max_v: None,
            energy_added_kwh: Some(10.0),
            energy_used_kwh: None,
            energy_spans: None,
            start_soc: None,
            end_soc: None,
            start_range_km: None,
            end_range_km: None,
            power_max_kw: power,
            outside_temp_avg_c: None,
            battery_temp_avg_c: None,
            cost: None,
            source: Source::Live,
            inputs: model::Inputs::NONE,
            rules_version: 0,
        };
        let sess = s("tesla-1", Some(10.0), "EUR");
        // no stored kind: 50 kW, or at a saved charger place, is DC; 7 kW for 3 h is AC
        assert!(could_be(&sess, &ch(None, Some(50.0), 20, -31.0), &places));
        assert!(could_be(&sess, &ch(None, Some(18.0), 20, -30.5), &places));
        assert!(!could_be(&sess, &ch(None, Some(7.0), 180, -31.0), &places));
        assert!(could_be(&sess, &ch(Some(ChargeKind::Dc), None, 20, -31.0), &places));
        assert!(!could_be(&sess, &ch(Some(ChargeKind::Ac), Some(50.0), 20, -31.0), &places));
    }
}
