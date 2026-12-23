//! Supercharger invoices on a virtual clock, against a fake Tesla with made-up sessions and made-up PDFs: off by
//! default, the whole history paged once, every PDF downloaded once, the daily check, a restart in the middle of the
//! backfill, the caps, pages numbered from 1, and a Tesla that ignores or refuses some ways of asking for a page.
//! Everything is made up.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{parked_data, vault};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tesla::invoices::{End, Found, Page, Way};
use tesla::stream::{StreamHandle, Streamer};
use tesla::{
    Account, AccountCar, AccountState, ApiError, AuthError, CarState, Credentials, FullVin, HttpError, Match, Poller,
    Secret, Store, Tesla, Tokens, Vehicle,
};

const T0: u64 = 1_800_000_000_000;
const DAY: u64 = 86_400_000;

/// How a way of asking for the history is answered.
#[derive(Default, Clone, Copy, PartialEq)]
enum Served {
    #[default]
    Refused,
    /// The page asked for.
    Pages,
    /// The first page, whatever its number.
    OnePage,
    /// Its host can't be reached.
    Down,
}

impl World {
    /// A page asked for another way than by `pageNo`.
    fn other(&self, way: Way, page: u32) -> Result<Page, ApiError> {
        let size = tesla::invoices::PAGE_SIZE as usize;
        let served = match way {
            Way::PageNumber => self.number,
            Way::OldestFirst => self.oldest,
            _ => self.graphql,
        };
        let at = match served {
            Served::Refused => return Err(ApiError::Tesla { status: 400 }),
            Served::Down => return Err(ApiError::Http(HttpError::Connect)),
            Served::Pages => (page as usize - 1) * size,
            Served::OnePage => 0,
        };
        let mut all = self.sessions.clone();
        if way == Way::OldestFirst && !self.order_ignored {
            all.reverse();
        }
        let total = all.len();
        let data: Vec<Value> = all.into_iter().skip(at).take(size).collect();
        if way != Way::Graphql {
            return Ok(self.get_page(data));
        }
        let told = if self.page_totals { data.len() } else { total };
        let history = json!({"data": data, "totalResults": told, "hasMoreData": at + size < total});
        Ok(tesla::invoices::page(&json!({"data": {"me": {"charging": {"historyV2": history}}}})).unwrap())
    }

    fn get_page(&self, data: Vec<Value>) -> Page {
        let mut v = json!({ "data": data });
        if self.says_25 {
            v["totalResults"] = json!(25);
            v["hasMoreData"] = json!(false);
        }
        tesla::invoices::page(&v).unwrap()
    }
}

#[derive(Default)]
struct World {
    /// The made-up history, newest first.
    sessions: Vec<Value>,
    /// Pages are numbered from this.
    first_page: u32,
    /// The most records Tesla gives on a page, however many are asked for (0: as many as asked).
    most: usize,
    /// Page 0 is the first page too, as page 1 is.
    zero_is_one: bool,
    /// Every page is the first one, whatever its number.
    one_page: bool,
    /// Page 0 is empty, though the first page is page 1.
    zero_is_empty: bool,
    /// The next so many requests of a page are answered with this status: (page, status, how many).
    failing: Vec<(u32, u16, u32)>,
    /// A second vehicle is on the account, whose history is refused each time, and how often it was asked for.
    refused_car: bool,
    refused_calls: u32,
    /// A page past the last is answered with this status (0: an empty page).
    past_end: u16,
    /// No page comes by `pageNo`.
    no_page_no: bool,
    /// How the other ways of asking are answered.
    number: Served,
    oldest: Served,
    graphql: Served,
    /// The order asked for does nothing: the newest first, always.
    order_ignored: bool,
    /// Every page but GraphQL's says there are 25 sessions in all and no more after it.
    says_25: bool,
    /// GraphQL's count of the sessions is that of the page.
    page_totals: bool,
    /// The second vehicle has sessions too: `pageNo` gives the newest page of the one asked for, whatever its number,
    /// GraphQL those of both.
    two_cars: bool,
    /// Every third request for a page fails.
    flaky: bool,
    /// Sessions of other cars are listed too: their PDFs are asked for with their VIN, or none.
    other_cars: bool,
    /// Every request for a page of the first vehicle, whatever the way.
    way_calls: Vec<(Way, u32)>,
    /// The pages asked for by `pageNo`.
    history_calls: Vec<u32>,
    pdf_calls: Vec<String>,
    /// Ids Tesla gives no PDF for.
    no_pdf: Vec<String>,
    /// Ids whose request breaks each time, and ids whose PDF is too large.
    broken: Vec<String>,
    too_large: Vec<String>,
    /// Ids answered with a 401 each time, and whether a new access token is given.
    refused: Vec<String>,
    renews: bool,
}

#[derive(Clone, Default)]
struct FakeTesla(Arc<Mutex<World>>);

fn record(n: usize) -> Value {
    let start = 1_700_000_000 + (1000 - n as i64) * 86_400;
    let t = |s: i64| {
        let d = s.div_euclid(86_400);
        let secs = s.rem_euclid(86_400);
        // days since the epoch to a civil date (made-up times, UTC)
        let z = d + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = yoe + era * 400 + i64::from(m <= 2);
        format!("{y:04}-{m:02}-{day:02}T{:02}:{:02}:{:02}Z", secs / 3600, secs / 60 % 60, secs % 60)
    };
    json!({
        "sessionId": 5_000_000 + n, "vin": common::VIN_A, "siteLocationName": format!("Made-up Supercharger {n}"),
        "chargeStartDateTime": t(start), "chargeStopDateTime": t(start + 1800), "countryCode": "US",
        "fees": [{"feeType": "CHARGING", "currencyCode": "USD", "rateBase": 0.4, "usageBase": 30, "totalDue": 12.0,
                  "netDue": 12.0, "uom": "kwh"}],
        "invoices": [{"fileName": format!("MADE-UP-{n}.pdf"), "contentId": format!("made-up-{n}")}],
    })
}

impl Tesla for FakeTesla {
    async fn products(&self, _access: &Secret) -> Result<Vec<Vehicle>, ApiError> {
        let mut list = vec![Vehicle {
            id: "1001".into(),
            vehicle_id: Some("501".into()),
            vin: Some(FullVin::new(common::VIN_A)),
            display_name: Some("Made-up three".into()),
            state: CarState::Asleep,
        }];
        let w = self.0.lock().unwrap();
        if w.refused_car || w.two_cars {
            list.push(Vehicle {
                id: "1000".into(),
                vehicle_id: None,
                vin: Some(FullVin::new(common::VIN_B)),
                display_name: Some("Made-up why".into()),
                state: CarState::Asleep,
            });
        }
        Ok(list)
    }

    async fn vehicle_data(&self, _access: &Secret, _id: &str, _location: bool) -> Result<Value, ApiError> {
        Ok(parked_data())
    }

    async fn refresh(&self, _refresh: &Secret) -> Result<Tokens, AuthError> {
        if !self.0.lock().unwrap().renews {
            return Err(AuthError::Refused);
        }
        Ok(Tokens { access: Secret::new("at-1"), refresh: None, expires_in_s: 300 * 86_400 })
    }

    async fn charging_history(&self, _access: &Secret, vin: &FullVin, way: Way, page: u32) -> Result<Page, ApiError> {
        let mut w = self.0.lock().unwrap();
        if w.refused_car && vin.expose() == common::VIN_B {
            w.refused_calls += 1;
            return Err(ApiError::Forbidden);
        }
        if w.two_cars {
            w.way_calls.push((way, page));
            if way != Way::PageNo {
                return w.other(way, page);
            }
            let own = w.sessions.iter().filter(|s| s["vin"] == vin.expose());
            return Ok(w.get_page(own.take(tesla::invoices::PAGE_SIZE as usize).cloned().collect()));
        }
        assert_eq!(vin.expose(), common::VIN_A);
        w.way_calls.push((way, page));
        if w.flaky && w.way_calls.len().is_multiple_of(3) {
            return Err(ApiError::Tesla { status: 500 });
        }
        if way != Way::PageNo {
            return w.other(way, page);
        }
        w.history_calls.push(page);
        if w.no_page_no {
            return Err(ApiError::Tesla { status: 400 });
        }
        if let Some(one) = w.failing.iter_mut().find(|x| x.0 == page && x.2 > 0) {
            one.2 -= 1;
            return Err(ApiError::Tesla { status: one.1 });
        }
        if page == 0 && w.zero_is_empty {
            return Ok(tesla::invoices::page(&json!({ "data": [] })).unwrap());
        }
        if page < w.first_page {
            return Err(ApiError::Tesla { status: 400 });
        }
        let size = match w.most {
            0 => tesla::invoices::PAGE_SIZE as usize,
            most => most.min(tesla::invoices::PAGE_SIZE as usize),
        };
        let nth = match page - w.first_page {
            _ if w.one_page => 0,
            n if w.zero_is_one => n.saturating_sub(1),
            n => n,
        };
        let at = nth as usize * size;
        if w.past_end != 0 && at >= w.sessions.len() {
            return Err(ApiError::Tesla { status: w.past_end });
        }
        let data: Vec<Value> = w.sessions.iter().skip(at).take(size).cloned().collect();
        Ok(w.get_page(data))
    }

    async fn invoice_pdf(&self, _access: &Secret, id: &str, vin: Option<&FullVin>) -> Result<Vec<u8>, ApiError> {
        let mut w = self.0.lock().unwrap();
        if !w.other_cars {
            assert_eq!(vin.map(FullVin::expose), Some(common::VIN_A));
        }
        w.pdf_calls.push(id.to_string());
        if w.no_pdf.iter().any(|x| x == id) {
            return Err(ApiError::NotFound);
        }
        if w.broken.iter().any(|x| x == id) {
            return Err(ApiError::Http(HttpError::Timeout));
        }
        if w.refused.iter().any(|x| x == id) {
            return Err(ApiError::Unauthorized);
        }
        if w.too_large.iter().any(|x| x == id) {
            return Err(ApiError::Http(HttpError::TooLarge));
        }
        Ok(format!("%PDF-1.4\n% made-up invoice {id}\n").into_bytes())
    }
}

#[derive(Default)]
struct Sink {
    sessions: Mutex<BTreeMap<String, Found>>,
    pdfs: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl tesla::Sink for Sink {
    fn new_car(&self, _car: &tesla::NewCar) -> Result<u32, tesla::SinkError> {
        Ok(1)
    }
    fn points(&self, _car: u32, _s: &[model::Sample], _f: &[tesla::ApiFact]) -> Result<(), tesla::SinkError> {
        Ok(())
    }
    fn meta(&self, _car: u32, _meta: &tesla::ApiMeta) -> Result<(), tesla::SinkError> {
        Ok(())
    }
    fn invoices(&self, found: &[Found]) -> Result<u64, tesla::SinkError> {
        let mut s = self.sessions.lock().unwrap();
        let mut n = 0;
        for f in found {
            n += u64::from(s.insert(f.key.clone(), f.clone()).is_none());
        }
        Ok(n)
    }
    fn invoice_known(&self, key: &str) -> bool {
        self.sessions.lock().unwrap().contains_key(key)
    }
    fn invoice_pdfs_wanted(&self, _account: &str) -> Vec<(String, String, Option<String>)> {
        let pdfs = self.pdfs.lock().unwrap();
        let mut v: Vec<&Found> = Vec::new();
        let s = self.sessions.lock().unwrap();
        v.extend(s.values().filter(|f| !pdfs.contains_key(&f.key) && f.session.invoice_id.is_some()));
        v.sort_by_key(|f| f.session.start_ms);
        v.iter().map(|f| (f.key.clone(), f.session.invoice_id.clone().unwrap(), f.vehicle.clone())).collect()
    }
    fn invoice_pdf(&self, key: &str, pdf: &[u8]) -> Result<bool, tesla::SinkError> {
        if !pdf.starts_with(b"%PDF-") {
            return Ok(false);
        }
        self.pdfs.lock().unwrap().insert(key.to_string(), pdf.to_vec());
        Ok(true)
    }
}

#[derive(Clone, Default)]
struct NoStreams;

impl Streamer for NoStreams {
    fn open(&self, _tag: &str, _access: &Secret) -> Option<StreamHandle> {
        None
    }
}

struct Rig {
    _t: tempfile::TempDir,
    store: Store,
    tesla: FakeTesla,
    sink: Arc<Sink>,
    cadence: tesla::Cadence,
    p: Poller<FakeTesla, Sink, NoStreams>,
    now: u64,
}

fn rig(sessions: usize, cadence: tesla::Cadence) -> Rig {
    rig_of(sessions, cadence, false)
}

/// `refused_car`: a vehicle whose history Tesla refuses comes first on the account.
fn rig_of(sessions: usize, cadence: tesla::Cadence, refused_car: bool) -> Rig {
    let (t, data, v) = vault();
    let store = Store::new(&data, v);
    let mut cars = vec![AccountCar {
        vehicle: "tv1".into(),
        tesla_id: "1001".into(),
        tesla_vehicle_id: Some("501".into()),
        vin_prefix: Some("5YJ3E1EA0PF".into()),
        vin_tag: None,
        model: Some('3'),
        year: Some(2023),
        display_name: Some("Made-up three".into()),
        matched: Some(Match::Car { car: 7 }),
    }];
    if refused_car {
        let other = AccountCar {
            vehicle: "tv2".into(),
            tesla_id: "1000".into(),
            tesla_vehicle_id: None,
            vin_prefix: None,
            matched: None,
            ..cars[0].clone()
        };
        cars.insert(0, other);
    }
    let account = Account {
        id: String::new(),
        label: "Test".into(),
        region: tesla::Region::Global,
        redirect: tesla::Redirect::App,
        added_ms: T0,
        version: 0,
        paused: false,
        location: tesla::Location::default(),
        state: AccountState::Ok,
        last_ok_ms: None,
        last_error: None,
        cars,
    };
    // a token that lasts the whole test: no refresh
    let creds = Credentials {
        refresh: Secret::new("rt-0"),
        access: Some(Secret::new("at-0")),
        access_expires_ms: T0 + 400 * DAY,
    };
    store.add(account, &creds).unwrap();
    let tesla = FakeTesla::default();
    {
        let mut w = tesla.0.lock().unwrap();
        w.sessions = (0..sessions).map(record).collect();
        w.refused_car = refused_car;
    }
    let sink = Arc::new(Sink::default());
    let p = Poller::new(store.clone(), "ta1", tesla.clone(), sink.clone(), NoStreams, cadence.clone()).unwrap();
    Rig { _t: t, store, tesla, sink, cadence, p, now: T0 }
}

impl Rig {
    async fn run(&mut self, for_ms: u64) {
        let end = self.now + for_ms;
        while self.now < end {
            let next = self.p.tick(self.now).await.expect("account still there");
            assert!(next > self.now);
            self.now = next.min(end);
        }
    }

    fn restart(&mut self) {
        self.p = Poller::new(
            self.store.clone(),
            "ta1",
            self.tesla.clone(),
            self.sink.clone(),
            NoStreams,
            self.cadence.clone(),
        )
        .unwrap();
    }

    /// [`Rig::run`], the server started again after each request for a page.
    async fn run_restarting(&mut self, for_ms: u64) {
        let end = self.now + for_ms;
        while self.now < end {
            let asked = self.asked().len();
            let next = self.p.tick(self.now).await.expect("account still there");
            self.now = next.min(end);
            if self.asked().len() > asked {
                self.restart();
            }
        }
    }

    fn kept(&self) -> usize {
        self.sink.sessions.lock().unwrap().len()
    }

    fn progress(&self) -> tesla::invoices::Progress {
        self.store.invoice_progress("ta1").unwrap()
    }

    /// How the history of the first vehicle is said to have ended.
    fn end(&self) -> Option<End> {
        self.progress().end(&["1001".into()])
    }

    fn asked(&self) -> Vec<(Way, u32)> {
        self.tesla.0.lock().unwrap().way_calls.clone()
    }

    fn history(&self) -> Vec<u32> {
        self.tesla.0.lock().unwrap().history_calls.clone()
    }
}

/// Invoices on; the car's list (it sleeps all along) looked at every half hour, to keep the test short.
fn on() -> tesla::Cadence {
    tesla::Cadence { invoices: true, list_ms: 30 * 60_000, ..tesla::Cadence::default() }
}

#[tokio::test]
async fn nothing_is_asked_until_invoices_are_turned_on() {
    let mut r = rig(10, tesla::Cadence { list_ms: 30 * 60_000, ..tesla::Cadence::default() });
    r.run(2 * DAY).await;
    assert!(r.history().is_empty());
    assert!(r.tesla.0.lock().unwrap().pdf_calls.is_empty());
}

#[tokio::test]
async fn the_whole_history_is_paged_once_and_every_pdf_kept_once() {
    let mut r = rig(120, on());
    r.run(60 * 60_000).await;
    // 120 sessions: pages 0 to 3 (full), 4 (short) and 5 (empty: the end)
    assert_eq!(r.history(), vec![0, 1, 2, 3, 4, 5]);
    assert_eq!(r.sink.sessions.lock().unwrap().len(), 120);
    assert_eq!(r.sink.pdfs.lock().unwrap().len(), 120);
    let calls = r.tesla.0.lock().unwrap().pdf_calls.len();
    assert_eq!(calls, 120, "each PDF once");
    let p = r.store.invoice_progress("ta1").unwrap();
    assert!(p.backfill["1001"].done);
    assert_eq!(p.backfill_word(&["1001".into()]), "done");
    // no VIN is kept with the account
    assert!(!format!("{p:?}").contains(&common::VIN_A[9..]));
    // a day later: the first page again, one new session on it before those known: no further
    r.tesla.0.lock().unwrap().sessions.insert(0, record(999));
    r.run(DAY + 60 * 60_000).await;
    assert_eq!(r.history(), vec![0, 1, 2, 3, 4, 5, 0]);
    assert_eq!(r.sink.sessions.lock().unwrap().len(), 121);
    assert_eq!(r.sink.pdfs.lock().unwrap().len(), 121);
}

#[tokio::test]
async fn a_restart_goes_on_where_the_backfill_was() {
    let mut r = rig(120, on());
    // the first list, then one page
    let mut steps = 0;
    while r.history().len() < 2 {
        let next = r.p.tick(r.now).await.unwrap();
        r.now = next;
        steps += 1;
        assert!(steps < 100);
    }
    assert_eq!(r.history(), vec![0, 1]);
    r.restart();
    r.run(60 * 60_000).await;
    assert_eq!(r.history(), vec![0, 1, 2, 3, 4, 5], "page 0 and 1 not asked again");
    assert_eq!(r.sink.sessions.lock().unwrap().len(), 120);
}

#[tokio::test]
async fn invoices_have_no_daily_cap_of_their_own() {
    // 120 sessions: every page and every PDF on the first day, one request at a time
    let mut r = rig(120, on());
    r.run(DAY - (T0 % DAY) - 1).await;
    assert_eq!(r.sink.sessions.lock().unwrap().len(), 120);
    assert_eq!(r.sink.pdfs.lock().unwrap().len(), 120);
    let asked = r.history().len() + r.tesla.0.lock().unwrap().pdf_calls.len();
    assert!(asked > 120, "{asked}");
}

#[tokio::test]
async fn pages_numbered_from_one_are_found_and_a_missing_pdf_is_not_asked_forever() {
    let mut r = rig(60, on());
    {
        let mut w = r.tesla.0.lock().unwrap();
        w.first_page = 1;
        w.no_pdf = vec!["made-up-3".into()];
    }
    r.run(60 * 60_000).await;
    assert_eq!(r.history(), vec![0, 1, 2, 3, 4]);
    assert_eq!(r.sink.sessions.lock().unwrap().len(), 60);
    assert_eq!(r.sink.pdfs.lock().unwrap().len(), 59);
    r.run(10 * DAY).await;
    assert_eq!(tries(&r, "made-up-3"), tesla::invoices::PDF_TRIES);
    // Tesla has it a month later: it comes by itself
    r.tesla.0.lock().unwrap().no_pdf.clear();
    r.run(30 * DAY).await;
    assert_eq!(tries(&r, "made-up-3"), tesla::invoices::PDF_TRIES + 1);
    assert_eq!(r.sink.pdfs.lock().unwrap().len(), 60);
}

fn tries(r: &Rig, id: &str) -> u32 {
    r.tesla.0.lock().unwrap().pdf_calls.iter().filter(|c| *c == id).count() as u32
}

/// A PDF an older server gave up for good is asked for again after the update.
#[tokio::test]
async fn a_pdf_given_up_by_an_older_server_is_asked_for_again() {
    let mut r = rig(3, on());
    r.tesla.0.lock().unwrap().no_pdf = vec!["made-up-1".into()];
    r.run(60 * 60_000).await;
    let mut p = r.store.invoice_progress("ta1").unwrap();
    let key = p.pdf_failed.keys().next().unwrap().clone();
    p.pdf_failed.insert(key, (u64::MAX, tesla::invoices::PDF_TRIES));
    r.store.set_invoice_progress("ta1", &p).unwrap();
    r.tesla.0.lock().unwrap().no_pdf.clear();
    r.restart();
    r.run(60 * 60_000).await;
    assert_eq!(r.sink.pdfs.lock().unwrap().len(), 3);
}

/// The oldest PDF's request breaks each time, and another is too large: the others all come.
#[tokio::test]
async fn one_pdf_that_fails_holds_up_no_other() {
    let mut r = rig(12, on());
    {
        let mut w = r.tesla.0.lock().unwrap();
        w.broken = vec!["made-up-11".into()];
        w.too_large = vec!["made-up-10".into()];
    }
    r.run(2 * DAY).await;
    assert_eq!(r.sink.pdfs.lock().unwrap().len(), 10);
    assert!(tries(&r, "made-up-10") <= 3, "a PDF that is too large is tried once a day");
    let p = r.store.invoice_progress("ta1").unwrap();
    assert!(p.pdf_failed.values().any(|(_, n)| *n == 0), "a broken connection is no try of the PDF: {p:?}");
}

/// Tesla answers 401 for the oldest PDF alone, also with a new access token: the others all come.
#[tokio::test]
async fn a_pdf_refused_with_a_401_holds_up_no_other() {
    let mut r = rig(12, on());
    {
        let mut w = r.tesla.0.lock().unwrap();
        w.refused = vec!["made-up-11".into()];
        w.renews = true;
    }
    r.run(2 * DAY).await;
    assert_eq!(r.sink.pdfs.lock().unwrap().len(), 11);
}

/// Page 0 refused once in passing: the newest page is not left out for good.
#[tokio::test]
async fn a_page_refused_in_passing_is_read_at_the_next_check() {
    let mut r = rig(60, on());
    r.tesla.0.lock().unwrap().failing = vec![(0, 400, 1)];
    r.run(60 * 60_000).await;
    assert_eq!(r.history(), vec![0, 1, 2, 3]);
    assert_eq!(r.sink.sessions.lock().unwrap().len(), 35);
    r.run(DAY + 60 * 60_000).await;
    assert_eq!(r.sink.sessions.lock().unwrap().len(), 60);
    assert_eq!(r.history(), vec![0, 1, 2, 3, 0, 1]);
}

/// A page in the middle of the history fails once: it is asked for again, and the history read to its end. The PDFs
/// known by then do not wait for it.
#[tokio::test]
async fn a_passing_error_does_not_end_the_history() {
    for status in [400, 404, 500] {
        let mut r = rig(120, on());
        r.tesla.0.lock().unwrap().failing = vec![(2, status, 1)];
        r.run(20 * 60_000).await;
        assert_eq!(r.history(), vec![0, 1, 2], "{status}");
        assert_eq!(r.sink.pdfs.lock().unwrap().len(), 50, "{status}");
        r.run(60 * 60_000).await;
        assert_eq!(r.history(), vec![0, 1, 2, 2, 3, 4, 5], "{status}");
        assert_eq!(r.sink.sessions.lock().unwrap().len(), 120, "{status}");
        let p = r.store.invoice_progress("ta1").unwrap();
        assert!(p.backfill["1001"].done && !p.backfill["1001"].ended_by_error && p.last_error.is_none(), "{p:?}");
    }
}

/// A page fails for hours, and no other way of asking works: the history ends there for now, and is read on from it a
/// day later.
#[tokio::test]
async fn a_history_ended_by_errors_goes_on_when_the_page_comes() {
    let mut r = rig(120, on());
    r.tesla.0.lock().unwrap().failing = vec![(2, 503, tesla::invoices::END_TRIES)];
    r.run(20 * 60 * 60_000).await;
    let b = r.store.invoice_progress("ta1").unwrap().backfill["1001"].clone();
    assert!(b.done && b.ended_by_error && b.end == Some(End::Refused), "{b:?}");
    assert_eq!(r.sink.sessions.lock().unwrap().len(), 50);
    // (a restart in between keeps it)
    r.restart();
    r.run(DAY).await;
    assert_eq!(r.sink.sessions.lock().unwrap().len(), 120);
    assert_eq!(r.sink.pdfs.lock().unwrap().len(), 120);
    let b = r.store.invoice_progress("ta1").unwrap().backfill["1001"].clone();
    assert!(b.done && !b.ended_by_error && b.end == Some(End::Reached), "{b:?}");
}

/// Tesla refuses the history of the account's first vehicle: the other's comes all the same, with its PDFs and its
/// daily checks, and the status goes on saying what is wrong.
#[tokio::test]
async fn a_refused_history_holds_up_no_other_vehicle() {
    let mut r = rig_of(60, on(), true);
    r.run(20 * 60_000).await;
    assert_eq!(r.sink.sessions.lock().unwrap().len(), 60);
    assert_eq!(r.sink.pdfs.lock().unwrap().len(), 60);
    r.tesla.0.lock().unwrap().sessions.insert(0, record(999));
    r.run(DAY).await;
    assert_eq!(r.sink.sessions.lock().unwrap().len(), 61);
    assert_eq!(r.sink.pdfs.lock().unwrap().len(), 61);
    let p = r.store.invoice_progress("ta1").unwrap();
    assert!(p.backfill["1001"].done && !p.backfill["1000"].done);
    assert_eq!((p.end(&["1001".into()]), p.end(&["1000".into()])), (Some(End::Reached), Some(End::Refused)));
    assert_eq!(p.last_error.map(|e| e.code).as_deref(), Some("forbidden"));
    let asked = r.tesla.0.lock().unwrap().refused_calls;
    assert_eq!(asked, 4 * tesla::invoices::END_TRIES, "each way asked again, each time later");
}

/// Puts `n` new sessions before the others.
fn add_new(r: &Rig, n: usize) {
    r.tesla.0.lock().unwrap().sessions.splice(0..0, (0..n).map(|i| record(2000 + i)));
}

/// New sessions on more pages than one, between checks: all are read, also where page 0 and page 1 are both the first
/// page, where Tesla gives few on a page, and where a page fails in passing or for hours.
#[tokio::test]
async fn a_daily_check_leaves_no_new_session_behind() {
    let cases: [(&str, usize, u64, Change); 5] = [
        ("the first page twice", 40, 1, |w| w.zero_is_one = true),
        ("many short pages", 150, 1, |w| w.most = 10),
        ("refused once", 60, 1, |w| w.failing = vec![(1, 400, 1)]),
        ("failing once", 60, 1, |w| w.failing = vec![(1, 500, 1)]),
        ("failing for days", 60, 4, |w| w.failing = vec![(1, 500, 5)]),
    ];
    for (what, new, days, change) in cases {
        let mut r = rig(60, on());
        // (how Tesla numbers its pages holds from the start, an error comes later)
        let mut w = World::default();
        change(&mut w);
        {
            let mut now = r.tesla.0.lock().unwrap();
            (now.zero_is_one, now.most) = (w.zero_is_one, w.most);
        }
        r.run(60 * 60_000).await;
        assert_eq!(r.sink.sessions.lock().unwrap().len(), 60, "{what}");
        r.tesla.0.lock().unwrap().failing = w.failing;
        add_new(&r, new);
        r.run(days * DAY + 60 * 60_000).await;
        assert_eq!(r.sink.sessions.lock().unwrap().len(), 60 + new, "{what}");
        let p = r.store.invoice_progress("ta1").unwrap();
        assert!(p.checks.is_empty() && p.last_error.is_none(), "{what}: {p:?}");
        // and then a page a day again
        let asked = r.history().len();
        r.run(2 * DAY).await;
        assert!(r.history().len() <= asked + 4, "{what}: {:?}", r.history());
    }
}

/// The server stops after it kept a check's first page and before it saved how far it was: the pages after are read.
#[tokio::test]
async fn a_check_cut_off_by_a_stop_is_read_again() {
    let mut r = rig(60, on());
    r.run(60 * 60_000).await;
    add_new(&r, 40);
    let before = r.store.invoice_progress("ta1").unwrap();
    let asked = r.history().len();
    let mut steps = 0;
    while r.history().len() == asked {
        r.now = r.p.tick(r.now).await.unwrap();
        steps += 1;
        assert!(steps < 1000);
    }
    assert_eq!(r.sink.sessions.lock().unwrap().len(), 85);
    r.store.set_invoice_progress("ta1", &before).unwrap();
    r.restart();
    r.run(60 * 60_000).await;
    assert_eq!(r.sink.sessions.lock().unwrap().len(), 100);
}

/// Page 0 is empty where pages count from 1: page 1 is asked for once.
#[tokio::test]
async fn an_empty_page_0_is_not_the_end_of_the_history() {
    for sessions in [0, 60] {
        let mut r = rig(sessions, on());
        {
            let mut w = r.tesla.0.lock().unwrap();
            (w.zero_is_empty, w.first_page) = (true, 1);
        }
        r.run(60 * 60_000).await;
        assert_eq!(r.sink.sessions.lock().unwrap().len(), sessions);
        assert_eq!(r.history(), if sessions == 0 { vec![0, 1] } else { vec![0, 1, 2, 3, 4] });
        // new ones come at the daily check
        add_new(&r, 30);
        r.run(2 * DAY).await;
        assert_eq!(r.sink.sessions.lock().unwrap().len(), sessions + 30);
    }
}

/// The server's clock ran a year ahead, then is put right (while it runs, and while it is stopped): the daily check
/// goes on.
#[tokio::test]
async fn a_clock_set_back_does_not_stop_the_daily_check() {
    for stopped in [false, true] {
        let mut r = rig(3, on());
        r.run(60 * 60_000).await;
        r.now += 300 * DAY;
        r.run(2 * DAY).await;
        let n = r.history().len();
        assert!(n > 1);
        r.now -= 300 * DAY;
        if stopped {
            r.restart();
        }
        r.run(2 * DAY + 60 * 60_000).await;
        assert!(r.history().len() >= n + 2, "no check after the clock went back (stopped: {stopped})");
    }
}

/// Tesla gives fewer records on a page than asked for, on every page: the older sessions are read all the same.
#[tokio::test]
async fn short_pages_do_not_end_the_history() {
    let mut r = rig(41, on());
    r.tesla.0.lock().unwrap().most = 10;
    r.run(60 * 60_000).await;
    assert_eq!(r.sink.sessions.lock().unwrap().len(), 41);
    assert_eq!(r.history(), vec![0, 1, 2, 3, 4, 5]);
    assert!(r.store.invoice_progress("ta1").unwrap().backfill["1001"].done);
}

/// Page 0 and page 1 are both the first page: the pages after them are read.
#[tokio::test]
async fn a_first_page_given_twice_does_not_end_the_history() {
    let mut r = rig(60, on());
    r.tesla.0.lock().unwrap().zero_is_one = true;
    r.run(60 * 60_000).await;
    assert_eq!(r.sink.sessions.lock().unwrap().len(), 60);
    assert_eq!(r.history(), vec![0, 1, 2, 3, 4]);
}

type Change = fn(&mut World);

/// What a made-up Tesla does, how many sessions it holds and how many of them are read, how the history is said to
/// have ended, and the way that is remembered to reach the oldest one.
type Case = (&'static str, Change, usize, usize, End, Option<Way>);

const TESLAS: [Case; 13] = [
    ("nothing out of the way", |_| {}, 120, 120, End::Reached, Some(Way::PageNo)),
    (
        "pageNo ignored, pageNumber honoured",
        |w| (w.one_page, w.number) = (true, Served::Pages),
        120,
        120,
        End::Reached,
        Some(Way::PageNumber),
    ),
    (
        "only the order honoured",
        |w| (w.one_page, w.number, w.oldest) = (true, Served::OnePage, Served::OnePage),
        40,
        40,
        End::Reached,
        Some(Way::OldestFirst),
    ),
    (
        "only the order honoured, and some between the newest and the oldest",
        |w| (w.one_page, w.number, w.oldest) = (true, Served::OnePage, Served::OnePage),
        60,
        50,
        End::SamePage,
        None,
    ),
    (
        "the same, and GraphQL answers",
        |w| {
            (w.one_page, w.number, w.oldest) = (true, Served::OnePage, Served::OnePage);
            w.graphql = Served::Pages;
        },
        60,
        60,
        End::Reached,
        Some(Way::Graphql),
    ),
    (
        "only GraphQL answers",
        |w| (w.no_page_no, w.graphql) = (true, Served::Pages),
        60,
        60,
        End::Reached,
        Some(Way::Graphql),
    ),
    (
        "everything ignored",
        |w| {
            (w.one_page, w.number, w.oldest) = (true, Served::OnePage, Served::OnePage);
            (w.order_ignored, w.graphql) = (true, Served::OnePage);
        },
        60,
        25,
        End::SamePage,
        None,
    ),
    ("GraphQL's host can't be reached", |w| (w.one_page, w.graphql) = (true, Served::Down), 60, 25, End::Refused, None),
    (
        "GraphQL counts the sessions of the page only",
        |w| (w.one_page, w.graphql, w.page_totals) = (true, Served::Pages, true),
        60,
        60,
        End::Reached,
        Some(Way::Graphql),
    ),
    ("fewer than a page in all", |_| {}, 10, 10, End::Reached, Some(Way::PageNo)),
    ("one full page in all", |w| w.graphql = Served::Pages, 25, 25, End::Reached, Some(Way::Graphql)),
    ("one full page in all, and nothing that says so", |_| {}, 25, 25, End::Unsure, None),
    (
        "said to be 25 in all, and more",
        |w| (w.one_page, w.says_25, w.graphql) = (true, true, Served::Pages),
        60,
        60,
        End::Reached,
        Some(Way::Graphql),
    ),
];

/// Whatever Tesla ignores or refuses, also where every third request fails: every session it can be made to give is
/// read once, with its PDF, and how it ended is told. A new session then comes at the daily check, at no more than a
/// request or two.
#[tokio::test]
async fn every_session_tesla_gives_is_read() {
    for (what, change, held, read, end, way) in TESLAS {
        for flaky in [false, true] {
            let what = format!("{what} (flaky: {flaky})");
            let mut r = rig(held, on());
            {
                let mut w = r.tesla.0.lock().unwrap();
                change(&mut w);
                w.flaky = flaky;
            }
            r.run(2 * DAY).await;
            assert_eq!((r.kept(), r.end()), (read, Some(end)), "{what}: {:?}", r.asked());
            assert_eq!(r.sink.pdfs.lock().unwrap().len(), read, "{what}");
            let p = r.progress();
            assert_eq!(p.way, way, "{what}");
            assert!(p.backfill["1001"].done && p.last_error.is_none(), "{what}: {p:?}");
            assert!(!format!("{p:?}").contains(&common::VIN_A[9..]), "{what}: no VIN is kept");
            r.tesla.0.lock().unwrap().flaky = false;
            r.tesla.0.lock().unwrap().sessions.insert(0, record(999));
            let asked = r.asked().len();
            r.run(DAY).await;
            assert_eq!(r.kept(), read + 1, "{what}");
            let more = &r.asked()[asked..];
            assert!((1..=2).contains(&more.len()), "{what}: {more:?}");
        }
    }
}

/// The server started again after every request for a page: the same requests, none of them twice.
#[tokio::test]
async fn a_restart_goes_on_with_the_way_and_the_page_it_was_at() {
    for (what, change, held, read, end, _) in TESLAS {
        let mut steady = rig(held, on());
        change(&mut steady.tesla.0.lock().unwrap());
        steady.run(20 * 60 * 60_000).await;
        let mut r = rig(held, on());
        change(&mut r.tesla.0.lock().unwrap());
        r.run_restarting(20 * 60 * 60_000).await;
        assert_eq!(r.asked(), steady.asked(), "{what}");
        assert_eq!((r.kept(), r.end()), (read, Some(end)), "{what}");
    }
}

/// The owner's case: an older server took the same page again for the end. After the update the history is read again
/// by itself, once.
#[tokio::test]
async fn a_history_an_older_server_ended_at_the_same_page_is_read_on_after_the_update() {
    let mut r = rig(60, on());
    {
        let mut w = r.tesla.0.lock().unwrap();
        (w.one_page, w.graphql) = (true, Served::Pages);
    }
    let old = json!({"backfill": {"1001": {"next_page": 3, "first": 0, "top": ["tesla-5000000"], "done": true,
        "found": 25, "car": 7, "read_as": 3}}, "last_check_ms": T0, "next_check_ms": T0 + DAY});
    r.store.set_invoice_progress("ta1", &serde_json::from_value(old).unwrap()).unwrap();
    r.restart();
    r.run(DAY).await;
    assert_eq!((r.kept(), r.end()), (60, Some(End::Reached)));
    let graphql = |r: &Rig| r.asked().iter().filter(|a| a.0 == Way::Graphql).count();
    let asked = graphql(&r);
    r.restart();
    r.run(3 * DAY).await;
    assert_eq!(graphql(&r), asked, "read again once only");
}

/// More new sessions than a page holds came since the last check, and Tesla gives only the newest page: the history is
/// read again, the way that reached its end first.
#[tokio::test]
async fn new_sessions_a_check_cannot_reach_are_read_all_the_same() {
    let mut r = rig(60, on());
    {
        let mut w = r.tesla.0.lock().unwrap();
        (w.one_page, w.graphql) = (true, Served::Pages);
    }
    r.run(20 * 60 * 60_000).await;
    assert_eq!(r.kept(), 60);
    add_new(&r, 30);
    let asked = r.asked().len();
    r.run(DAY).await;
    assert_eq!((r.kept(), r.end()), (90, Some(End::Reached)));
    let ways: Vec<Way> = r.asked()[asked..].iter().map(|a| a.0).collect();
    assert_eq!(ways[..4], [Way::PageNo, Way::PageNo, Way::PageNo, Way::Graphql]);
}

/// The history lists other cars' sessions too: each goes to the car its VIN says, one of a car not known here to none,
/// and never to the car asked for.
#[tokio::test]
async fn another_cars_session_never_goes_to_the_car_asked_for() {
    let mut r = rig_of(60, on(), true);
    {
        let mut w = r.tesla.0.lock().unwrap();
        (w.one_page, w.graphql, w.other_cars) = (true, Served::Pages, true);
        // (the first page comes by both ways, the others by GraphQL only)
        w.sessions[3]["vin"] = json!(common::VIN_B);
        w.sessions[4]["vin"] = json!("LRW3E7EK0PF000003");
        w.sessions[40]["vin"] = json!(common::VIN_B);
        w.sessions[41]["vin"] = json!("LRW3E7EK0PF000003");
        for n in [5, 42] {
            w.sessions[n].as_object_mut().unwrap().remove("vin");
        }
    }
    r.run(DAY).await;
    assert_eq!(r.kept(), 60);
    let whose = |n: usize| {
        let s = r.sink.sessions.lock().unwrap();
        let f = &s[&format!("tesla-{}", 5_000_000 + n)];
        (f.vehicle.clone(), f.car)
    };
    let (asked, other) = ((Some("tv1".to_string()), Some(7)), (Some("tv2".to_string()), None));
    assert_eq!((whose(0), whose(59)), (asked.clone(), asked.clone()));
    assert_eq!((whose(3), whose(40)), (other.clone(), other));
    assert_eq!((whose(4), whose(41)), ((None, None), (None, None)));
    // one that names no VIN: the car's that was asked for by its VIN, not where every car's are listed
    assert_eq!((whose(5), whose(42)), (asked, (None, None)));
}

/// GraphQL's host is out of reach while the history is read, and no other way gives the older sessions: it is asked
/// again once a day. They come when it is back; a plain no ends that.
#[tokio::test]
async fn a_way_out_of_reach_is_asked_again_until_it_answers() {
    for (then, kept, end) in [(Served::Pages, 60, End::Reached), (Served::Refused, 25, End::SamePage)] {
        let mut r = rig(60, on());
        {
            let mut w = r.tesla.0.lock().unwrap();
            (w.one_page, w.graphql) = (true, Served::Down);
        }
        let graphql = |r: &Rig| r.asked().iter().filter(|a| a.0 == Way::Graphql).count();
        r.run(DAY).await;
        let b = r.progress().backfill["1001"].clone();
        assert_eq!((r.kept(), b.done, b.ended_by_error, b.end), (25, true, true, Some(End::Refused)));
        let asked = graphql(&r);
        r.run(3 * DAY).await;
        assert!((2..=4).contains(&(graphql(&r) - asked)), "once a day: {:?}", r.asked());
        r.restart();
        r.tesla.0.lock().unwrap().graphql = then;
        r.run(DAY + 60 * 60_000).await;
        assert_eq!((r.kept(), r.end()), (kept, Some(end)));
        let asked = graphql(&r);
        r.run(3 * DAY).await;
        assert_eq!(graphql(&r), asked, "nothing more to ask for");
    }
}

/// A second car is matched after the first one's history was read by GraphQL, which lists both cars' sessions, the
/// first one's before all of the second's: its history is read once, and its checks stay as cheap as the other's.
/// While it is left out nothing of it is kept.
#[tokio::test]
async fn a_car_matched_later_is_read_once_and_nothing_of_one_left_out_is_kept() {
    let mut r = rig_of(60, on(), true);
    let matched = |r: &Rig, m: Match| {
        let second = |a: &mut Account| a.cars.iter_mut().find(|c| c.tesla_id == "1000").unwrap().matched = Some(m);
        r.store.update("ta1", None, |a, _| second(a)).unwrap();
    };
    matched(&r, Match::LeaveOut);
    r.restart();
    {
        let mut w = r.tesla.0.lock().unwrap();
        (w.refused_car, w.two_cars, w.graphql, w.other_cars) = (false, true, Served::Pages, true);
        w.sessions.iter_mut().skip(30).for_each(|s| s["vin"] = json!(common::VIN_B));
    }
    r.run(DAY).await;
    assert_eq!((r.kept(), r.end(), r.progress().way), (30, Some(End::Reached), Some(Way::Graphql)));
    assert_eq!(r.tesla.0.lock().unwrap().pdf_calls.len(), 30);
    matched(&r, Match::Car { car: 8 });
    r.restart();
    r.run(DAY).await;
    let cars = ["1000".to_string(), "1001".to_string()];
    assert_eq!((r.kept(), r.progress().end(&cars)), (60, Some(End::Reached)));
    let of = |car: u32| r.sink.sessions.lock().unwrap().values().filter(|f| f.car == Some(car)).count();
    assert_eq!((of(7), of(8)), (30, 30));
    let asked = r.asked().len();
    r.run(3 * DAY).await;
    let more = &r.asked()[asked..];
    assert!((4..=8).contains(&more.len()), "a page a day for each car: {more:?}");
    assert_eq!(r.progress().end(&cars), Some(End::Reached));
}

/// A car sold since is not on Tesla's list any more: its sessions, listed with the other car's, stay its own.
#[tokio::test]
async fn a_session_of_a_car_that_left_the_account_stays_its_own() {
    let mut r = rig_of(60, on(), true);
    let tag = r.store.vin_tag(&FullVin::new(common::VIN_B));
    let sold = |a: &mut Account| {
        let c = a.cars.iter_mut().find(|c| c.tesla_id == "1000").unwrap();
        (c.vin_tag, c.matched) = (Some(tag), Some(Match::Car { car: 8 }));
    };
    r.store.update("ta1", None, |a, _| sold(a)).unwrap();
    r.restart();
    {
        let mut w = r.tesla.0.lock().unwrap();
        (w.refused_car, w.one_page, w.graphql, w.other_cars) = (false, true, Served::Pages, true);
        for n in [3, 40] {
            w.sessions[n]["vin"] = json!(common::VIN_B);
        }
    }
    r.run(DAY).await;
    assert_eq!((r.kept(), r.end()), (60, Some(End::Reached)));
    let s = r.sink.sessions.lock().unwrap();
    for n in [3, 40] {
        let f = &s[&format!("tesla-{}", 5_000_000 + n)];
        assert_eq!((f.vehicle.as_deref(), f.car), (Some("tv2"), Some(8)));
    }
}

/// Tesla refuses every way: said so, asked again once a day and no more, and read when it answers.
#[tokio::test]
async fn a_history_refused_every_way_is_told_and_read_once_it_opens() {
    let mut r = rig(60, on());
    r.tesla.0.lock().unwrap().no_page_no = true;
    r.run(DAY).await;
    let p = r.progress();
    assert_eq!((r.kept(), r.end(), p.backfill["1001"].done), (0, Some(End::Refused), false));
    assert_eq!(p.last_error.map(|e| e.code).as_deref(), Some("tesla_error"));
    let asked = r.asked().len();
    r.run(10 * DAY).await;
    let more = r.asked().len() - asked;
    assert!((40..=55).contains(&more), "each way once a day: {more}");
    r.tesla.0.lock().unwrap().no_page_no = false;
    r.run(DAY + 60 * 60_000).await;
    assert_eq!((r.kept(), r.end()), (60, Some(End::Reached)));
    assert!(r.progress().last_error.is_none());
}

/// Tesla closes the way the checks ask: another that gives the new sessions is found.
#[tokio::test]
async fn a_check_whose_way_is_closed_finds_another() {
    let mut r = rig(60, on());
    r.tesla.0.lock().unwrap().number = Served::Pages;
    r.run(60 * 60_000).await;
    assert_eq!((r.kept(), r.progress().newest_by), (60, Some(Way::PageNo)));
    r.tesla.0.lock().unwrap().no_page_no = true;
    add_new(&r, 3);
    r.run(2 * DAY).await;
    assert_eq!((r.kept(), r.end()), (63, Some(End::Reached)));
    assert_eq!((r.progress().newest_by, r.progress().way), (Some(Way::PageNumber), Some(Way::PageNumber)));
}

/// A page past the last is refused, or fails each time, instead of being empty, and no other way of asking works: the
/// history is done, no error stays, and the PDFs come.
#[tokio::test]
async fn a_page_past_the_end_that_fails_is_the_end() {
    for status in [400, 500] {
        let mut r = rig(50, on());
        r.tesla.0.lock().unwrap().past_end = status;
        r.run(DAY).await;
        assert_eq!(r.sink.sessions.lock().unwrap().len(), 50, "{status}");
        assert_eq!(r.sink.pdfs.lock().unwrap().len(), 50, "{status}");
        let p = r.store.invoice_progress("ta1").unwrap();
        assert!(p.backfill["1001"].done && p.last_error.is_none(), "{status}: {p:?}");
        // not a sure end: that page is asked for again, once a day (and the first one, for new sessions)
        assert!(p.backfill["1001"].ended_by_error, "{status}: {p:?}");
        assert_eq!(r.history(), vec![0, 1, 2, 2, 2, 2], "{status}");
        r.run(3 * DAY).await;
        let asked = r.history().len();
        assert!((9..=14).contains(&asked), "{status}: {:?}", r.history());
        assert!(r.store.invoice_progress("ta1").unwrap().last_error.is_none(), "{status}");
        add_new(&r, 30);
        r.run(2 * DAY).await;
        assert_eq!(r.sink.sessions.lock().unwrap().len(), 80, "{status}");
    }
}

/// A server that stopped at a short page (an older version): after the update the whole history is read, once.
#[tokio::test]
async fn a_history_an_older_server_cut_short_is_read_again_once() {
    let mut r = rig(41, on());
    r.run(60 * 60_000).await;
    let mut p = r.store.invoice_progress("ta1").unwrap();
    let b = p.backfill.get_mut("1001").unwrap();
    (b.read_as, b.walk.next_page) = (2, 1);
    r.store.set_invoice_progress("ta1", &p).unwrap();
    let older: Vec<String> = r.sink.sessions.lock().unwrap().keys().skip(25).cloned().collect();
    for k in &older {
        r.sink.sessions.lock().unwrap().remove(k);
    }
    r.tesla.0.lock().unwrap().history_calls.clear();
    r.restart();
    r.run(60 * 60_000).await;
    assert_eq!(r.sink.sessions.lock().unwrap().len(), 41);
    assert_eq!(r.history(), vec![0, 1, 2]);
    r.restart();
    r.run(60 * 60_000).await;
    assert_eq!(r.history(), vec![0, 1, 2], "read again once only");
}
