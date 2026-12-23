//! Supercharger invoices, read from Tesla with the account's own Owner API tokens: only when an admin turned them on
//! (`/integrations/tesla` `invoices`), read only, in the poller's pacing (one request at a time, after the cars).
//!
//! Two kinds of read, for global accounts only (no public source names a host for China, where Tesla's charging
//! history is not open yet):
//!
//! - **The charging history** of a vehicle, a page at a time. Tesla documents none of the ways to ask for it, and one
//!   that gives the newest sessions may ignore the page number, so there are four ([`Way`]), tried in turn until one
//!   is known to have reached the oldest session. Three are a `GET` on Tesla's ownership host
//!   ([`crate::hosts::OWNERSHIP_HOST`]), `/mobile-app/charging/history?vin=...&deviceLanguage=en&deviceCountry=US&
//!   operationName=getChargingHistoryV2` with the page asked for as `pageNo=N&pageSize=25`, or as
//!   `pageNumber=N&pageSize=25&sortBy=start_datetime&sortOrder=DESC`, or the same with `ASC` (the oldest first). The
//!   last is the read-only GraphQL query of the same name Tesla's app sends, a `POST` to
//!   [`crate::hosts::CHARGING_HOST`] ([`history_query`]).
//!   The records are the shape Tesla documents for the Fleet API's `/api/1/dx/charging/history`: `sessionId`, `vin`,
//!   `siteLocationName`, `chargeStartDateTime`, `chargeStopDateTime`, `unlatchDateTime`, `countryCode`, `fees[]`
//!   (`feeType` `CHARGING` / `PARKING`, `currencyCode`, `rateBase`, `usageBase`/`usageTier*`, `totalDue`, `netDue`,
//!   `uom`), `invoices[]` (`fileName`, `contentId`).
//! - **An invoice's PDF**: `GET /mobile-app/charging/invoice/{contentId}?deviceLanguage=en&deviceCountry=US&vin=...`
//!   on the ownership host.
//!
//! The backfill reads every page of each vehicle's history once (resumable: the way and the next page are saved with
//! the account), then the first pages are read again once a day and soon after a DC charge ends, up to a session that
//! led the history when it was last read ([`Walk`]); then each invoice not kept yet is downloaded, one request at a
//! time. A full VIN goes to Tesla in the query (Tesla asks for it) and is never stored or logged here.

use crate::store::ErrorInfo;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Records asked per page. Tesla may give fewer than asked: a short page is not the last one, an empty page is.
pub const PAGE_SIZE: u32 = 25;
/// The most pages of one vehicle's history read in one go (a lifetime of Supercharging is well under this).
pub const MAX_PAGES: u32 = 400;
/// A page that Tesla fails this many times in a row, waits between them, ends that way of asking
/// ([`End::Refused`]): the next one goes on.
pub const END_TRIES: u32 = 4;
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

/// A way to ask for a page of a vehicle's history, in the order they are tried.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Way {
    #[default]
    PageNo,
    PageNumber,
    /// As [`Way::PageNumber`], the oldest session first.
    OldestFirst,
    /// The GraphQL query of Tesla's app. It may list the sessions of every car of the account.
    Graphql,
}

pub const WAYS: [Way; 4] = [Way::PageNo, Way::PageNumber, Way::OldestFirst, Way::Graphql];

impl Way {
    /// The first page asked for.
    fn start(self) -> u32 {
        u32::from(self != Way::PageNo)
    }
}

/// How a read of the history ended, from the best to the worst for who wants every session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum End {
    /// At the oldest session (a check: at a session known before).
    Reached,
    /// No more came, but that may not be all: only one full page (or nothing) ever came, Tesla told of more than it
    /// gave, or a record could not be read.
    Unsure,
    /// The same page came again: Tesla ignores the page number asked for this way.
    SamePage,
    /// A page failed [`END_TRIES`] times.
    Refused,
}

impl End {
    pub fn word(self) -> &'static str {
        match self {
            End::Reached => "reached",
            End::Unsure => "unsure",
            End::SamePage => "same_page",
            End::Refused => "refused",
        }
    }
}

/// How far the invoices of an account are read, saved with the account (a restart goes on where it was).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    /// Each vehicle's backfill (by Tesla's id of it).
    #[serde(default)]
    pub backfill: BTreeMap<String, Backfill>,
    /// The way that last reached the oldest session: the account's next backfill starts with it.
    #[serde(default)]
    pub way: Option<Way>,
    /// The first way that gave the newest sessions: the checks ask that way.
    #[serde(default)]
    pub newest_by: Option<Way>,
    #[serde(default)]
    pub last_check_ms: Option<u64>,
    /// The next daily check (or a check soon after a DC charge ended).
    #[serde(default)]
    pub next_check_ms: u64,
    /// The checks under way, by vehicle (empty: none).
    #[serde(default)]
    pub checks: BTreeMap<String, Walk>,
    /// No invoice request before this (after an error of the whole account's), and how many errors in a row.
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

/// One read of a vehicle's history one way, page after page: its backfill, or a check for new sessions.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Walk {
    pub way: Way,
    pub next_page: u32,
    /// The first page that answered (none yet). Tesla does not say whether `pageNo` counts from 0 or from 1: page 0
    /// is asked for first each time, and page 1 when 0 is refused or empty.
    pub first: Option<u32>,
    /// The keys of the last page read, to tell a server that ignores the page number (the same page again).
    pub last_page: Vec<String>,
    /// The keys of every session this walk read, and how many different pages they came on (a page of mostly the same
    /// sessions counts once).
    pub seen: BTreeSet<String>,
    pub pages: u32,
    /// Records that could not be read (no id or no start time).
    pub unread: u64,
    /// The keys of the newest page with sessions: a later check that meets one has read all that came since. A
    /// backfill's next way of asking takes it over.
    pub top: Vec<String>,
    /// The way that gave `top`: a check asks the same way, so it meets those keys (GraphQL's newest page may hold
    /// other cars' sessions only, and the others' this car's only).
    pub top_by: Way,
    /// The page to read next failed: not asked for before this, how many errors in a row, and how many of those were
    /// Tesla's answer for it. One vehicle's failing history holds up no other vehicle, nor the PDFs.
    pub retry_ms: u64,
    pub errors: u32,
    pub refusals: u32,
    /// One of those was a plain no, not a [`Failure::Passing`].
    pub told_no: bool,
    pub error: Option<ErrorInfo>,
}

/// How a page asked for failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// Tesla says there is no such page.
    Gone,
    /// Tesla refuses it, or its answer is no history.
    Refused,
    /// Its host is down, out of reach or limits requests: it may answer later.
    Passing,
}

/// What Tesla's refusal of a page means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// Another page is asked for at once.
    Next,
    /// The same is asked for again later.
    Later,
    /// The walk is over.
    Over(End),
}

impl Walk {
    pub fn new(way: Way) -> Walk {
        Walk { way, next_page: way.start(), ..Walk::default() }
    }

    /// Takes in the page asked for. How the walk ended, when it is over: at an empty page, at a session of `known`
    /// (the [`Walk::top`] of the read before), where Tesla says it is the last, at a page given again, or, the oldest
    /// first, where it meets the newest page. The first `pageNo` page may come twice (as page 0 and as page 1), and
    /// page 0 may be empty where pages count from 1. A page with no readable session is never taken for one given
    /// again: there is nothing to compare.
    pub fn read(&mut self, page: &Page, known: &[String]) -> Option<End> {
        let n = self.next_page;
        let first = *self.first.get_or_insert(n);
        let keys = page.keys();
        let new = keys.iter().filter(|k| !self.seen.contains(*k)).count();
        // (most of them new: a session that came meanwhile moves the others by one, and makes no other page of it)
        self.pages += u32::from(new * 2 > keys.len());
        self.unread += page.records.saturating_sub(keys.len()) as u64;
        self.seen.extend(keys.iter().cloned());
        let twice = u32::from(self.way == Way::PageNo);
        let end = if keys.iter().any(|k| known.contains(k)) || self.met_newest(page, &keys) {
            Some(End::Reached)
        } else if page.records == 0 && n > 0 {
            Some(if self.all_came(page) { End::Reached } else { End::Unsure })
        } else if self.told_last(page) && self.all_came(page) {
            Some(End::Reached)
        } else if n > first + twice && !keys.is_empty() && keys == self.last_page {
            Some(End::SamePage)
        } else if n - first + 1 >= MAX_PAGES {
            Some(End::Unsure)
        } else {
            None
        };
        if self.top.is_empty() && self.way != Way::OldestFirst {
            self.top.clone_from(&keys);
            self.top_by = self.way;
        }
        self.last_page = keys;
        self.next_page = n + 1;
        self.clear();
        end
    }

    /// Whether Tesla says there is nothing after this page. The count is believed only where Tesla does not say
    /// whether more come: it may be the page's own.
    fn told_last(&self, page: &Page) -> bool {
        page.more.map_or(page.total == Some(self.seen.len() as u64), |more| !more)
    }

    /// Whether the sessions read are all there are, at a page that looks like the last. One full page and then no
    /// more is also what a way of asking that ignores the page number gives, and so is nothing at all from one that
    /// is not served: only GraphQL is believed there.
    fn all_came(&self, page: &Page) -> bool {
        let have = self.seen.len();
        let more = page.total.is_some_and(|t| t > have as u64) || (page.records == 0 && page.more == Some(true));
        if more || self.unread > 0 || have < self.top.len() {
            return false;
        }
        let graphql = self.way == Way::Graphql;
        if have == 0 {
            return graphql;
        }
        self.pages > 1 || have < PAGE_SIZE as usize || (graphql && self.told_last(page))
    }

    /// Whether a read from the oldest session on came to the newest page: nothing is missing between them. The page
    /// must run from old to new, and not be the newest page itself with its order turned round.
    fn met_newest(&self, page: &Page, keys: &[String]) -> bool {
        let (Some(a), Some(b), Some(oldest)) = (page.sessions.first(), page.sessions.last(), keys.first()) else {
            return false;
        };
        self.way == Way::OldestFirst
            && self.unread == 0
            && a.start_ms < b.start_ms
            && keys.iter().any(|k| self.top.contains(k))
            && (self.pages > 1 || !self.top.contains(oldest))
    }

    /// Tesla would not give the page asked for.
    pub fn refused(&mut self, why: Failure) -> Refused {
        if why == Failure::Gone && self.way == Way::PageNo {
            // pages may count from 1: a refused page 0 says so
            if self.first.is_none() && self.next_page == 0 {
                self.next_page = 1;
                return Refused::Next;
            }
            // page 0 was empty, and there is no page 1
            if self.first == Some(0) && self.next_page == 1 && self.seen.is_empty() && self.unread == 0 {
                return Refused::Over(End::Unsure);
            }
        }
        if self.first.is_none() {
            self.next_page = self.way.start();
        }
        self.refusals += 1;
        self.told_no |= why != Failure::Passing;
        if self.refusals >= END_TRIES { Refused::Over(End::Refused) } else { Refused::Later }
    }

    /// The page to read next failed with `e`: asked for again later, each time later than the last.
    pub fn wait(&mut self, e: ErrorInfo, first_ms: u64, max_ms: u64) {
        self.retry_ms = e.at_ms.saturating_add(wait_ms(self.errors, first_ms, max_ms));
        // (new sessions may move the page read before to this one meanwhile: that is not the same page again)
        self.last_page.clear();
        self.errors += 1;
        self.error = Some(e);
    }

    /// Nothing wrong with the page to read next.
    fn clear(&mut self) {
        (self.retry_ms, self.errors, self.refusals, self.told_no, self.error) = (0, 0, 0, false, None);
    }
}

/// The wait after `errors` errors in a row and one more: doubling, up to the longest.
fn wait_ms(errors: u32, first_ms: u64, max_ms: u64) -> u64 {
    first_ms.saturating_mul(1u64 << errors.min(16)).min(max_ms)
}

/// One vehicle's backfill.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Backfill {
    /// Where it is (its `top` is then moved on by each check).
    #[serde(flatten)]
    pub walk: Walk,
    pub done: bool,
    /// Done only because no way got past a page that failed [`END_TRIES`] times: that page is asked for again once a
    /// day (and so are those of `resume`), and the history read on from it when it comes.
    #[serde(default)]
    pub ended_by_error: bool,
    /// How each way tried so far ended.
    #[serde(default)]
    pub ends: BTreeMap<Way, End>,
    /// How the whole read ended (none: still reading). [`End::Refused`] while not `done`: every way was refused and
    /// nothing came, asked again once a day.
    #[serde(default)]
    pub end: Option<End>,
    /// The walks a refused page ended that may go on later: some pages came, or the failures were all passing ones.
    /// Each is asked for its page again once a day when no way reached the oldest session.
    #[serde(default)]
    pub resume: BTreeMap<Way, Walk>,
    #[serde(default)]
    pub found: u64,
    /// The car the vehicle was matched to when its history was read (`None`: not matched). The sessions carry the
    /// car they were read for, so a backfill read while the vehicle was not matched yet left them with no car: a new
    /// match reads the history again ([`Progress::rematched`]).
    #[serde(default)]
    pub car: Option<model::CarId>,
    /// How its sessions were read ([`READ_AS`]; 0 in a progress saved before this was kept): a history read an
    /// older way is read again once, so the sessions stored from it are read as they are now (local times put in the
    /// site's zone, the rates and currency read as now).
    #[serde(default)]
    pub read_as: u32,
}

impl Backfill {
    /// Whether the newest sessions were read, so that a check has something to read up to: when it is done, and while
    /// further ways are tried for the older ones.
    pub fn checkable(&self) -> bool {
        self.done || (!self.ends.is_empty() && !self.walk.top.is_empty())
    }
}

/// How sessions are read now: a backfill read an older way ([`Backfill::read_as`]) is done again once. 2: up to an
/// empty page (before, a page shorter than asked ended it, and the older sessions were never read). 3: a page that
/// fails is no sure end (before, one passing error could end it, and a check could leave new sessions unread). 4: a
/// page given again is no sure end (before, the sessions after the newest 25 were never read), and a session of a
/// car not known here is not given to the car asked for.
pub const READ_AS: u32 = 4;

impl Progress {
    /// Starts the backfill again for each vehicle (Tesla id, the car it is matched to now) whose history was read
    /// for another car (or none), or read an older way ([`READ_AS`]): the sessions read again then carry the car,
    /// and match its charges. Returns the vehicles started again.
    pub fn rematched(&mut self, vehicles: &[(String, Option<model::CarId>)]) -> Vec<String> {
        let mut again = Vec::new();
        for (tid, car) in vehicles {
            if self.backfill.get(tid).is_some_and(|b| b.car != *car || b.read_as < READ_AS) {
                self.backfill.remove(tid);
                self.checks.remove(tid);
                again.push(tid.clone());
            }
        }
        again
    }

    /// The way to ask next, of those not in `ends`: the one that reached the oldest session before, then the others
    /// in turn. The oldest first needs the newest page to meet, so the way that gives it goes before.
    fn next_way(&self, ends: &BTreeMap<Way, End>) -> Option<Way> {
        let straight = self.way.filter(|w| *w != Way::OldestFirst);
        let first = [straight, self.newest_by, self.way];
        first.into_iter().flatten().chain(WAYS).find(|w| !ends.contains_key(w))
    }

    /// Starts the backfill of a vehicle that has none, matched to `car` now.
    pub fn start(&mut self, tid: &str, car: Option<model::CarId>) {
        if self.backfill.contains_key(tid) {
            return;
        }
        let walk = Walk::new(self.next_way(&BTreeMap::new()).unwrap_or_default());
        let b = Backfill { walk, car, read_as: READ_AS, ..Backfill::default() };
        self.backfill.insert(tid.to_string(), b);
    }

    /// The way a check of a vehicle for new sessions asks: the one that gave the page it reads up to.
    pub fn check_way(&self, tid: &str) -> Way {
        let top_by = self.backfill.get(tid).filter(|b| !b.walk.top.is_empty()).map(|b| b.walk.top_by);
        top_by.or(self.newest_by).unwrap_or_default()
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

    /// How the reads of the histories of `vehicles` ended, the worst of them (none: one is still being read). One an
    /// older server read, of a car that has left the account since, says nothing: it is not read again.
    pub fn end(&self, vehicles: &[String]) -> Option<End> {
        let ends = vehicles.iter().map(|v| self.backfill.get(v));
        let ends = ends.filter(|b| !b.is_some_and(|b| b.done && b.end.is_none())).map(|b| b?.end);
        ends.collect::<Option<Vec<End>>>()?.into_iter().max()
    }

    /// The walk under way of a vehicle: its check's, or its backfill's.
    pub fn walk(&mut self, tid: &str, check: bool) -> Option<&mut Walk> {
        if check { self.checks.get_mut(tid) } else { self.backfill.get_mut(tid).map(|b| &mut b.walk) }
    }

    /// The backfill of a vehicle came to an `end` one way at `now_ms`: it is done when that is the oldest session, or
    /// when no other way is left; else the next way goes on.
    pub fn backfilled(&mut self, tid: &str, end: End, now_ms: u64, check_ms: u64) {
        let Some(mut b) = self.backfill.remove(tid) else { return };
        let mut last = std::mem::take(&mut b.walk);
        let (error, told_no) = (last.error.take(), last.told_no);
        last.clear();
        last.last_page.clear();
        b.ends.insert(last.way, end);
        let (top, top_by) = (last.top.clone(), last.top_by);
        let led = |w: Walk| Walk { top: top.clone(), top_by, ..w };
        let later = now_ms.saturating_add(check_ms);
        let over = |b: &mut Backfill, end: End| {
            (b.done, b.ended_by_error, b.end) = (true, end == End::Refused, Some(end));
        };
        if end == End::Reached {
            self.way = Some(last.way);
            b.resume.clear();
            b.walk = led(Walk { next_page: last.next_page, ..Walk::new(last.way) });
            over(&mut b, End::Reached);
        } else {
            if end == End::Refused && (last.first.is_some() || !told_no) {
                // (one try a day from now on, until a page of it comes)
                (last.retry_ms, last.refusals) = (later, END_TRIES - 1);
                b.resume.insert(last.way, last);
            }
            let came = b.ends.values().any(|e| *e != End::Refused) || b.resume.values().any(|w| w.first.is_some());
            let soonest = b.resume.iter().min_by_key(|(_, w)| w.retry_ms).map(|(way, _)| *way).filter(|_| came);
            if let Some(way) = self.next_way(&b.ends) {
                b.walk = led(Walk::new(way));
                if top.is_empty() {
                    // (nothing came yet: what is wrong stays told, and once every way was refused each is tried once)
                    b.walk.error = error;
                    b.walk.refusals = if b.end == Some(End::Refused) { END_TRIES - 1 } else { 0 };
                }
            } else if let Some(r) = soonest.and_then(|way| b.resume.remove(&way)) {
                b.walk = led(r);
                over(&mut b, End::Refused);
            } else if let Some(end) = b.ends.values().copied().filter(|e| *e != End::Refused).max() {
                b.walk = led(Walk::default());
                over(&mut b, end);
            } else {
                b.ends.clear();
                b.resume.clear();
                b.end = Some(End::Refused);
                let way = self.next_way(&b.ends).unwrap_or_default();
                b.walk = Walk { retry_ms: later, refusals: END_TRIES - 1, error, ..Walk::new(way) };
            }
        }
        if self.last_check_ms.is_none() && b.checkable() {
            self.last_check_ms = Some(now_ms);
            self.next_check_ms = later;
        }
        self.backfill.insert(tid.to_string(), b);
    }

    /// The check of a vehicle came to an `end` at `now_ms`. Where that is not a session known before, nor the end of
    /// the history, new sessions may be left unread: the backfill starts again, so none stays out.
    pub fn checked(&mut self, tid: &str, end: End, now_ms: u64) {
        self.last_check_ms = Some(now_ms);
        let Some(c) = self.checks.remove(tid) else { return };
        if end == End::Reached || (end != End::Refused && c.seen.is_empty() && c.unread == 0) {
            if let Some(b) = self.backfill.get_mut(tid).filter(|_| !c.top.is_empty()) {
                (b.walk.top, b.walk.top_by) = (c.top, c.way);
            }
            return;
        }
        if c.first.is_none() && self.newest_by == Some(c.way) {
            // this way of asking is not served any more
            self.newest_by = None;
        }
        self.backfill.remove(tid);
    }

    pub fn note_error(&mut self, e: ErrorInfo, first_ms: u64, max_ms: u64) {
        self.wait_until_ms = e.at_ms.saturating_add(wait_ms(self.errors, first_ms, max_ms));
        self.errors += 1;
        self.last_error = Some(e);
    }

    /// A request went well: what is still wrong is a vehicle's history that is refused (none: nothing).
    pub fn note_ok(&mut self) {
        self.errors = 0;
        let walks = self.backfill.values().map(|b| &b.walk).chain(self.checks.values());
        self.last_error = walks.filter_map(|w| w.error.as_ref()).max_by_key(|e| e.at_ms).cloned();
    }

    /// Whether Tesla would not give the PDF of `key` [`PDF_TRIES`] times: asked for only once a month from then on.
    pub fn pdf_given_up(&self, key: &str) -> bool {
        self.pdf_failed.get(key).is_some_and(|(_, tries)| *tries >= PDF_TRIES)
    }

    /// When each walk may go on.
    fn retries(&mut self) -> impl Iterator<Item = &mut u64> {
        let backfills = self.backfill.values_mut().flat_map(|b| b.resume.values_mut().chain([&mut b.walk]));
        backfills.chain(self.checks.values_mut()).map(|w| &mut w.retry_ms)
    }

    /// The clock went back by `back_ms`: what is due moves back as far.
    pub fn clock_back(&mut self, back_ms: u64) {
        let earlier = |t: &mut u64| *t = t.saturating_sub(back_ms);
        earlier(&mut self.next_check_ms);
        earlier(&mut self.wait_until_ms);
        self.retries().for_each(earlier);
        if let Some(t) = &mut self.last_check_ms {
            earlier(t);
        }
        // (a PDF given up by an older server is due, not to come)
        self.pdf_failed.values_mut().filter(|(t, _)| *t != u64::MAX).for_each(|(t, _)| earlier(t));
    }

    /// Nothing is due later than it could have been set at `now_ms` (the saved times of a clock that ran ahead):
    /// the check within `check_ms`, the waits within `wait_ms` (a failing page's within the longer of both); a PDF
    /// further off than its longest wait is due.
    pub fn cap(&mut self, now_ms: u64, check_ms: u64, wait_ms: u64) {
        self.next_check_ms = self.next_check_ms.min(now_ms.saturating_add(check_ms));
        self.wait_until_ms = self.wait_until_ms.min(now_ms.saturating_add(wait_ms));
        let longest = now_ms.saturating_add(check_ms.max(wait_ms));
        self.retries().for_each(|t| *t = (*t).min(longest));
        let late = now_ms.saturating_add(PDF_RETRY_LATE_MS);
        self.pdf_failed.values_mut().filter(|(t, _)| *t > late).for_each(|(t, _)| *t = now_ms);
    }

    /// A DC charge ended at `now_ms`: look for its invoice `after_ms` later (Tesla makes it when the cable is
    /// unlatched and the session is billed).
    pub fn soon(&mut self, now_ms: u64, after_ms: u64) {
        self.next_check_ms = self.next_check_ms.min(now_ms + after_ms);
    }
}

/// A page of the history: its sessions, and how many records it held (none: past the last page).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Page {
    pub sessions: Vec<Session>,
    pub records: usize,
    /// How many sessions Tesla says there are in all, and whether more come after this page (none: not said).
    pub total: Option<u64>,
    pub more: Option<bool>,
}

impl Page {
    /// The keys its sessions are kept under.
    pub fn keys(&self) -> Vec<String> {
        self.sessions.iter().filter_map(|s| key_of(&s.id)).collect()
    }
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

/// Whether an answer tells of an error (`errors` or `error`).
fn tells_error(o: &Value) -> bool {
    ["errors", "error"].iter().filter_map(|k| o.get(k)).any(|e| match e {
        Value::Null | Value::Bool(false) => false,
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::String(s) => !s.is_empty(),
        _ => true,
    })
}

/// The records of a history answer: `{ data: [...] }`, `{ response: { data: [...] } }` or `{ response: [...] }`; a
/// `data` of `null` holds none. No records and an error told beside them is no answer: not an empty page.
fn records(v: &Value) -> Option<&[Value]> {
    let inner = v.get("response");
    let data = v.get("data").or_else(|| inner.and_then(|r| r.get("data")));
    let recs: &[Value] = match data {
        Some(Value::Null) => &[],
        d => d.or(inner).unwrap_or(v).as_array()?,
    };
    if recs.is_empty() && (tells_error(v) || inner.is_some_and(tells_error)) {
        return None;
    }
    Some(recs)
}

/// Reads a history page, of a `GET` or of GraphQL (`{ data: { me: { charging: { historyV2: { data: [...] } } } } }`).
/// `None`: not a history answer.
pub fn page(v: &Value) -> Option<Page> {
    let at = match v.pointer("/data/me") {
        Some(me) => me.pointer("/charging/historyV2")?,
        None => v,
    };
    let recs = records(at)?;
    if recs.is_empty() && tells_error(v) {
        return None;
    }
    let told = |k: &str| at.get(k).or_else(|| at.get("response")?.get(k));
    Some(Page {
        records: recs.len(),
        sessions: recs.iter().filter_map(session).collect(),
        total: told("totalResults").and_then(Value::as_u64),
        more: told("hasMoreData").and_then(Value::as_bool),
    })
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

/// The path of a history page asked for one way. The VIN goes in the query because Tesla asks for it; it is checked
/// to be one.
pub fn history_path(vin: &crate::FullVin, way: Way, page: u32) -> Option<String> {
    let v = vin.expose();
    if v.len() != 17 || !v.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let (route, asked) = match way {
        Way::PageNo => (HISTORY, format!("&pageNo={page}&pageSize={PAGE_SIZE}")),
        Way::PageNumber => (HISTORY, sorted(page, "DESC")),
        Way::OldestFirst => (HISTORY, sorted(page, "ASC")),
        // (the page is asked for in the body: [`history_query`])
        Way::Graphql => ("/graphql", String::new()),
    };
    Some(format!("{route}?vin={v}&deviceLanguage=en&deviceCountry=US&operationName=getChargingHistoryV2{asked}"))
}

const HISTORY: &str = "/mobile-app/charging/history";

fn sorted(page: u32, order: &str) -> String {
    format!("&pageNumber={page}&pageSize={PAGE_SIZE}&sortBy=start_datetime&sortOrder={order}")
}

/// The GraphQL query of Tesla's app for a page of the history, with the fields [`session`] reads: a read, and the
/// only query this server sends. No VIN goes in it.
const HISTORY_QUERY: &str = "query getChargingHistoryV2($pageNumber: Int!, $sortBy: String, $sortOrder: SortByEnum) { \
    me { charging { historyV2(pageNumber: $pageNumber, sortBy: $sortBy, sortOrder: $sortOrder) { \
    data { sessionId vin siteLocationName countryCode chargeStartDateTime chargeStopDateTime unlatchDateTime \
    fees { feeType currencyCode rateBase rateTier1 rateTier2 rateTier3 rateTier4 \
    usageBase usageTier1 usageTier2 usageTier3 usageTier4 totalDue netDue uom } \
    invoices { fileName contentId } } \
    totalResults hasMoreData pageNumber } } } }";

/// The body that asks for a page over GraphQL.
pub fn history_query(page: u32) -> String {
    json!({
        "operationName": "getChargingHistoryV2",
        "query": HISTORY_QUERY,
        "variables": { "sortBy": "start_datetime", "sortOrder": "DESC", "pageNumber": page },
    })
    .to_string()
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
        let path = |way| history_path(&vin, way, 3).unwrap();
        assert!(path(Way::PageNo).ends_with("&pageNo=3&pageSize=25"));
        let sorted = "&pageNumber=3&pageSize=25&sortBy=start_datetime&sortOrder=";
        assert!(path(Way::PageNumber).ends_with(&format!("{sorted}DESC")));
        assert!(path(Way::OldestFirst).ends_with(&format!("{sorted}ASC")));
        assert!(path(Way::Graphql).starts_with("/graphql?vin=5YJ3E1EA0PF000001&"));
        for way in WAYS {
            assert!(path(way).contains("operationName=getChargingHistoryV2"));
            assert!(history_path(&crate::FullVin::new("5YJ3E1EA0PF00000&"), way, 1).is_none());
        }
        // the GraphQL query: a read, its braces closed
        let q: Value = serde_json::from_str(&history_query(3)).unwrap();
        let text = q["query"].as_str().unwrap();
        assert_eq!(q["variables"], json!({"sortBy": "start_datetime", "sortOrder": "DESC", "pageNumber": 3}));
        assert!(text.starts_with("query ") && !text.contains("mutation"));
        assert_eq!(text.matches('{').count(), text.matches('}').count());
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
        // so do the waits of a failing page
        p.backfill.insert("1".into(), Backfill::default());
        p.checks.insert("1".into(), Walk { retry_ms: now + DAY, ..Walk::default() });
        p.clock_back(DAY);
        assert_eq!(p.checks["1"].retry_ms, now);
        p.checks.insert("1".into(), Walk { retry_ms: now + 365 * DAY, ..Walk::default() });
        p.cap(now, DAY, 2 * DAY);
        assert_eq!((p.checks["1"].retry_ms, p.backfill["1"].walk.retry_ms), (now + 2 * DAY, 0));
    }

    #[test]
    fn a_vehicle_matched_after_its_history_was_read_is_read_again() {
        let done = |car| Backfill { done: true, car, read_as: READ_AS, ..Default::default() };
        let mut p = Progress::default();
        p.backfill.insert("1001".into(), done(None)); // read while not matched
        p.backfill.insert("1002".into(), done(Some(7))); // read for car 7, still car 7
        p.backfill.insert("1003".into(), done(Some(9))); // read for another car
        p.checks.insert("1001".into(), Walk::default());
        let again = p.rematched(&[("1001".into(), Some(7)), ("1002".into(), Some(7)), ("1003".into(), Some(8))]);
        assert_eq!(again, vec!["1001".to_string(), "1003".to_string()]);
        assert!(!p.backfill.contains_key("1001") && !p.backfill.contains_key("1003") && p.checks.is_empty());
        assert!(p.backfill["1002"].done);
        // the same match again: nothing more to read
        p.backfill.insert("1001".into(), done(Some(7)));
        assert!(p.rematched(&[("1001".into(), Some(7)), ("1002".into(), Some(7))]).is_empty());
        // unmatched again (left out or another car): read again for the new state, once (also after a restart)
        assert_eq!(p.rematched(&[("1002".into(), None)]), vec!["1002".to_string()]);
        assert!(p.backfilling(&["1002".into()]));
        p.backfill.insert("1002".into(), done(None));
        let mut p: Progress = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert!(p.rematched(&[("1002".into(), None)]).is_empty());
        // read an older way (a progress saved by an older server, its check under way): read again once, then not again
        let mut old: Progress = serde_json::from_value(json!({"first_page": 1, "checking": {"1004": 2}, "backfill": {
            "1004": {"next_page": 3, "done": true, "last_page": ["tesla-1"], "found": 5, "car": 7, "read_as": 2}}}))
        .unwrap();
        assert_eq!((old.backfill["1004"].walk.next_page, old.backfill["1004"].done), (3, true));
        assert_eq!(old.rematched(&[("1004".into(), Some(7))]), vec!["1004".to_string()]);
        old.backfill.insert("1004".into(), done(Some(7)));
        assert!(old.rematched(&[("1004".into(), Some(7))]).is_empty());
        let oldest: Backfill = serde_json::from_str(r#"{"next_page":3,"done":true}"#).unwrap();
        assert_eq!((oldest.read_as, oldest.car), (0, None));
    }

    /// GraphQL's shape of an error: status 200, no data, and what went wrong beside it.
    #[test]
    fn no_data_with_an_error_is_no_empty_page() {
        let records = |v: Value| page(&v).map(|p| p.records);
        assert_eq!(records(json!({"data": null})), Some(0));
        assert_eq!(records(json!({"data": []})), Some(0));
        assert_eq!(records(json!({"data": null, "errors": [], "error": null})), Some(0));
        assert_eq!(records(json!({"response": {"data": null}})), Some(0));
        assert_eq!(records(json!({"data": null, "errors": [{"message": "Made-up error"}]})), None);
        assert_eq!(records(json!({"data": [], "error": "made up"})), None);
        assert_eq!(records(json!({"response": {"data": null, "errors": [{"message": "Made-up error"}]}})), None);
        assert_eq!(records(json!({"response": null})), None);
        assert_eq!(records(Value::Null), None);
        // records that came are taken, whatever is told beside them
        assert_eq!(records(json!({"data": [{"nothing": 1}], "errors": [{"message": "Made-up error"}]})), Some(1));
        // GraphQL's: under what was asked for, with how many there are
        let v2 = |h: Value| json!({"data": {"me": {"charging": {"historyV2": h}}}});
        let p = page(&v2(json!({"data": [{"nothing": 1}], "totalResults": 60, "hasMoreData": true}))).unwrap();
        assert_eq!((p.records, p.total, p.more), (1, Some(60), Some(true)));
        assert_eq!(records(v2(json!({"data": [], "totalResults": 0, "hasMoreData": false}))), Some(0));
        assert_eq!(records(v2(Value::Null)), None);
        assert_eq!(records(json!({"data": {"me": null}})), None);
        let mut refused = v2(json!({"data": null}));
        refused["errors"] = json!([{"message": "Made-up error"}]);
        assert_eq!(records(refused), None);
    }

    /// A page of made-up sessions, by their numbers: a higher one is newer.
    fn made(ids: impl IntoIterator<Item = u32>) -> Page {
        let day = |n: u32| json!({"sessionId": n, "chargeStartDateTime": format!("{}-01-01T10:00:00Z", 1980 + n)});
        page(&json!({"data": ids.into_iter().map(day).collect::<Vec<_>>()})).unwrap()
    }

    fn key(n: u32) -> String {
        format!("tesla-{n}")
    }

    /// A page of records with nothing that can be read.
    fn unreadable() -> Page {
        page(&json!({"data": [{"nothing": 1}]})).unwrap()
    }

    #[test]
    fn a_walk_ends_where_the_history_does() {
        let e = || ErrorInfo { code: "x".into(), message: "x".into(), at_ms: 0 };
        // page 0 refused, then page 1 too: page 0 is asked for again, a few times
        let mut w = Walk::default();
        for _ in 1..END_TRIES {
            assert_eq!((w.refused(Failure::Gone), w.next_page), (Refused::Next, 1));
            assert_eq!((w.refused(Failure::Gone), w.next_page), (Refused::Later, 0));
        }
        assert_eq!(w.refused(Failure::Gone), Refused::Next);
        assert_eq!(w.refused(Failure::Gone), Refused::Over(End::Refused));
        // page 0 empty: page 1 is asked for, once; nothing at all is not sure to be all
        let mut w = Walk::default();
        assert_eq!((w.read(&made([]), &[]), w.next_page), (None, 1));
        assert_eq!(w.clone().refused(Failure::Gone), Refused::Over(End::Unsure));
        assert_eq!(w.read(&made([]), &[]), Some(End::Unsure));
        // a page that fails each time: refused; an answer between them starts the count again
        let mut w = Walk::default();
        assert_eq!(w.read(&made([9]), &[]), None);
        assert_eq!(w.refused(Failure::Gone), Refused::Later);
        w.wait(e(), 1000, 10_000);
        assert_eq!((w.retry_ms, w.errors), (1000, 1));
        assert_eq!(w.read(&made([8]), &[]), None);
        assert_eq!((w.retry_ms, w.errors, w.refusals, w.error.is_none()), (0, 0, 0, true));
        for _ in 1..END_TRIES {
            assert_eq!(w.refused(Failure::Refused), Refused::Later);
        }
        assert_eq!(w.refused(Failure::Refused), Refused::Over(End::Refused));
        assert_eq!((w.next_page, w.top.clone()), (2, vec![key(9)]));
        // a page with no readable session, right after an error: read past, not taken for the same page again
        let mut w = Walk::default();
        assert_eq!(w.read(&made([9]), &[]), None);
        assert_eq!(w.read(&made([8]), &[]), None);
        w.wait(e(), 1000, 10_000);
        for p in [unreadable(), unreadable(), made([7])] {
            assert_eq!(w.read(&p, &[]), None);
        }
        assert_eq!(w.clone().read(&made([7]), &[]), Some(End::SamePage));
        assert_eq!(w.read(&made([]), &[]), Some(End::Unsure), "two records could not be read");
        // a check: up to a session that led the history before
        let mut w = Walk::default();
        assert_eq!(w.read(&made([9]), &[key(7)]), None);
        assert_eq!(w.read(&made([8, 7]), &[key(7)]), Some(End::Reached));
    }

    #[test]
    fn one_full_page_and_no_more_is_not_sure_to_be_all() {
        let ends = |way: Way, pages: &[Page]| {
            let mut w = Walk::new(way);
            pages.iter().find_map(|p| w.read(p, &[]))
        };
        let told = |p: Page, total, more| Page { total, more, ..p };
        assert_eq!(ends(Way::PageNo, &[made(6..30), made([])]), Some(End::Reached), "24 are not a full page");
        assert_eq!(ends(Way::PageNo, &[made(6..31), made([])]), Some(End::Unsure));
        // a session that came between two answers makes no second page of it
        assert_eq!(ends(Way::PageNo, &[made(6..31), made(7..32), made([])]), Some(End::Unsure));
        assert_eq!(ends(Way::PageNo, &[made(6..31), made(1..6), made([])]), Some(End::Reached));
        // what Tesla says of it: taken from GraphQL, and elsewhere once a second page came
        let last = |p| told(p, Some(25), Some(false));
        assert_eq!(ends(Way::PageNo, &[last(made(6..31))]), None);
        assert_eq!(ends(Way::Graphql, &[last(made(6..31))]), Some(End::Reached));
        assert_eq!(ends(Way::Graphql, &[told(made(6..31), Some(60), Some(false))]), None);
        assert_eq!(ends(Way::PageNo, &[made(6..31), told(made(1..6), Some(30), None)]), Some(End::Reached));
        assert_eq!(ends(Way::PageNo, &[made(6..30), told(made([]), Some(60), None)]), Some(End::Unsure));
        // (a count that is only the page's, and more after it)
        assert_eq!(ends(Way::Graphql, &[told(made(6..31), Some(25), Some(true))]), None);
        assert_eq!(ends(Way::PageNo, &[told(made(6..26), Some(20), Some(true))]), None);
        // the page number ignored: a way that counts from 1 says so at its second page
        assert_eq!(ends(Way::PageNo, &[made(6..31), made(6..31)]), None);
        assert_eq!(ends(Way::PageNo, &[made(6..31), made(6..31), made(6..31)]), Some(End::SamePage));
        assert_eq!(ends(Way::PageNumber, &[made(6..31), made(6..31)]), Some(End::SamePage));
    }

    #[test]
    fn the_oldest_first_is_read_up_to_the_newest_page() {
        let newest = |n: std::ops::Range<u32>| n.map(key).collect::<Vec<_>>();
        let walk = |top: std::ops::Range<u32>| Walk { top: newest(top), ..Walk::new(Way::OldestFirst) };
        assert_eq!(walk(16..41).read(&made(1..26), &[]), Some(End::Reached), "they overlap");
        // sessions between them are not read yet
        let mut w = walk(36..61);
        assert_eq!(w.read(&made(1..26), &[]), None);
        assert_eq!(w.clone().read(&made(1..26), &[]), Some(End::SamePage));
        assert_eq!(w.read(&made(26..51), &[]), Some(End::Reached));
        assert_eq!(w.top, newest(36..61), "a check still meets the newest page");
        // the order ignored, or only the newest page turned round (a new session on it)
        assert_eq!(walk(16..41).read(&made((16..41).rev()), &[]), None);
        assert_eq!(walk(16..41).read(&made(17..42), &[]), None);
    }

    #[test]
    fn the_ways_are_tried_in_turn_and_the_one_that_worked_is_kept() {
        let mut p = Progress::default();
        let ways = |p: &mut Progress, ends: &[End]| {
            p.backfill.clear();
            p.start("1", None);
            let mut asked = Vec::new();
            for (i, end) in ends.iter().enumerate() {
                let b = p.backfill.get_mut("1").unwrap();
                assert!(!b.done);
                asked.push(b.walk.way);
                (b.walk.first, b.walk.next_page) = (Some(1), 2);
                b.walk.top = vec!["top".into()];
                b.walk.seen.insert(format!("{i}"));
                p.backfilled("1", *end, 1000, 50);
                // (saved and read again each time, as at a restart)
                *p = serde_json::from_str(&serde_json::to_string(p).unwrap()).unwrap();
            }
            asked
        };
        let end = |p: &Progress| (p.backfill["1"].done, p.end(&["1".into()]));
        assert_eq!(ways(&mut p, &[End::SamePage]), WAYS[..1]);
        assert_eq!(end(&p), (false, None));
        assert!(p.backfill["1"].checkable(), "new sessions are looked for meanwhile");
        assert_eq!(p.end(&["1".into(), "2".into()]), None);
        // a car read by an older server and sold since
        let sold = Progress {
            backfill: [("1", Some(End::Reached)), ("2", None)]
                .map(|(v, end)| (v.to_string(), Backfill { done: true, end, ..Backfill::default() }))
                .into(),
            ..Progress::default()
        };
        assert_eq!(sold.end(&["1".into(), "2".into()]), Some(End::Reached));
        assert_eq!(ways(&mut p, &[End::SamePage, End::Unsure, End::SamePage, End::Unsure]), WAYS);
        assert_eq!((end(&p), p.way), ((true, Some(End::SamePage)), None));
        // a way that failed on its way: its page is asked for again once a day when no other did better
        assert_eq!(ways(&mut p, &[End::SamePage, End::Refused, End::SamePage, End::SamePage]), WAYS);
        assert_eq!(end(&p), (true, Some(End::Refused)));
        let b = &p.backfill["1"];
        assert_eq!((b.ended_by_error, b.walk.way, b.walk.next_page), (true, Way::PageNumber, 2));
        assert_eq!((b.walk.retry_ms, b.walk.top.len()), (1050, 1));
        // one that reached the oldest session: first the next time
        assert_eq!(ways(&mut p, &[End::SamePage, End::Reached]), WAYS[..2]);
        assert_eq!((end(&p), p.way), ((true, Some(End::Reached)), Some(Way::PageNumber)));
        assert!(p.backfill["1"].walk.seen.is_empty() && p.backfill["1"].resume.is_empty());
        assert_eq!(ways(&mut p, &[End::SamePage, End::SamePage]), [Way::PageNumber, Way::PageNo]);
        // the oldest first comes after the way that gives the newest page
        (p.way, p.newest_by) = (Some(Way::OldestFirst), Some(Way::PageNo));
        assert_eq!(ways(&mut p, &[End::SamePage, End::Reached]), [Way::PageNo, Way::OldestFirst]);
    }

    #[test]
    fn a_history_refused_every_way_is_asked_for_again_later() {
        let mut p = Progress::default();
        p.start("1", None);
        for _ in WAYS {
            let w = &mut p.backfill.get_mut("1").unwrap().walk;
            assert_eq!(w.retry_ms, 0);
            w.wait(ErrorInfo { code: "forbidden".into(), message: "x".into(), at_ms: 0 }, 1, 100);
            p.backfilled("1", End::Refused, 1000, 50);
        }
        let b = &p.backfill["1"];
        assert_eq!((b.done, b.end, b.walk.way, b.walk.retry_ms), (false, Some(End::Refused), Way::PageNo, 1050));
        assert!(b.walk.error.is_some() && b.ends.is_empty() && b.resume.is_empty() && !b.checkable());
        // then every way once a day, until one answers
        assert_eq!(p.walk("1", false).unwrap().refused(Failure::Refused), Refused::Over(End::Refused));
        p.backfilled("1", End::Refused, 2000, 50);
        let w = &p.backfill["1"].walk;
        assert_eq!((w.way, w.retry_ms, w.refusals), (Way::PageNumber, 0, END_TRIES - 1));
    }

    #[test]
    fn ways_that_only_failed_in_passing_are_each_asked_again() {
        let mut p = Progress::default();
        p.start("1", None);
        let fail = |p: &mut Progress, why: Failure, now: u64| {
            let w = p.walk("1", false).unwrap();
            while w.refused(why) != Refused::Over(End::Refused) {}
            p.backfilled("1", End::Refused, now, 50);
        };
        p.backfilled("1", End::SamePage, 1000, 50);
        fail(&mut p, Failure::Passing, 1010);
        fail(&mut p, Failure::Refused, 1020);
        fail(&mut p, Failure::Passing, 1030);
        let at = |p: &Progress| {
            let b = &p.backfill["1"];
            (b.ended_by_error, b.end, b.walk.way, b.walk.retry_ms)
        };
        assert_eq!(at(&p), (true, Some(End::Refused), Way::PageNumber, 1060));
        // each in its turn, once a day
        fail(&mut p, Failure::Passing, 1060);
        assert_eq!(at(&p), (true, Some(End::Refused), Way::Graphql, 1080));
        // the clock went back: all of them with it
        p.clock_back(10);
        assert_eq!((at(&p).3, p.backfill["1"].resume[&Way::PageNumber].retry_ms), (1070, 1100));
        // a plain no is not asked again
        fail(&mut p, Failure::Refused, 1070);
        assert_eq!(at(&p), (true, Some(End::Refused), Way::PageNumber, 1100));
        fail(&mut p, Failure::Refused, 1100);
        assert_eq!((at(&p).0, at(&p).1), (false, Some(End::SamePage)));
    }

    #[test]
    fn a_check_asks_the_way_that_gave_the_page_it_reads_up_to() {
        let mut p = Progress { newest_by: Some(Way::PageNo), way: Some(Way::Graphql), ..Progress::default() };
        p.start("1", None);
        assert_eq!(p.check_way("1"), Way::PageNo, "no page came yet");
        p.walk("1", false).unwrap().read(&made([9, 8]), &[]);
        p.backfilled("1", End::Reached, 1000, 50);
        assert_eq!(p.check_way("1"), Way::Graphql);
        // another way goes on after it: the page is still the first one's
        p.backfill.clear();
        p.start("1", None);
        p.walk("1", false).unwrap().read(&made([9, 8]), &[]);
        p.backfilled("1", End::SamePage, 1000, 50);
        assert_eq!((p.walk("1", false).unwrap().way, p.check_way("1")), (Way::PageNo, Way::Graphql));
    }

    #[test]
    fn a_check_that_met_no_known_session_has_the_history_read_again() {
        let walk = |top: &str| Walk {
            next_page: 2,
            first: Some(0),
            top: vec![top.into()],
            seen: [top.to_string()].into(),
            ..Walk::default()
        };
        let known = Backfill { walk: walk("old"), done: true, ..Default::default() };
        let mut p = Progress { newest_by: Some(Way::PageNumber), ..Default::default() };
        p.backfill.insert("1".into(), known.clone());
        p.checks.insert("1".into(), walk("new"));
        p.checked("1", End::Reached, 1000);
        assert_eq!((p.backfill["1"].walk.top[0].as_str(), p.checks.len(), p.last_check_ms), ("new", 0, Some(1000)));
        // a car with no session yet: nothing came, nothing to read again
        p.checks.insert("1".into(), Walk { first: Some(0), ..Walk::default() });
        p.checked("1", End::Unsure, 2000);
        assert_eq!(p.backfill["1"].walk.top[0].as_str(), "new");
        // cut off by errors, or the same page of new ones again: sessions may be left out between
        for end in [End::Refused, End::SamePage, End::Unsure] {
            p.backfill.insert("1".into(), known.clone());
            p.checks.insert("1".into(), walk("newer"));
            p.checked("1", end, 3000);
            assert!(p.backfill.is_empty() && p.newest_by.is_some(), "{end:?}");
        }
        // no page came at all: another way is looked for
        p.backfill.insert("1".into(), known);
        p.checks.insert("1".into(), Walk::new(Way::PageNumber));
        p.checked("1", End::Refused, 4000);
        assert!(p.backfill.is_empty() && p.newest_by.is_none());
    }
}
