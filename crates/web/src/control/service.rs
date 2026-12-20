//! The command service (docs/car-control.md, D, G and J.5): every command that leaves this server goes through here,
//! and everything a car's Sentry USB (the Pi) sends back comes in here.
//!
//! **For the other parts of car control:**
//!
//! - **[`issue`] sends a verb**, for a person ([`By::Person`]) or a schedule of Sentry Mate's own ([`By::Schedule`]):
//!   the whole of G.2 from the `Idempotency-Key` on, whatever was checked before. The schedules' route calls it with
//!   [`Route::Schedules`] and its own checks as [`Ask::gates`] (run right before signing, between `not_in_park` and
//!   `busy`). [`seen`] is G.2 step 2 alone, for a route that has checks of its own before that.
//! - **[`Onward`] is fed what came of the Pi**, each once it is verified here: a `sched` message, each status, and each
//!   change of a command of the schedules' route. One is registered with [`Service::set_onward`] before the broker
//!   starts; it is called in order, holding no lock of this module. [`rows`] reads the commands kept, and
//!   [`edit_seen`] says what the Pi's list shows of an edit (H.3).
//! - [`system`] sends a command of Sentry Mate's own or an admin's (`rotate-key`), and [`finished`] waits for its end.
//! - [`rights_changed`] is called after every change of the settings, of the pairings and of an account's role or cars:
//!   what may not run any more is cancelled.
//!
//! **How it is kept safe:**
//!
//! - A number is on disk before it is used, the row before the message goes out, and a message goes out once: nothing
//!   in here sends a command again. One with no final in time ([`grace_ms`]) is `unknown`, also when the server was
//!   restarted meanwhile, and stays so unless the Pi's own final still comes.
//! - The Pi does one command at a time: the next waits here ([`Waiting`]) until the final of the one before it came
//!   ([`St::running`]), is looked at again before it goes, and is never sent later than [`WAIT_MS`] after its press, nor
//!   after a restart. A lock or a stop goes before the others. One the Pi answers `busy` was not looked at any further
//!   there: it waits again, as the first, and goes out under a new id ([`St::busy`]).
//! - One lock ([`St`]) orders everything: whether a command may go is looked at again under it, right before it is
//!   signed, and a switch turned off takes the same lock once it is saved, so a command is either refused or cancelled.
//! - What the broker says of the Pi's connection ([`Service::note`], called while the broker holds its lock) is only
//!   queued, and read before anything else is done under the lock: a replaced connection is known before its first
//!   message.
//! - A cancel is owed to the car's Pi ([`store::Owed`]) until it answered one: it is written down before it is sent,
//!   and sent again on the Pi's next connection and after a while.
//! - Nothing is written, and nobody is sent anything, while no car is paired; nothing is looked at either then, but
//!   once in a while for what is too old to keep.
//! - The state's lock is held while the database is read, so it is only waited for from blocking work
//!   ([`Service::with`]), never on a thread that serves requests. What the running task itself needs has small locks
//!   of its own.

pub use super::issue::{Ask, By, Gates, Route, issue, seen};

use super::confirm;
use super::ingest;
use super::issue::{Answer, Pressed};
use super::limits::{self, Keys, StepFailures, Went};
use super::pairing::{self, PairState, Paired};
use super::perm;
use super::settings::{self, Person};
use super::store::{self, Confirm, Hours, LinkRecord, LogMeta, Origin, Row, Takeover};
use super::words;
use crate::broker::{Broker, Inbox, InternalMsg, Note};
use crate::ctx::{Viewer, audit_details, target};
use crate::events::Event;
use crate::resources::mqtt_broker::{self as broker, BrokerService};
use crate::resources::notices::Notice;
use crate::{ApiError, ApiResult, AppState, WeakAppState, ids};
use bytes::Bytes;
use carlink::envelope::Kind;
use carlink::msg::{Cc, Req};
use carlink::registry::{self, Group, Verb};
use engine::Engine;
use engine::query::signals::{LastKey, LastValues};
use model::CarId;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, watch};

/// A status is fresh this long after it came (D.7).
pub const FRESH_MS: u64 = 75_000;
/// A command with no final this long after its deadline is unknown (D.3, H.2): the Pi may still open its link to the
/// car (30 s) and read the car's state after a send made in time.
const UNKNOWN_AFTER_MS: u64 = 45_000;
/// What needs no car is answered at once.
const UNKNOWN_AFTER_PI_MS: u64 = 10_000;
/// At most this long while the Pi still says that it is busy with the command.
const UNKNOWN_BUSY_MS: u64 = 60_000;
/// A press that could not go out within this is not sent any more.
pub(super) const WAIT_MS: u64 = 15_000;
/// A command with no final still keeps the next one back this long after its deadline: the Pi may read the car's state or
/// its schedules after a send made in time, and would answer the next one `busy`.
const AFTER_DEADLINE_MS: u64 = 20_000;
/// After the Pi said `busy`, the next try waits this long.
const BUSY_AGAIN_MS: u64 = 3000;
/// So many commands of a car wait at most, and so many with the ones that go first ([`registry::first`]).
const WAITING: usize = 5;
const WAITING_ALL: usize = 10;
/// A clock that goes back by less than this is left alone.
const BACK_MS: u64 = 2000;
/// The same verb waits this long after an unknown one, unless a late final or a status comes (H.2).
pub(super) const UNKNOWN_HOLD_MS: u64 = 2 * 60_000;
/// A connection that took the place of another has this long to show that it is the same Pi (C.2), and so long in all
/// when more of them follow each other.
pub(super) const REPLACED_MS: u64 = 10_000;
pub(super) const REPLACED_ALL_MS: u64 = 30_000;
/// The clocks of the last two statuses off by more than this: `clock_skew` (D.4).
const SKEW_MS: i64 = 3000;
/// How long a takeover is shown, and how many within how long turn the control of the car off.
const TAKEOVER_SHOWN_MS: u64 = 86_400_000;
const TAKEOVERS: usize = 3;
const TAKEOVER_WINDOW_MS: u64 = 10 * 60_000;
/// Things said of a link at most this often each (reconnects, bad signatures, gaps).
pub(super) const SAID_EVERY_MS: u64 = 10 * 60_000;
/// A `carlink` event of a car goes out at most this often.
const LINK_EVERY: Duration = Duration::from_secs(5);
const TICK: Duration = Duration::from_millis(500);
const TIDY_EVERY_MS: u64 = 86_400_000;
const STRANGERS_EVERY_MS: u64 = 10 * 60_000;
/// How often it is looked at while nothing is paired.
const IDLE: Duration = Duration::from_secs(3600);
/// A heating test started from here runs no longer than this (S.3: 30 minutes).
const TEST_MS: u64 = 31 * 60_000;
/// Nothing a cancel is owed for can run longer than this after it was asked (a command's window, a heating test).
const OWED_MS: u64 = 45 * 60_000;
/// A cancel the Pi did not answer goes out again after this, each time twice as long, at most [`AGAIN_MOST_MS`].
pub(super) const AGAIN_MS: u64 = 30_000;
pub(super) const AGAIN_MOST_MS: u64 = 5 * 60_000;
/// The commands one cancel names (D.2).
const CANCEL_IDS: usize = 32;

/// Whether this server's clock is kept right by its system (`None`: it does not say). Registered as a service by
/// `serve`; without one the question is not asked.
pub struct ServerClock(pub fn() -> Option<bool>);

// ---- what others call

pub type Done<'a> = Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

/// Who is told what came of the Pi.
pub trait Onward: Send + Sync + 'static {
    /// A message of the car's `sched` topic, signed by the car's Pi (its content is not looked at here).
    fn sched<'a>(&'a self, app: &'a AppState, car: CarId, m: InternalMsg) -> Done<'a>;
    /// A verified status, and when it came.
    fn status<'a>(&'a self, app: &'a AppState, car: CarId, status: Map<String, Value>, recv_ms: u64) -> Done<'a>;
    /// A command of the schedules' route, after each change of it.
    fn command<'a>(&'a self, app: &'a AppState, car: CarId, row: Row) -> Done<'a>;
}

/// The verbs of `POST /cars/{car}/schedules/commands` (E.3).
pub fn is_schedule_verb(name: &str) -> bool {
    name.starts_with("sched-") || name.starts_with("warmup-")
}

/// The car's commands made since `since_ms` of the verbs `which` wants (Sentry Mate's own left out), the newest first.
/// Reads the database.
pub fn rows(app: &AppState, car: CarId, since_ms: u64, which: impl Fn(&str) -> bool) -> ApiResult<Vec<Row>> {
    let of = |r: &Row| r.origin != Origin::System && which(&r.verb);
    app.control.with(app, |st| st.list(app, car, (since_ms, None), 1000, of))
}

/// What the Pi's list shows of the edit `id` (H.3): `in_pi_list`, `changed_again` (saved, and changed once more since),
/// `unconfirmed`, or `None` when it can't be known any more.
pub fn edit_seen(app: &AppState, car: CarId, id: &str, state: Option<&str>) -> ApiResult<()> {
    app.control.with(app, |st| {
        let Some(mut row) = st.row(app, car, id)? else { return Ok(()) };
        let was = row.confirm.as_ref().map(|c| c.state.as_str());
        if row.status == "done" && was != state {
            let source = state.filter(|s| *s != "unconfirmed").map(|_| "pi".to_string());
            row.confirm = state.map(|s| Confirm { state: s.into(), source, at_ms: app.now() });
            row.looking = false;
            st.changed(app, &row)?;
        }
        Ok(())
    })
}

/// Sends a command no person sends by its name, outside the history: `actor` is `sys` (`ping`, `cancel`, `log-sync`,
/// `log-push-now`) or an admin's ([`super::keys::KeyStore::actor`], `rotate-key`), `car_code` the slot and code for a
/// car that asks for one. Its id; `None` when the Pi is not there to take it. From blocking work.
pub fn system(
    app: &AppState,
    car: CarId,
    verb: &str,
    args: Map<String, Value>,
    actor: &str,
    car_code: Option<(String, String)>,
) -> ApiResult<Option<String>> {
    let cc = car_code.map(|(slot, code)| Cc { slot, code });
    app.control.with(app, |st| st.system(app, car, verb, args, actor, cc))
}

/// Whether a car's Pi is there to be asked something ([`pi_now`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PiNow {
    /// Its key is pinned, and the pairing needs no repair.
    pub paired: bool,
    /// It is connected, and said so lately.
    pub online: bool,
    /// Its last status lists the verb.
    pub knows: bool,
}

/// The car's Pi now, and whether its software knows `verb`. From blocking work.
pub fn pi_now(app: &AppState, car: CarId, verb: &str) -> ApiResult<PiNow> {
    app.control.with(app, |st| {
        let paired = st.link(app, car)?.is_some();
        let status = st.links.get(&car).and_then(|l| l.status.as_ref());
        let verbs = status.and_then(|s| s.v.get("verbs")).and_then(Value::as_array);
        let knows = verbs.is_some_and(|a| a.iter().any(|x| x == verb));
        Ok(PiNow { paired, online: paired && st.online(app, car), knows })
    })
}

/// Waits at most `wait` for the end of a command: its row as it is then.
pub async fn finished(app: &AppState, car: CarId, id: &str, wait: Duration) -> ApiResult<Option<Row>> {
    changed_until(app, car, id, wait, |r| !r.in_flight()).await
}

/// Waits at most `wait` until `is` holds for a command's row: the row as it is then.
pub(super) async fn changed_until(
    app: &AppState,
    car: CarId,
    id: &str,
    wait: Duration,
    is: impl Fn(&Row) -> bool,
) -> ApiResult<Option<Row>> {
    let until = tokio::time::Instant::now() + wait;
    let mut changes = app.control.version.subscribe();
    loop {
        changes.borrow_and_update();
        let id = id.to_string();
        let row = app.blocking(move |app| app.control.with(app, |st| st.row(app, car, &id))).await?;
        if row.as_ref().is_none_or(&is)
            || !matches!(tokio::time::timeout_at(until, changes.changed()).await, Ok(Ok(())))
        {
            return Ok(row);
        }
    }
}

/// The settings, an account or a pairing changed: every command under way that may not run any more is cancelled, here
/// and at the Pi (G.5). Called once the change is saved, from blocking work. It never fails the change.
pub fn rights_changed(app: &AppState) {
    let done = app.control.with(app, |st| {
        st.refresh(app);
        let done = st.rights(app);
        st.leaving.clear();
        done
    });
    if let Err(e) = done {
        tracing::error!("car control: the commands under way could not be looked at after a change: {e}");
    }
    // (a car may be paired now)
    app.control.active.store(true, Ordering::SeqCst);
    app.control.wake.notify_one();
}

/// Right before a car's pairing goes, and its login with it: its Pi is told to end everything (it can't be told after),
/// and it is sent nothing more until [`rights_changed`]. From blocking work.
pub(super) fn leaving(app: &AppState, car: CarId) {
    app.control.with(app, |st| {
        let told = st.system(app, car, "cancel", Map::from_iter([("all".into(), json!(true))]), "sys", None);
        let told = told.unwrap_or_else(|e| {
            tracing::error!("car control: the Pi of a car that is unpaired could not be told to stop: {e:?}");
            None
        });
        st.leaving.insert(car, told.is_some());
    });
}

/// An error of work that comes again and again: the same one is said once in [`SAID_EVERY_MS`].
pub(super) fn trouble(what: &str, e: &ApiError) {
    // (while the server stops or its data is moved, nothing is done: not an error)
    if e.status == 503 {
        return;
    }
    static SAID: Mutex<BTreeMap<String, (String, Instant)>> = Mutex::new(BTreeMap::new());
    let text = format!("{e:?}");
    let mut said = SAID.lock().unwrap_or_else(|p| p.into_inner());
    let lately = |(was, at): &(String, Instant)| *was == text && at.elapsed() < Duration::from_millis(SAID_EVERY_MS);
    if !said.get(what).is_some_and(lately) {
        tracing::error!("car control: {what}: {text}");
        said.insert(what.to_string(), (text, Instant::now()));
    }
}

/// Why the Pi of a new pairing refused the last `ping` (D.6's code; `None`: it did not). From blocking work.
pub(super) fn ping_refused(app: &AppState, car: CarId) -> Option<String> {
    app.control.with(app, |st| st.links.get(&car)?.ping_code.clone())
}

/// Whether an account has a control role on a car now.
pub(crate) fn has_role(app: &AppState, account: accounts::AccountId, car: CarId) -> bool {
    let Some(s) = app.service::<Engine>().ok().and_then(|e| settings::load(&e).ok()) else { return false };
    Person::of(app, account).is_some_and(|p| perm::role(&s, p.who(car), &ids::car(car), app.now()).is_some())
}

/// For an admin: what of the cars' control needs a look.
pub(crate) fn notices(app: &AppState, v: &Viewer) -> Vec<Notice> {
    let Ok(e) = app.service::<Engine>() else { return Vec::new() };
    let paired = pairing::load(&e).map(|p| p.cars).unwrap_or_default();
    let now = app.now();
    let one = |code, level, message: String, at: u64, detail: Value| Notice {
        code,
        level,
        message,
        since_ms: Some(at),
        // (what a link was marked for is looked at and put away on its car's Controls tab)
        fix_link: Some(
            detail["car"].as_str().map_or("/settings/server".into(), |c| format!("/cars/{c}/controls").into()),
        ),
        detail: Some(detail),
    };
    let mut out = Vec::new();
    app.control.with(app, |st| {
        for slug in paired.keys() {
            let Some(car) = ids::parse_car(slug).filter(|c| v.sees_existing(app, *c)) else { continue };
            let Ok(Some(l)) = st.link(app, car) else { continue };
            let name = app.car_name(car);
            if let Some(t) = l.takeover(now) {
                let from = t.ip.as_ref().map(|ip| format!(" from {ip}")).unwrap_or_default();
                let said = format!("The Sentry USB's link for {name} was replaced by a new connection{from}.");
                out.push(one("car_link_takeover", "warning", said, t.at_ms, json!({ "car": slug })));
            }
            if let Some(at) = l.rec.bad_signature_ms {
                let said = format!(
                    "Something came over the link of {name}'s Sentry USB that it did not sign. It was not used."
                );
                out.push(one("car_link_bad_signature", "error", said, at, json!({ "car": slug })));
            }
            if let Some(at) = l.rec.strangers.values().max() {
                let said = format!(
                    "The log of {name}'s Sentry USB has commands that are not in Sentry Mate's history ({}).",
                    l.rec.strangers.len()
                );
                let ids: Vec<&String> = l.rec.strangers.keys().collect();
                out.push(one("car_command_not_in_history", "error", said, *at, json!({ "car": slug, "ids": ids })));
            }
            if let Some(r) = st.relock_of(car) {
                let said = format!(
                    "The Sentry USB could not lock {name} again by itself. The car may be unlocked: lock it, or look at it."
                );
                out.push(one("car_link_relock_failed", "error", said, r.at_ms, json!({ "car": slug })));
            }
        }
        for (account, until) in st.failures.all_locked(now) {
            let Some(p) = Person::of(app, account).filter(|p| account == v.id() || p.known_to(v)) else { continue };
            let said = format!(
                "{} gave {} wrong passwords or codes for risky car commands: those are blocked for an hour.",
                p.view.name,
                limits::MAX_FAILURES
            );
            let at = until.saturating_sub(limits::LOCK_MS);
            out.push(one("car_command_steps_locked", "warning", said, at, json!({ "account": ids::account(account) })));
        }
    });
    out
}

// ---- what it keeps in memory

/// A connection that took the place of another (C.2).
#[derive(Debug, Clone)]
pub(super) struct Replaced {
    /// When the first one of a row of them came, and this one.
    pub first_ms: u64,
    pub since_ms: u64,
    pub ip: Option<IpAddr>,
    /// The connection that has to show it is the same Pi.
    pub conn: u64,
}

impl Replaced {
    /// Its time to show that it is the Pi is over at `now`.
    pub fn over(&self, now: u64) -> bool {
        now.saturating_sub(self.since_ms) > REPLACED_MS || now.saturating_sub(self.first_ms) > REPLACED_ALL_MS
    }
}

/// A command that waits for the one before it, or that was sent and has no answer yet. Only here: it may hold a PIN or a
/// car code.
struct Waiting {
    row: Row,
    pressed: Pressed,
    /// When it was pressed.
    at_ms: u64,
}

impl Waiting {
    fn first(&self) -> bool {
        registry::first(&self.row.verb, &self.row.args)
    }

    /// How long it may run once it is sent.
    fn window_ms(&self) -> u64 {
        u64::from(self.pressed.verb().window_s) * 1000
    }
}

/// The last verified status of a car.
#[derive(Debug, Clone)]
pub(super) struct Status {
    pub v: Map<String, Value>,
    pub recv_ms: u64,
    /// The broker's connection it came on.
    pub link: u64,
    pub conn: String,
    pub skew_ms: i64,
}

impl Status {
    pub fn bool(&self, k: &str) -> bool {
        self.v.get(k).and_then(Value::as_bool).unwrap_or(false)
    }

    pub fn str(&self, k: &str) -> &str {
        self.v.get(k).and_then(Value::as_str).unwrap_or_default()
    }

    pub fn num(&self, k: &str) -> u64 {
        self.v.get(k).and_then(Value::as_u64).unwrap_or(0)
    }

    /// Why the Pi has no Bluetooth link (D.7 `ble_why`): only beside `ble` `error`, and only a word known here.
    pub fn ble_why(&self) -> Option<&str> {
        const WHY: [&str; 5] = ["telemetry_off", "no_answer_yet", "repair_required", "paused", "reconnecting"];
        Some(self.str("ble_why")).filter(|w| self.str("ble") == "error" && WHY.contains(w))
    }

    /// Why the Pi's schedules do not run (D.7 `sched_off`), if it is a word known here.
    pub fn sched_off(&self) -> Option<&str> {
        Some(self.str("sched_off")).filter(|w| *w == "tz_unknown")
    }
}

/// A `log-sync` whose entries are still coming.
#[derive(Debug, Clone)]
pub(super) struct LogSync {
    pub from: u64,
    /// The Pi's newest entry when it was asked, and the last one of this answer.
    pub newest: u64,
    pub upto: u64,
    /// Its first batch came.
    pub started: bool,
    /// When it was asked, or a batch came last.
    pub at_ms: u64,
}

/// The last cancel sent for what is owed ([`store::Owed`]).
#[derive(Debug, Clone)]
pub(super) struct Cancelling {
    id: String,
    /// The connection it went out on.
    conn: Option<u64>,
    at_ms: u64,
    all: bool,
    ids: BTreeSet<String>,
    tries: u32,
}

/// A paired car's link, as long as the pairing is the same.
pub(super) struct Link {
    pub paired: Paired,
    pub key: carlink::keys::VerifyingKey,
    /// The broker's id of its login (`None`: gone or turned off).
    pub login: Option<String>,
    pub status: Option<Status>,
    /// How far off the clock of the status before the last was.
    pub skew_before: Option<i64>,
    /// The highest `n` of the connections heard lately, the newest last.
    pub heard: VecDeque<(String, u64)>,
    /// The Pi's own last word came (its will).
    pub gone: bool,
    pub replaced: Option<Replaced>,
    /// Those that were replaced themselves, from another address, before they showed who they are.
    pub unproven: Vec<Replaced>,
    /// The `ping` a new pairing waits for, when the next may go out, how many went, and why the last was refused.
    pub ping: Option<String>,
    pub ping_after_ms: u64,
    pub pings: u32,
    pub ping_code: Option<String>,
    cancelling: Option<Cancelling>,
    pub sync: Option<LogSync>,
    /// Messages of the Pi's log that came before the entries they follow, by their first one.
    pub early: Vec<(u64, InternalMsg, Map<String, Value>)>,
    /// What finals and statuses said of the car: state key, value, when ([`Link::say`]).
    pub said: BTreeMap<String, (Value, u64)>,
    pub rec: LinkRecord,
    /// The held log was looked through for a relock that failed ([`ingest`]).
    pub looked_relock: bool,
    /// When something was last said of it, by its audit code.
    told: HashMap<&'static str, u64>,
    sent: Option<(Value, Instant)>,
}

impl Link {
    /// Something the Pi said of the car as it was at `at`: the newest counts. `null` says nothing.
    pub fn say(&mut self, k: &str, v: &Value, at: u64) {
        if !v.is_null() && self.said.get(k).is_none_or(|(_, was)| *was <= at) {
            self.said.insert(k.to_string(), (v.clone(), at));
        }
    }

    /// The last takeover while it is still shown.
    pub fn takeover(&self, now: u64) -> Option<&Takeover> {
        let put_away = |t: &&Takeover| self.rec.takeover_seen_ms.is_some_and(|s| t.at_ms <= s);
        self.rec.takeovers.last().filter(|t| now.saturating_sub(t.at_ms) < TAKEOVER_SHOWN_MS && !put_away(t))
    }

    /// Whether a connection of the Pi by this name was verified before.
    pub fn knew(&self, conn: &str) -> bool {
        self.rec.conn.as_deref() == Some(conn)
            || self.rec.conns.iter().any(|c| c == conn)
            || self.heard.iter().any(|(c, _)| c == conn)
    }

    /// Whether the car was seen locked after its automatic relock failed: there is nothing to warn of any more.
    fn relocked(&self) -> bool {
        let locked = self.said.get("locked").filter(|(v, _)| v == &json!(true)).map(|(_, at)| *at);
        self.rec.relock.as_ref().zip(locked).is_some_and(|(r, at)| at > r.at_ms)
    }

    /// The server's clock was set back by `by` ([`St::look_at_the_clock`]).
    fn set_back(&mut self, by: u64) {
        let back = |t: &mut u64| *t = t.saturating_sub(by);
        for r in self.replaced.iter_mut().chain(&mut self.unproven) {
            back(&mut r.first_ms);
            back(&mut r.since_ms);
        }
        back(&mut self.ping_after_ms);
        self.sync.iter_mut().for_each(|s| back(&mut s.at_ms));
        self.cancelling.iter_mut().for_each(|c| back(&mut c.at_ms));
        self.status.iter_mut().for_each(|s| back(&mut s.recv_ms));
        self.said.values_mut().for_each(|(_, at)| back(at));
        self.told.values_mut().for_each(back);
    }

    /// Whether `code` was not said lately; noted as said then.
    pub fn due(&mut self, code: &'static str, now: u64) -> bool {
        let due = self.told.get(code).is_none_or(|t| now.saturating_sub(*t) >= SAID_EVERY_MS);
        if due {
            self.told.insert(code, now);
        }
        due
    }

    /// The clock is off (D.4): by how much, when the last two statuses say so.
    pub fn skewed(&self) -> Option<i64> {
        let last = self.status.as_ref()?.skew_ms;
        (last.abs() > SKEW_MS && self.skew_before.is_some_and(|b| b.abs() > SKEW_MS)).then_some(last)
    }
}

/// Which pairing it is.
fn identity(p: &Paired) -> String {
    format!("{}/{}/{}", p.login, p.pi_kid, p.pinned_ms)
}

/// When the last status came by which every entry the Pi's log has is held here (`None`: some are missing).
pub(super) fn online_log(st: &St, car: CarId) -> Option<u64> {
    let l = st.links.get(&car)?;
    l.status.as_ref().filter(|s| l.rec.log.last_n >= s.num("log_n")).map(|s| s.recv_ms)
}

/// Work for after the lock, in order.
pub(super) enum Todo {
    Verified(CarId, Box<Paired>),
    KeyMismatch(CarId, Box<Paired>),
    AutoOff(CarId, &'static str),
    /// `account`: the name of whose command it is about. Never in `said`: not every admin may know of every account.
    Audit {
        code: &'static str,
        car: CarId,
        ip: Option<IpAddr>,
        account: Option<String>,
        said: String,
    },
    Sched(CarId, InternalMsg),
    Status(CarId, Map<String, Value>, u64),
    Command(CarId, Box<Row>),
}

#[derive(Default)]
pub(super) struct St {
    /// The commands left by an earlier run were read.
    loaded: bool,
    pub links: HashMap<CarId, Link>,
    /// The connection of each control link's login now.
    conns: HashMap<String, u64>,
    /// The commands under way or still looked at, by id.
    pub live: BTreeMap<String, Row>,
    /// The commands of a car that wait for the one before them, the next one first (each is in `live` too).
    waiting: HashMap<CarId, VecDeque<Waiting>>,
    /// The commands sent by this run that have no final yet, as they were pressed: for one the Pi answers `busy`.
    sent: HashMap<String, Waiting>,
    /// Those that were cancelled here while their Pi may still work on them: the id they went out under, and their
    /// deadline, by the clock as it is now.
    ended: HashMap<CarId, Vec<(String, u64)>>,
    /// Until when nothing more goes to a Pi that just said `busy`.
    pause: HashMap<CarId, u64>,
    /// The deadlines of the commands sent by this run, by the clock as it is now ([`St::look_at_the_clock`]).
    due: HashMap<String, u64>,
    /// The rows that could not be written down: tried again.
    unsaved: BTreeSet<String>,
    /// The newest time seen.
    clock: u64,
    /// When a verb of a car became unknown.
    pub unknown: HashMap<(CarId, String), u64>,
    pub answers: Keys<Answer>,
    went: Went,
    pub failures: StepFailures,
    hours: Hours,
    /// The heating tests started lately: done as commands, and they run on (S.3).
    tests: BTreeMap<String, Row>,
    /// The cars being unpaired now, and whether their Pi could be told to stop ([`leaving`]).
    leaving: HashMap<CarId, bool>,
    tidied_ms: u64,
    looked_ms: u64,
    pub todo: VecDeque<Todo>,
    /// Messages not used, by why.
    pub dropped: BTreeMap<&'static str, u64>,
}

/// One request at a time for an `Idempotency-Key`.
type OneKey = Arc<tokio::sync::Mutex<()>>;

/// What [`crate::Inner`] holds of it (empty until a car is paired).
pub struct Service {
    state: Mutex<St>,
    notes: Mutex<VecDeque<(u64, Note)>>,
    /// Something is queued.
    wake: Arc<Notify>,
    /// Whether there is anything to look at (a car is paired, or a command is still looked at).
    active: Arc<AtomicBool>,
    /// The commands left by an earlier run are to be read (again).
    reload: AtomicBool,
    /// What [`St::todo`] left.
    todo: Mutex<VecDeque<Todo>>,
    /// The cars with a command whose effect is looked for.
    looking: Mutex<BTreeSet<String>>,
    version: watch::Sender<u64>,
    keys: Mutex<HashMap<String, OneKey>>,
    working: tokio::sync::Mutex<()>,
    onward: OnceLock<Arc<dyn Onward>>,
    /// What the newest logs of each car that was asked about last said ([`Service::logged`]).
    logged: Mutex<HashMap<CarId, Arc<LastValues>>>,
}

impl Default for Service {
    fn default() -> Service {
        Service {
            state: Mutex::default(),
            notes: Mutex::default(),
            wake: Arc::default(),
            active: Arc::new(AtomicBool::new(true)),
            reload: AtomicBool::new(false),
            todo: Mutex::default(),
            looking: Mutex::default(),
            version: watch::channel(0).0,
            keys: Mutex::default(),
            working: tokio::sync::Mutex::new(()),
            onward: OnceLock::new(),
            logged: Mutex::default(),
        }
    }
}

impl Service {
    /// Who is told what came of the Pi (once; a second one is not taken).
    pub fn set_onward(&self, to: Arc<dyn Onward>) -> bool {
        self.onward.set(to).is_ok()
    }

    /// Something the broker says of a control link. Only queued: the broker holds its lock.
    pub fn note(&self, now: u64, n: &Note) {
        if n.link.is_some() && matches!(n.kind, "connected" | "disconnected" | "taken_over") {
            self.notes.lock().unwrap_or_else(|p| p.into_inner()).push_back((now, n.clone()));
            self.wake.notify_one();
        }
    }

    /// What a car's logs last said, if it was worked out from the same ones, read the same way.
    pub(super) fn logged(&self, car: CarId, key: &LastKey) -> Option<Arc<LastValues>> {
        let all = self.logged.lock().unwrap_or_else(|p| p.into_inner());
        all.get(&car).filter(|l| l.key == *key).cloned()
    }

    pub(super) fn keep_logged(&self, car: CarId, last: Arc<LastValues>) {
        self.logged.lock().unwrap_or_else(|p| p.into_inner()).insert(car, last);
    }

    /// Under the lock, what the broker said read first. From blocking work only: whoever has the lock reads the
    /// database.
    pub(super) fn with<R>(&self, app: &AppState, f: impl FnOnce(&mut St) -> R) -> R {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.look_at_the_clock(app.now());
        let notes = std::mem::take(&mut *self.notes.lock().unwrap_or_else(|p| p.into_inner()));
        for (at, n) in notes {
            st.noted(app, at, &n);
        }
        st.read_back(app);
        let r = f(&mut st);
        let due = !st.todo.is_empty();
        self.todo.lock().unwrap_or_else(|p| p.into_inner()).append(&mut st.todo);
        let looking = st.live.values().filter(|r| confirm::looked_at(r)).map(|r| r.car.clone()).collect();
        *self.looking.lock().unwrap_or_else(|p| p.into_inner()) = looking;
        drop(st);
        if due {
            self.wake.notify_one();
        }
        r
    }

    /// The same request sent twice at once is one command: the second waits here for the first one's answer.
    pub(super) fn one_key(&self, idem: &str) -> OneKey {
        let mut all = self.keys.lock().unwrap_or_else(|p| p.into_inner());
        all.retain(|_, k| Arc::strong_count(k) > 1);
        all.entry(idem.to_string()).or_default().clone()
    }
}

// ---- running

/// For the broker's start ([`broker::spawn`]), before it takes anybody's connection: what the Pis send is read from now.
pub fn begin(app: &AppState, b: &Broker) -> Inbox {
    app.control.reload.store(true, Ordering::SeqCst);
    b.subscribe_internal(crate::broker::acl::CMD_ROOT)
}

enum What {
    Message(InternalMsg),
    Queued,
    Frames(Option<CarId>),
    Tick,
}

/// Reads what the Pis send, looks at the deadlines and the car's frames, and tells who has to know. Ends with the app.
pub async fn run(app: WeakAppState, mut inbox: Inbox) {
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let Some((wake, active)) = app.upgrade().map(|a| (a.control.wake.clone(), a.control.active.clone())) else {
        return;
    };
    let mut frames = None;
    loop {
        // (a server nobody paired a car with does nothing here: no frames, no looking)
        let on = active.load(Ordering::SeqCst);
        if !on {
            frames = None;
        } else if frames.is_none() {
            frames = app.upgrade().and_then(|a| Some(a.service::<Engine>().ok()?.live_can_subscribe()));
        }
        let what = tokio::select! {
            biased;
            m = inbox.recv() => match m {
                Some(m) => What::Message(m),
                None => return,
            },
            () = wake.notified() => What::Queued,
            _ = tick.tick(), if on => What::Tick,
            () = tokio::time::sleep(IDLE), if !on => What::Tick,
            c = next_car(&mut frames) => What::Frames(c),
        };
        let Some(app) = app.upgrade() else { return };
        let done = match what {
            What::Message(m) => app.blocking(move |app| app.control.with(app, |st| ingest::message(app, st, m))).await,
            What::Queued => app.blocking(|app| app.control.with(app, |_| Ok(()))).await,
            What::Tick => {
                // (before it looks: a pairing made meanwhile turns it on again)
                active.store(false, Ordering::SeqCst);
                let more = app.blocking(|app| app.control.with(app, |st| st.tick(app))).await;
                if !matches!(more, Ok(false)) {
                    active.store(true, Ordering::SeqCst);
                }
                more.map(drop)
            }
            What::Frames(car) if app.control.waits_for_frames(car) => {
                app.blocking(|app| app.control.with(app, |st| st.confirm(app))).await
            }
            What::Frames(_) => continue,
        };
        if let Err(e) = &done {
            trouble("looking after the cars", e);
        }
        work(&app).await;
    }
}

/// The next car whose live values changed (`None`: some were missed).
async fn next_car(rx: &mut Option<tokio::sync::broadcast::Receiver<CarId>>) -> Option<CarId> {
    use tokio::sync::broadcast::error::RecvError;
    let Some(r) = rx else { return std::future::pending().await };
    match r.recv().await {
        Ok(c) => Some(c),
        Err(RecvError::Lagged(_)) => None,
        Err(RecvError::Closed) => std::future::pending().await,
    }
}

impl Service {
    fn waits_for_frames(&self, car: Option<CarId>) -> bool {
        let slug = car.map(ids::car);
        let looking = self.looking.lock().unwrap_or_else(|p| p.into_inner());
        slug.map_or(!looking.is_empty(), |s| looking.contains(&s))
    }
}

/// Does what was left for after the lock, in order.
async fn work(app: &AppState) {
    let _one = app.control.working.lock().await;
    loop {
        let next = app.control.todo.lock().unwrap_or_else(|p| p.into_inner()).pop_front();
        let Some(next) = next else { return };
        let onward = app.control.onward.get().cloned();
        let done = match (next, onward) {
            (Todo::Verified(car, of), _) => pairing::verified(app, car, &of).await.map(|_| ()),
            (Todo::KeyMismatch(car, of), _) => pairing::key_mismatch(app, car, &of).await.map(|_| ()),
            (Todo::AutoOff(car, why), _) => settings::auto_off(app, car, why).await,
            (Todo::Audit { code, car, ip, account, said }, _) => {
                let wrote = app.blocking_writes(move |app| {
                    let details = audit_details(Some(&target("car", Some(car), "")), &said);
                    Ok(app.accounts.audit().record(account.as_deref(), ip, code, &details)?)
                });
                wrote.await
            }
            (Todo::Sched(car, m), Some(o)) => {
                o.sched(app, car, m).await;
                Ok(())
            }
            (Todo::Status(car, v, recv_ms), Some(o)) => {
                o.status(app, car, v, recv_ms).await;
                Ok(())
            }
            (Todo::Command(car, row), Some(o)) => {
                o.command(app, car, *row).await;
                Ok(())
            }
            (Todo::Sched(..) | Todo::Status(..) | Todo::Command(..), None) => Ok(()),
        };
        if let Err(e) = done {
            tracing::error!("car control: {e:?}");
        }
    }
}

fn broker_of(app: &AppState) -> Option<Arc<Broker>> {
    app.service::<BrokerService>().ok().map(|s| s.broker())
}

/// How long what the Pi did not answer waits after its try number `tries` (from 0) before it goes out again.
pub(super) fn again_after(tries: u32) -> u64 {
    (AGAIN_MS << tries.min(8)).min(AGAIN_MOST_MS)
}

/// A command for a sentence, in plain words (its args as kept: no PIN).
pub(super) fn named(row: &Row) -> String {
    format!("\"{}\"", words::name(&row.verb, &row.args))
}

/// Whether it changes only what is on the Pi (it needs no car, and the Pi does it beside the others).
fn pi_only(row: &Row) -> bool {
    registry::row(&row.verb).is_some_and(|v| registry::pi_only(v, &row.args))
}

/// How long after its deadline a command may still get its final: after that nobody knows what became of it.
fn grace_ms(row: &Row) -> u64 {
    if row.origin == Origin::System || pi_only(row) { UNKNOWN_AFTER_PI_MS } else { UNKNOWN_AFTER_MS }
}

/// When a command without a final is given up at the latest, for the pages.
pub(super) fn answer_by(row: &Row) -> u64 {
    let own = row.origin == Origin::System || pi_only(row);
    row.exec_deadline_ms + if own { UNKNOWN_AFTER_PI_MS } else { UNKNOWN_BUSY_MS }
}

/// Whether the command `later`, pressed after it, makes one that still waits pointless or wrong: after a lock nothing
/// is opened, and what is stopped does not start again.
fn undone_by(later: &Verb, args: &Map<String, Value>, row: &Row) -> bool {
    match later.name {
        "lock" => registry::row(&row.verb).is_some_and(|v| registry::opening(v, &row.args)),
        "trunk-stop" => matches!(row.verb.as_str(), "trunk-open" | "trunk-close"),
        "warmup-test-stop" => row.verb == "warmup-test-start",
        "tonneau" if registry::first(later.name, args) => row.verb == "tonneau",
        _ => false,
    }
}

/// What a row says of the command it is of, sent at `now`.
fn fill(row: &mut Row, car: CarId, verb: &Verb, args: &Map<String, Value>, now: u64) {
    row.car = ids::car(car);
    row.verb = verb.name.to_string();
    row.args = kept(verb, args);
    row.tier = registry::tier(verb, args);
    row.group = registry::group(verb, args).name().to_string();
    (row.status, row.waiting) = ("queued".into(), false);
    (row.issued_ms, row.sent_ms, row.at_ms) = (now, now, now);
    row.exec_deadline_ms = now + u64::from(verb.window_s) * 1000;
}

/// The args as they are kept: a PIN never is.
pub(super) fn kept(verb: &Verb, args: &Map<String, Value>) -> Map<String, Value> {
    let pin = |k: &str| verb.args.iter().any(|a| a.name == k && matches!(a.kind, registry::Kind::Pin));
    let of = |(k, v): (&String, &Value)| {
        (k.clone(), if pin(k) { json!("\u{2022}\u{2022}\u{2022}\u{2022}") } else { v.clone() })
    };
    args.iter().filter(|(_, v)| !v.is_null()).map(of).collect()
}

impl St {
    /// The server's clock may be set back while it runs: what only counts time in memory counts on from where it was,
    /// instead of standing still until the clock is there again. What is kept (a lock after wrong passwords, a cancel
    /// that is owed) keeps its time: nothing of it ends early.
    fn look_at_the_clock(&mut self, now: u64) {
        let by = self.clock.saturating_sub(now);
        if by <= BACK_MS {
            self.clock = self.clock.max(now);
            return;
        }
        self.clock = now;
        self.went.set_back(by);
        let back = |t: &mut u64| *t = t.saturating_sub(by);
        self.unknown.values_mut().for_each(back);
        self.due.values_mut().for_each(back);
        self.ended.values_mut().flatten().for_each(|(_, due)| back(due));
        self.pause.values_mut().for_each(back);
        self.sent.values_mut().for_each(|w| back(&mut w.at_ms));
        self.waiting.values_mut().flatten().for_each(|w| back(&mut w.at_ms));
        self.links.values_mut().for_each(|l| l.set_back(by));
        (self.tidied_ms, self.looked_ms) = (self.tidied_ms.saturating_sub(by), self.looked_ms.saturating_sub(by));
        tracing::warn!("car control: this server's clock was set back by {} s", by / 1000);
    }

    /// Counts a message that is not used.
    pub fn drop_one(&mut self, why: &'static str) {
        *self.dropped.entry(why).or_default() += 1;
    }

    /// A car's link as its pairing is now (`None`: not paired, or it needs a repair).
    pub fn link(&mut self, app: &AppState, car: CarId) -> ApiResult<Option<&mut Link>> {
        let e = app.service::<Engine>()?;
        let slug = ids::car(car);
        let paired = pairing::load(&e)?.cars.remove(&slug).and_then(|p| p.paired);
        let Some(p) = paired.filter(|p| p.state != PairState::NeedsRepair && app.car_exists(car)) else {
            self.links.remove(&car);
            return Ok(None);
        };
        let logins = broker::load(&e)?.map(|b| b.logins).unwrap_or_default();
        let login = logins.into_iter().find(|l| l.is_carlink() && !l.disabled && l.username == p.login).map(|l| l.id);
        let of = identity(&p);
        if self.links.get(&car).is_none_or(|l| l.rec.pairing != of) {
            let bytes = carlink::keys::parse_key_text(carlink::keys::Side::Pi, &p.pi_pub);
            let key = bytes.and_then(|b| carlink::keys::check_public(&b));
            let key = key.map_err(|e| ApiError::server(format!("the key of {slug}'s Pi: {}", e.message())))?;
            let before = if e.db().kv().unused() { None } else { store::link(e.db(), &slug)? };
            let rec = match before {
                Some(r) if r.pairing == of => r,
                // (a log starts anew with each pairing, D.8; what was held stays to be read)
                r => {
                    // (what was remembered may be gone, and the log it was about still there)
                    let held = if e.db().kv().unused() { 0 } else { store::newest_segment(e.db(), &slug)? };
                    let r = r.unwrap_or_default();
                    let log = LogMeta { seg: r.log.seg.max(held) + 1, gaps: r.log.gaps, ..LogMeta::default() };
                    LinkRecord { pairing: of, log, ..LinkRecord::default() }
                }
            };
            let fresh = Link {
                paired: p.clone(),
                key,
                login: None,
                status: None,
                skew_before: None,
                heard: VecDeque::new(),
                gone: false,
                replaced: None,
                unproven: Vec::new(),
                ping: None,
                ping_after_ms: 0,
                pings: 0,
                ping_code: None,
                cancelling: None,
                sync: None,
                early: Vec::new(),
                said: BTreeMap::new(),
                rec,
                looked_relock: false,
                told: HashMap::new(),
                sent: None,
            };
            self.links.insert(car, fresh);
        }
        let Some(l) = self.links.get_mut(&car) else { return Ok(None) };
        (l.paired, l.login) = (p, login);
        Ok(Some(l))
    }

    /// Whether a command would reach the car's Pi now: it is connected, listens, and is not a connection that just
    /// took the place of another, and the car is not being unpaired.
    pub fn reachable(&self, app: &AppState, car: CarId) -> bool {
        if self.leaving.contains_key(&car) {
            return false;
        }
        let Some(l) = self.links.get(&car).filter(|l| l.replaced.is_none()) else { return false };
        let topic = Kind::Req.topic(&ids::car(car));
        l.login.as_ref().is_some_and(|id| broker_of(app).is_some_and(|b| b.subscribed(id, &topic)))
    }

    /// The connection of a car's Pi there is now.
    fn conn(&self, car: CarId) -> Option<u64> {
        self.links.get(&car)?.login.as_ref().and_then(|id| self.conns.get(id)).copied()
    }

    /// The last status, while it is fresh and of the connection there is now.
    pub fn fresh(&self, car: CarId, now: u64) -> Option<&Status> {
        let l = self.links.get(&car)?;
        let conn = self.conn(car);
        l.status.as_ref().filter(|s| !l.gone && now.saturating_sub(s.recv_ms) <= FRESH_MS && conn == Some(s.link))
    }

    pub fn online(&self, app: &AppState, car: CarId) -> bool {
        self.reachable(app, car) && self.fresh(car, app.now()).is_some()
    }

    pub fn save_link(&self, app: &AppState, car: CarId) -> ApiResult<()> {
        let Some(l) = self.links.get(&car) else { return Ok(()) };
        store::put_link(app.service::<Engine>()?.db(), &ids::car(car), &l.rec)
    }

    /// A command's row: under way, or as kept.
    pub fn row(&mut self, app: &AppState, car: CarId, id: &str) -> ApiResult<Option<Row>> {
        let slug = ids::car(car);
        if let Some(r) = self.live.get(id) {
            return Ok(Some(r.clone()).filter(|r| r.car == slug));
        }
        let e = app.service::<Engine>()?;
        if e.db().kv().unused() { Ok(None) } else { store::get(e.db(), &slug, id) }
    }

    /// The command that went out to the Pi as `id` (its own id, or the one of a later try: [`Row::sent_as`]).
    pub fn sent_row(&mut self, app: &AppState, car: CarId, id: &str) -> ApiResult<Option<Row>> {
        let row = self.row(app, car, id)?;
        match row.as_ref().and_then(|r| r.try_of.clone()) {
            Some(of) => self.row(app, car, &of),
            None => Ok(row),
        }
    }

    /// The kept commands of a car that `which` wants, made since `since_ms` and before the command `before`
    /// ([`store::list_since`]).
    pub fn list(
        &mut self,
        app: &AppState,
        car: CarId,
        (since_ms, before): (u64, Option<&str>),
        limit: usize,
        which: impl Fn(&Row) -> bool,
    ) -> ApiResult<Vec<Row>> {
        let e = app.service::<Engine>()?;
        if e.db().kv().unused() {
            return Ok(Vec::new());
        }
        store::list_since(e.db(), &mut self.hours, &ids::car(car), (since_ms, before), limit, which)
    }

    /// The history a page at a time ([`store::list_some`]).
    pub fn page(
        &mut self,
        app: &AppState,
        car: CarId,
        before: Option<&str>,
        limit: (usize, usize),
        which: impl Fn(&Row) -> bool,
    ) -> ApiResult<(Vec<Row>, Option<String>)> {
        let e = app.service::<Engine>()?;
        if e.db().kv().unused() {
            return Ok((Vec::new(), None));
        }
        store::list_some(e.db(), &mut self.hours, &ids::car(car), before, limit, which)
    }

    /// Keeps a row as it is now, and tells who may know.
    pub fn changed(&mut self, app: &AppState, row: &Row) -> ApiResult<()> {
        let mut row = row.clone();
        row.at_ms = app.now();
        self.keep(app, &row)?;
        self.tell(app, &row);
        Ok(())
    }

    /// Keeps a row as it is now. One that can't be written down stays in memory, and is written down later: what
    /// became of a command is told all the same.
    pub fn keep(&mut self, app: &AppState, row: &Row) -> ApiResult<()> {
        let saved = store::put(app.service::<Engine>()?.db(), &mut self.hours, row);
        match &saved {
            Ok(()) => self.unsaved.remove(&row.id),
            Err(e) => {
                trouble(&row.car, e);
                self.unsaved.insert(row.id.clone())
            }
        };
        if !row.in_flight() {
            self.due.remove(&row.id);
            self.sent.remove(&row.id);
        }
        if row.in_flight() || row.looking || saved.is_err() {
            self.live.insert(row.id.clone(), row.clone());
        } else {
            self.live.remove(&row.id);
        }
        self.test(row, app.now());
        Ok(())
    }

    /// Writes down what could not be before.
    fn save_again(&mut self, app: &AppState) {
        for id in std::mem::take(&mut self.unsaved) {
            if let Some(row) = self.live.get(&id).cloned()
                && let Err(e) = self.keep(app, &row)
            {
                trouble(&row.car, &e);
                self.unsaved.insert(id);
            }
        }
    }

    /// Remembers a heating test while it may run.
    fn test(&mut self, row: &Row, now: u64) {
        if row.status != "done" {
            return;
        }
        match row.verb.as_str() {
            "warmup-test-start" if now.saturating_sub(row.final_ms.unwrap_or(0)) < TEST_MS => {
                self.tests.insert(row.id.clone(), row.clone());
            }
            "warmup-test-stop" => self.tests.retain(|_, t| t.car != row.car || t.issued_ms > row.issued_ms),
            _ => {}
        }
    }

    fn tell(&mut self, app: &AppState, row: &Row) {
        app.control.version.send_modify(|n| *n += 1);
        let Some(car) = ids::parse_car(&row.car).filter(|_| row.origin != Origin::System) else { return };
        let data = json!({
            "car": row.car, "id": row.id, "verb": row.verb, "status": row.status, "code": row.code,
            "msg": row.msg.as_deref().unwrap_or_default(), "at_ms": row.at_ms, "confirm": row.confirm,
            "late": row.late.is_some(), "late_status": row.late, "conflict": row.signed_conflict.is_some(),
            "sched": row.sched, "waiting": row.waiting, "sent_ms": row.sent_ms,
            "cancel_why": row.cancel_why, "cancel_told": row.cancel_told,
            "exec_deadline_ms": row.exec_deadline_ms, "answer_by_ms": answer_by(row),
            "relock_failed": self.relock_of(car).is_some_and(|r| r.id == row.id),
        });
        let account = row.account.filter(|_| row.origin == Origin::Person);
        app.events.publish(Event::Command { car, account, data: Arc::new(data) });
        if is_schedule_verb(&row.verb) {
            self.todo.push_back(Todo::Command(car, Box::new(row.clone())));
        }
    }

    pub fn audit(&mut self, code: &'static str, car: CarId, ip: Option<IpAddr>, said: String) {
        self.todo.push_back(Todo::Audit { code, car, ip, account: None, said });
    }

    /// What became of a command, in the audit log (Sentry Mate's own are not).
    pub fn audit_row(&mut self, app: &AppState, code: &'static str, row: &Row, what: &str) {
        let Some(car) = ids::parse_car(&row.car).filter(|_| row.origin != Origin::System) else { return };
        let (account, who) = match &row.schedule {
            Some(s) => (None, format!(", sent by the schedule \"{s}\"")),
            None => match row.account.and_then(|a| app.accounts.account(a)) {
                Some(a) => (Some(a.name), String::new()),
                None => (None, ", sent by an account that was removed,".into()),
            },
        };
        let said = format!("{}{who} to {}: {what}", named(row), app.car_name(car));
        self.todo.push_back(Todo::Audit { code, car, ip: None, account, said });
    }

    // ---- the link

    /// What the broker said of a control link.
    fn noted(&mut self, app: &AppState, at: u64, n: &Note) {
        let Some(of) = &n.link else { return };
        let Some(car) = ids::parse_car(&of.car) else { return };
        if n.kind == "disconnected" {
            if self.conns.get(&of.login_id) == Some(&of.conn) {
                self.conns.remove(&of.login_id);
            }
            return;
        }
        self.conns.insert(of.login_id.clone(), of.conn);
        if n.kind != "taken_over" {
            return;
        }
        let ours = matches!(self.link(app, car), Ok(Some(l)) if l.login.as_ref() == Some(&of.login_id));
        let Some(l) = self.links.get_mut(&car).filter(|_| ours) else { return };
        // (a Pi whose uplink changes may connect more than once before its first status: each new connection has its
        // own time for it. One from elsewhere may be another one's: it waits for what the newest says)
        let first_ms = l.replaced.as_ref().map_or(at, |r| r.first_ms);
        let before = l.replaced.replace(Replaced { first_ms, since_ms: at, ip: n.ip, conn: of.conn });
        if let Some(b) = before.filter(|b| b.ip != n.ip) {
            l.unproven.push(b);
        }
    }

    /// A connection took the place of the Pi's, and nothing showed that it is the Pi (C.2). `passed`: the Pi itself
    /// came after it and showed that: it is told, and does not count toward turning control off.
    pub fn taken_over(&mut self, app: &AppState, car: CarId, r: &Replaced, passed: bool) {
        let now = app.now();
        let Some(l) = self.links.get_mut(&car) else { return };
        let all = &mut l.rec.takeovers;
        all.push(Takeover { at_ms: r.since_ms, ip: r.ip.map(|ip| ip.to_string()), passed, conn: Some(r.conn) });
        let over = all.len().saturating_sub(10);
        all.drain(..over);
        let lately = all.iter().filter(|t| !t.passed && now.saturating_sub(t.at_ms) < TAKEOVER_WINDOW_MS).count();
        if let Err(e) = self.save_link(app, car) {
            tracing::error!("car control: a takeover could not be kept: {e:?}");
        }
        let from = r.ip.map(|ip| format!(" from {ip}")).unwrap_or_default();
        let back = if passed { " The Sentry USB is connected again since." } else { "" };
        let name = app.car_name(car);
        let said = format!("The link of {name}'s Sentry USB was replaced by a new connection{from}.{back}");
        self.audit("car-link-takeover", car, r.ip, said);
        if !passed && lately >= TAKEOVERS {
            self.todo.push_back(Todo::AutoOff(car, "takeover"));
        }
    }

    /// The automatic relock of a car that failed, while nothing showed the car locked since.
    pub fn relock_of(&self, car: CarId) -> Option<&store::Relock> {
        let l = self.links.get(&car)?;
        l.rec.relock.as_ref().filter(|_| !l.relocked())
    }

    /// Once the car was seen locked after a relock that failed, the warning goes, also after a restart.
    pub fn look_at_relock(&mut self, app: &AppState, car: CarId) {
        let Some(l) = self.links.get_mut(&car).filter(|l| l.relocked()) else { return };
        let Some(r) = l.rec.relock.take() else { return };
        (l.rec.relock_seen_ms, l.rec.relock_seen_said_ms) = (Some(r.at_ms), r.said_ms);
        if let Err(e) = self.save_link(app, car) {
            trouble(&ids::car(car), &e);
        }
        self.tell_of(app, car, &r.id);
    }

    /// Who sent a command, and the admins, get it again: something about it changed that is no part of it.
    pub fn tell_of(&mut self, app: &AppState, car: CarId, id: &str) {
        if let Ok(Some(row)) = self.row(app, car, id) {
            self.tell(app, &row);
        }
    }

    /// What the open pages are told of a link, at most every [`LINK_EVERY`] when it changed.
    pub fn tell_links(&mut self, app: &AppState) {
        let now = app.now();
        let cars: Vec<CarId> = self.links.keys().copied().collect();
        for car in cars {
            let shown = self.link_event(app, car, now);
            let Some(l) = self.links.get_mut(&car) else { continue };
            let mut compared = shown.clone();
            if let Some(o) = compared.as_object_mut() {
                o.remove("status_age_ms");
            }
            if l.sent.as_ref().is_some_and(|(was, at)| *was == compared || at.elapsed() < LINK_EVERY) {
                continue;
            }
            l.sent = Some((compared, Instant::now()));
            app.events.publish(Event::CarLink { car, data: Arc::new(shown) });
        }
    }

    fn link_event(&self, app: &AppState, car: CarId, now: u64) -> Value {
        let l = self.links.get(&car);
        let s = l.and_then(|l| l.status.as_ref());
        let get = |k: &str| s.and_then(|s| s.v.get(k)).cloned().unwrap_or(Value::Null);
        json!({
            "car": ids::car(car), "online": self.online(app, car), "ble": get("ble"), "session": get("session"),
            "ble_why": s.and_then(Status::ble_why), "sched_off": s.and_then(Status::sched_off),
            "clock_synced": get("clock_synced"), "control_on": get("control_on"),
            "car_code_required": get("car_code_required"),
            "status_age_ms": s.map(|s| now.saturating_sub(s.recv_ms)),
            "takeover_ms": l.and_then(|l| l.takeover(now)).map(|t| t.at_ms),
            "bad_signature_ms": l.and_then(|l| l.rec.bad_signature_ms),
        })
    }

    // ---- time

    /// Whether there is anything to look at again soon. What goes wrong with one car stops no other.
    fn tick(&mut self, app: &AppState) -> ApiResult<bool> {
        let e = app.service::<Engine>()?;
        let all = pairing::load(&e)?.cars;
        let paired: Vec<CarId> = all
            .iter()
            .filter(|(_, p)| p.paired.as_ref().is_some_and(|p| p.state != PairState::NeedsRepair))
            .filter_map(|(slug, _)| ids::parse_car(slug))
            .collect();
        let (now, used) = (app.now(), !e.db().kv().unused());
        if used && now.saturating_sub(self.tidied_ms) >= TIDY_EVERY_MS {
            self.tidied_ms = now;
            if let Err(e) = store::tidy(e.db(), &mut self.hours, now, |car| all.contains_key(car)) {
                trouble("removing what is too old", &e);
            }
        }
        // (before it ends: without a paired car nothing is watched any more)
        e.watch_live_can(paired.iter().copied(), confirm::SIGNALS);
        if paired.is_empty() && self.links.is_empty() && self.live.is_empty() && self.loaded {
            return Ok(false);
        }
        self.links.retain(|c, _| paired.contains(c));
        for car in &paired {
            if let Err(e) = self.link(app, *car) {
                trouble(&ids::car(*car), &e);
            }
        }
        if !self.loaded {
            self.load_now(app);
        }
        for car in &paired {
            let late = self.links.get_mut(car).and_then(|l| {
                let last = l.replaced.take_if(|r| r.over(now))?;
                Some((std::mem::take(&mut l.unproven), last))
            });
            if let Some((before, last)) = late {
                before.iter().chain([&last]).for_each(|r| self.taken_over(app, *car, r, false));
            }
        }
        self.save_again(app);
        self.rights(app)?;
        self.deadlines(app);
        self.confirm(app)?;
        for car in self.waiting.keys().copied().collect::<Vec<_>>() {
            self.go_on(app, car);
        }
        self.unknown.retain(|_, at| now.saturating_sub(*at) < UNKNOWN_HOLD_MS);
        let strangers = used && now.saturating_sub(self.looked_ms) >= STRANGERS_EVERY_MS;
        if strangers {
            self.looked_ms = now;
        }
        for car in &paired {
            let mut looked = self.settle_owed(app, *car).and_then(|()| ingest::ask_log(app, self, *car));
            if strangers {
                looked = looked.and(ingest::look_for_strangers(app, self, *car));
            }
            if let Err(e) = looked {
                trouble(&ids::car(*car), &e);
            }
        }
        self.tell_links(app);
        Ok(true)
    }

    /// Every link as its pairing is now.
    fn refresh(&mut self, app: &AppState) {
        for car in self.links.keys().copied().collect::<Vec<_>>() {
            if let Err(e) = self.link(app, car) {
                trouble(&ids::car(car), &e);
            }
        }
    }

    /// [`St::load`] once after each start, before anything is answered or taken from a Pi: a press that comes again
    /// right after a restart is the same press. Tried again at the next [`St::tick`] when it fails.
    fn read_back(&mut self, app: &AppState) {
        if !app.control.reload.swap(false, Ordering::SeqCst) {
            return;
        }
        self.loaded = false;
        self.load_now(app);
    }

    fn load_now(&mut self, app: &AppState) {
        let Ok(e) = app.service::<Engine>() else { return };
        let read = if e.db().kv().unused() { Ok(()) } else { self.load(app, &e) };
        self.loaded = read.is_ok();
        if let Err(e) = read {
            trouble("reading the commands of before the start", &e);
        }
    }

    /// What an earlier run of the server left under way: looked at like any other, never sent again. Its
    /// `Idempotency-Key`s still count.
    fn load(&mut self, app: &AppState, e: &Engine) -> ApiResult<()> {
        let now = app.now();
        for mut row in store::unsettled(e.db(), &mut self.hours)? {
            if self.live.contains_key(&row.id) {
                continue;
            }
            if row.waiting {
                // (what it needs to be sent was never kept, and nothing is sent so long after its press)
                let said = "Sentry Mate was restarted, so this one was not sent. Press again if you still want it.";
                self.not_sent(app, &mut row, "server_restarted", said);
                continue;
            }
            self.live.insert(row.id.clone(), row);
        }
        let cars = pairing::load(e)?.cars;
        for car in cars.iter().filter(|(_, p)| p.paired.is_some()).filter_map(|(slug, _)| ids::parse_car(slug)) {
            let since = (now.saturating_sub(limits::KEY_MS.max(2 * TEST_MS)), None);
            let kept = store::list_since(e.db(), &mut self.hours, &ids::car(car), since, 500, |_| true)?;
            // (the oldest first: a test that was stopped is none any more)
            for r in kept.into_iter().rev() {
                self.test(&r, now);
                if r.status == "cancelled" && r.was_sent() && r.signed_final.is_none() {
                    self.ended_here(car, &r, now);
                }
                // (an older Pi counts them over a restart of this server too)
                if r.was_sent() {
                    self.went.went(&r.car, r.sent_ms);
                }
                let lately = now.saturating_sub(r.issued_ms) < limits::KEY_MS;
                if let Some((idem, a)) = Answer::kept(&r).filter(|_| lately) {
                    self.answers.put(idem, a, r.issued_ms, now);
                }
            }
        }
        Ok(())
    }

    /// The commands whose time is over.
    fn deadlines(&mut self, app: &AppState) {
        let now = app.now();
        let over = |r: &&Row| {
            let after = if self.busy_with(r, now) { grace_ms(r).max(UNKNOWN_BUSY_MS) } else { grace_ms(r) };
            r.in_flight() && !r.waiting && now > self.due_of(r).saturating_add(after)
        };
        for mut row in self.live.values().filter(over).cloned().collect::<Vec<_>>() {
            (row.status, row.code) = ("unknown".into(), None);
            if let Some(car) = ids::parse_car(&row.car).filter(|_| row.origin != Origin::System) {
                self.unknown.insert((car, row.verb.clone()), now);
            }
            // (one that can't be written down is looked at again)
            if let Err(e) = self.changed(app, &row) {
                trouble(&row.car, &e);
                continue;
            }
            self.audit_row(app, "car-command-unknown", &row, "no answer in time. It may still have happened.");
        }
    }

    /// When a command's time to run is over, by the clock as it is now.
    fn due_of(&self, row: &Row) -> u64 {
        self.due.get(&row.id).copied().unwrap_or(row.exec_deadline_ms)
    }

    /// Whether the Pi says, in a status that came lately, that it still works on this command.
    fn busy_with(&self, row: &Row, now: u64) -> bool {
        let s = ids::parse_car(&row.car).and_then(|car| self.fresh(car, now));
        s.and_then(|s| s.v.get("busy")?.get("id")?.as_str()).is_some_and(|id| id == row.wire_id())
    }

    // ---- one after the other

    /// Whether the car's Sentry USB has no limit but those its owner set there: its status says which (D.7, `limits`).
    /// One of an older version says nothing of them and has fixed ones, which count a lock too. One that said nothing yet
    /// is taken for an older one.
    fn own_limits(&self, car: CarId) -> bool {
        let status = self.links.get(&car).and_then(|l| l.status.as_ref());
        status.is_some_and(|s| s.v.get("limits").is_some_and(Value::is_object))
    }

    /// How many more commands may go to a car in this minute, and when the next may. `None`: nothing is held back.
    pub fn minute(&self, app: &AppState, car: CarId) -> Option<(usize, u64)> {
        (!self.own_limits(car)).then(|| self.went.room(&ids::car(car), app.now()))
    }

    /// [`St::minute`] for one more press: less those that wait already.
    pub fn room(&self, app: &AppState, car: CarId) -> Option<(usize, u64)> {
        let waits = self.waiting.get(&car).into_iter().flatten().filter(|w| !w.first()).count();
        self.minute(app, car).map(|(left, next)| (left.saturating_sub(waits), next))
    }

    /// Whether the Pi may still work on a command of the car, so that it would refuse another: one has no final yet, also
    /// one that was cancelled here, or the Pi says that it is busy (with whatever it is).
    fn running(&self, car: CarId, now: u64) -> bool {
        let slug = ids::car(car);
        let may = |due: u64| now <= due.saturating_add(AFTER_DEADLINE_MS);
        let sent = |r: &Row| r.car == slug && r.in_flight() && !r.waiting && r.origin != Origin::System && !pi_only(r);
        self.live.values().any(|r| sent(r) && may(self.due_of(r)))
            || self.ended.get(&car).into_iter().flatten().any(|(_, due)| may(*due))
            || self.pause.get(&car).is_some_and(|until| now < *until)
            || self.fresh(car, now).is_some_and(|s| s.v.get("busy").is_some_and(Value::is_object))
    }

    /// A command that was sent is cancelled here: its Pi works on until it heard of it.
    fn ended_here(&mut self, car: CarId, row: &Row, now: u64) {
        let due = self.due_of(row);
        if !pi_only(row) && now <= due.saturating_add(AFTER_DEADLINE_MS) {
            self.ended.entry(car).or_default().push((row.wire_id().to_string(), due));
        }
    }

    /// The final of what went out as `id` came: the Pi is done with it, whatever its last status says.
    pub fn over(&mut self, car: CarId, id: &str) {
        if let Some(all) = self.ended.get_mut(&car) {
            all.retain(|(i, _)| i != id);
        }
        if let Some(s) = self.links.get_mut(&car).and_then(|l| l.status.as_mut())
            && s.v.get("busy").and_then(|b| b.get("id")?.as_str()) == Some(id)
        {
            s.v.remove("busy");
        }
    }

    /// The Pi was busy with something else and did nothing with a command: it waits again, before the others, for what
    /// is left of its time. Its id is used up at the Pi, so it goes out under a new one. `false`: that can't be (it is
    /// of an earlier run of the server, or its car code was used up by the Pi's check, which comes first).
    pub fn busy(&mut self, app: &AppState, car: CarId, row: &Row) -> ApiResult<bool> {
        let now = app.now();
        if pi_only(row) || !row.in_flight() || self.sent.get(&row.id).is_none_or(|w| w.pressed.cc.is_some()) {
            return Ok(false);
        }
        // (what was pressed after it takes its place, as it would have while it waited)
        let waits = self.waiting.get(&car);
        if waits.into_iter().flatten().any(|w| undone_by(w.pressed.verb(), w.pressed.args(), row)) {
            if self.sent.remove(&row.id).is_none() {
                return Ok(false);
            }
            self.pause.insert(car, now + BUSY_AGAIN_MS);
            self.superseded(app, row.clone())?;
            self.go_on(app, car);
            return Ok(true);
        }
        let mut again = row.clone();
        again.sent_as = Some(store::new_id(now)?);
        (again.status, again.waiting, again.seq) = ("queued".into(), true, 0);
        let Some(mut w) = self.sent.remove(&row.id) else { return Ok(false) };
        self.due.remove(&row.id);
        self.pause.insert(car, now + BUSY_AGAIN_MS);
        again.exec_deadline_ms = now.max(w.at_ms.saturating_add(WAIT_MS)) + w.window_ms();
        w.row = again.clone();
        let all = self.waiting.entry(car).or_default();
        let at = if w.first() { 0 } else { all.iter().take_while(|w| w.first()).count() };
        all.insert(at, w);
        self.changed(app, &again)?;
        self.go_on(app, car);
        Ok(true)
    }

    /// Whether one more command may wait, if it has to.
    pub fn may_wait(&self, app: &AppState, ask: &Ask, verb: &Verb, args: &Map<String, Value>) -> ApiResult<()> {
        let car = ask.car;
        let waits = self.waiting.get(&car).map_or(0, VecDeque::len);
        let most = if registry::first(verb.name, args) { WAITING_ALL } else { WAITING };
        if registry::pi_only(verb, args) || waits < most || !self.running(car, app.now()) {
            return Ok(());
        }
        let said = "Several commands are waiting for this car already. Wait for one of them, then try again.";
        let busy = ApiError::conflict("busy", said);
        // (F.1: a driver is not told what another account does)
        let (who, slug) = (ask.by.account(), ids::car(car));
        let mut under_way = self.live.values().filter(|r| r.car == slug && r.in_flight() && !r.waiting);
        let Some(r) = under_way.find(|r| r.origin != Origin::System && !pi_only(r)) else { return Err(busy) };
        let told = r.account == Some(who) || Person::of(app, who).is_some_and(|p| p.who(car).admin);
        Err(if told { busy.with("verb", r.verb.clone()) } else { busy })
    }

    /// Takes a command somebody pressed: sends it, or lets it wait for the one before it. `None`: the Pi is not there.
    pub fn press(&mut self, app: &AppState, car: CarId, mut row: Row, p: Pressed) -> ApiResult<Option<Row>> {
        let (verb, args, now) = (p.verb(), p.args().clone(), app.now());
        let wait = !registry::pi_only(verb, &args) && (self.running(car, now) || self.waiting.contains_key(&car));
        if !wait {
            confirm::baseline(app, car, &mut row);
            let sent = self.send(app, car, verb, &args, row, p.cc.clone())?;
            if let Some(row) = &sent {
                self.sent.insert(row.id.clone(), Waiting { row: row.clone(), pressed: p, at_ms: now });
            }
            return Ok(sent);
        }
        self.may_wait(app, &p.ask, verb, &args)?;
        row.id = store::new_id(now)?;
        fill(&mut row, car, verb, &args, now);
        row.waiting = true;
        // (its end at the latest; the true one once it is sent)
        row.exec_deadline_ms += WAIT_MS;
        self.changed(app, &row)?;
        let first = registry::first(verb.name, &args);
        let all = self.waiting.entry(car).or_default();
        let mut undone = Vec::new();
        if first {
            let (gone, stay): (Vec<_>, Vec<_>) = all.drain(..).partition(|w| undone_by(verb, &args, &w.row));
            (*all, undone) = (stay.into(), gone);
        }
        let at = if first { all.iter().take_while(|w| w.first()).count() } else { all.len() };
        all.insert(at, Waiting { row: row.clone(), pressed: p, at_ms: now });
        for w in undone {
            self.superseded(app, w.row)?;
        }
        if let Err(e) = self.end_motion(app, car, verb, &args) {
            // (the stop waits for it all the same)
            trouble(&ids::car(car), &e);
        }
        self.go_on(app, car);
        Ok(Some(self.row(app, car, &row.id)?.unwrap_or(row)))
    }

    /// A stop was pressed while the trunk or the bed cover is told to move: the Pi ends that command first, as it takes
    /// no other while it works on one. What became of it is what the Pi says (the car may have had it), and the stop goes
    /// out after that in any case.
    fn end_motion(&mut self, app: &AppState, car: CarId, stop: &Verb, args: &Map<String, Value>) -> ApiResult<()> {
        if !matches!(stop.name, "trunk-stop" | "tonneau") || !registry::first(stop.name, args) {
            return Ok(());
        }
        let slug = ids::car(car);
        let under_way = |r: &&Row| r.car == slug && r.in_flight() && !r.waiting && undone_by(stop, args, r);
        // (a stop is no motion)
        let moves = |r: &&Row| registry::row(&r.verb).is_some_and(|v| !registry::first(v.name, &r.args));
        let sent: Vec<String> =
            self.live.values().filter(under_way).filter(moves).map(|r| r.wire_id().to_string()).collect();
        let Some(l) = self.links.get_mut(&car).filter(|_| !sent.is_empty()) else { return Ok(()) };
        l.rec.owed.ids.extend(sent);
        l.rec.owed.at_ms = app.now();
        // (one that can't be written down is sent all the same)
        let wrote = self.save_link(app, car);
        wrote.and(self.settle_owed(app, car))
    }

    /// Ends a command that nothing was done with, as a later press took its place.
    fn superseded(&mut self, app: &AppState, mut gone: Row) -> ApiResult<()> {
        (gone.status, gone.code, gone.waiting) = ("cancelled".into(), Some("cancelled".into()), false);
        gone.msg = Some("It was not sent: a later press took its place.".into());
        gone.cancel_why = Some("superseded".into());
        self.changed(app, &gone)?;
        self.audit_row(app, "car-command-cancelled", &gone, "not sent, as a later command took its place.");
        Ok(())
    }

    /// Sends what waits for a car, as long as nothing else of it runs: each is looked at again first, and one whose
    /// press is too long ago is not sent.
    pub fn go_on(&mut self, app: &AppState, car: CarId) {
        loop {
            let now = app.now();
            let running = self.running(car, now);
            let Some(all) = self.waiting.get_mut(&car) else { return };
            let late = all.iter().position(|w| now.saturating_sub(w.at_ms) >= WAIT_MS);
            let next = match late {
                Some(i) => all.remove(i),
                None if running => None,
                None => all.pop_front(),
            };
            if all.is_empty() {
                self.waiting.remove(&car);
            }
            let Some(mut w) = next else { return };
            let gone = if late.is_some() {
                let said = "Another command took too long, so this one was not sent. Press again if you still want it.";
                Some(("waited_too_long".to_string(), said.to_string()))
            } else {
                match self.go(app, car, &mut w) {
                    Ok(true) => {
                        self.sent.insert(w.row.id.clone(), w);
                        continue;
                    }
                    Ok(false) => {
                        self.waiting.entry(car).or_default().push_front(w);
                        return;
                    }
                    Err(e) => Some((e.code.to_string(), e.message.to_string())),
                }
            };
            if let Some((code, said)) = gone {
                self.not_sent(app, &mut w.row, &code, &said);
            }
        }
    }

    /// Sends one that waited. `false`: not yet (the Pi is not there for a moment, or its minute is full).
    fn go(&mut self, app: &AppState, car: CarId, w: &mut Waiting) -> ApiResult<bool> {
        if self.minute(app, car).is_some_and(|(left, _)| left == 0) && !w.first() {
            return Ok(false);
        }
        let cc = match w.pressed.ready(app, self) {
            Err(e) if e.code == "pi_offline" => return Ok(false),
            cc => cc?,
        };
        confirm::baseline(app, car, &mut w.row);
        let args = w.pressed.args().clone();
        if self.send(app, car, w.pressed.verb(), &args, w.row.clone(), cc)?.is_some() {
            return Ok(true);
        }
        // (it was taken out of the store again)
        self.keep(app, &w.row)?;
        Ok(false)
    }

    /// The end of a command that waited and was not sent.
    fn not_sent(&mut self, app: &AppState, row: &mut Row, code: &str, said: &str) {
        (row.status, row.code, row.waiting) = ("failed".into(), Some(code.into()), false);
        (row.msg, row.final_ms) = (Some(said.into()), Some(app.now()));
        if let Err(e) = self.changed(app, row) {
            trouble(&row.car, &e);
        }
        self.audit_row(app, "car-command-failed", row, &format!("not sent: {}.", words::why(code)));
    }

    /// Looks for the effect of the commands that are done.
    pub fn confirm(&mut self, app: &AppState) -> ApiResult<()> {
        for mut row in self.live.values().filter(|r| confirm::looked_at(r)).cloned().collect::<Vec<_>>() {
            let Some(car) = ids::parse_car(&row.car) else { continue };
            let status = self.links.get(&car).and_then(|l| l.status.as_ref()).map(|s| (&s.v, s.recv_ms));
            let seen = row.can_at;
            match confirm::look(app, car, &mut row, status) {
                Some(l) => {
                    let same = row.confirm == l.confirm;
                    (row.confirm, row.looking) = (l.confirm, l.looking);
                    let kept = if same { self.keep(app, &row) } else { self.changed(app, &row) };
                    if let Err(e) = kept {
                        trouble(&row.car, &e);
                    }
                }
                None if row.can_at != seen => {
                    self.live.insert(row.id.clone(), row);
                }
                None => {}
            }
        }
        Ok(())
    }

    // ---- off

    /// [`rights_changed`].
    fn rights(&mut self, app: &AppState) -> ApiResult<()> {
        if self.links.is_empty() && self.live.is_empty() && self.tests.is_empty() {
            return Ok(());
        }
        let e = app.service::<Engine>()?;
        let (s, pairings, now) = (settings::load(&e)?, pairing::load(&e)?, app.now());
        self.tests.retain(|_, r| now.saturating_sub(r.final_ms.unwrap_or(0)) < TEST_MS);
        let mut gone: BTreeMap<CarId, Vec<Row>> = BTreeMap::new();
        let under_way = self.live.values().filter(|r| r.in_flight() && r.origin != Origin::System);
        let mut unsent = Vec::new();
        for row in under_way.chain(self.tests.values()) {
            let Some(car) = ids::parse_car(&row.car) else { continue };
            let paired = pairings.cars.get(&row.car).and_then(|p| p.paired.as_ref());
            let verified = paired.is_some_and(|p| p.state == PairState::Verified);
            let flag = row.origin != Origin::Schedule || s.cars.get(&row.car).is_some_and(|c| c.schedules);
            let who = row.account.and_then(|a| Person::of(app, a));
            // (a heating test is of the group of the climate, and sent from the Schedules tab: it needs that too)
            let sched = is_schedule_verb(&row.verb);
            let may = |p: Person| {
                perm::may(&s, p.who(car), &row.car, verified, &row.verb, &row.args, now).is_ok()
                    && (!sched || perm::may_view_sched(&s, p.who(car), &row.car, now))
            };
            if !flag || !who.is_some_and(may) {
                let mut row = row.clone();
                let why = if !verified {
                    "pairing"
                } else if !s.enabled || !s.cars.get(&row.car).is_some_and(perm::Car::on) {
                    "control_off"
                } else {
                    "permission"
                };
                row.cancel_why = Some(why.into());
                if row.waiting {
                    unsent.push((car, row));
                } else {
                    gone.entry(car).or_default().push(row);
                }
            }
        }
        // (the Pi knows nothing of one that only waits)
        for (car, mut row) in unsent {
            if let Some(all) = self.waiting.get_mut(&car) {
                all.retain(|w| w.row.id != row.id);
                if all.is_empty() {
                    self.waiting.remove(&car);
                }
            }
            (row.status, row.code, row.waiting) = ("cancelled".into(), Some("cancelled".into()), false);
            row.msg = Some("It was not sent: it may not run any more.".into());
            if let Err(e) = self.changed(app, &row) {
                trouble(&row.car, &e);
            }
            self.audit_row(app, "car-command-cancelled", &row, "not sent, as it may not run any more.");
        }
        // what the Pis are owed, written down first (a car turned off: everything at its Pi ends, whatever is known of
        // it here)
        let mut owed = Vec::new();
        for (car, l) in &mut self.links {
            let on = s.enabled && s.cars.get(&ids::car(*car)).is_some_and(perm::Car::on);
            let (off, rows) = (l.rec.on && !on, gone.get(car));
            if l.rec.on == on && rows.is_none() {
                continue;
            }
            l.rec.on = on;
            if off || rows.is_some() {
                if off {
                    // (one that went out for an earlier turn-off says nothing of what ran since)
                    l.cancelling = None;
                }
                l.rec.owed.all |= off;
                l.rec.owed.ids.extend(rows.into_iter().flatten().map(|r| r.wire_id().to_string()));
                l.rec.owed.at_ms = now;
            }
            owed.push(*car);
        }
        for car in owed {
            // (one that can't be written down is sent all the same)
            let wrote = self.save_link(app, car);
            if let Err(e) = wrote.and(self.settle_owed(app, car)) {
                trouble(&ids::car(car), &e);
            }
        }
        for (car, rows) in gone {
            let sent = self.links.get(&car).and_then(|l| l.cancelling.as_ref()).filter(|c| c.conn == self.conn(car));
            let told = match self.leaving.get(&car) {
                Some(told) => *told,
                None => sent.is_some_and(|c| c.all || rows.iter().all(|r| c.ids.contains(r.wire_id()))),
            };
            let more = match (told, self.links.contains_key(&car)) {
                (true, _) => "",
                (false, true) => " The Sentry USB could not be told yet: it may still happen.",
                (false, false) => " The Sentry USB could not be told: it may still happen.",
            };
            for mut row in rows {
                if self.tests.remove(&row.id).is_some() {
                    let said = format!("the heating it started ends, as it may not run any more.{more}");
                    self.audit_row(app, "car-command-cancelled", &row, &said);
                    continue;
                }
                (row.status, row.code) = ("cancelled".into(), Some("cancelled".into()));
                row.cancel_told = Some(told);
                self.ended_here(car, &row, now);
                // (one that can't be written down is looked at again)
                if let Err(e) = self.changed(app, &row) {
                    trouble(&row.car, &e);
                    continue;
                }
                let said = format!("cancelled, as it may not run any more.{more}");
                self.audit_row(app, "car-command-cancelled", &row, &said);
            }
        }
        Ok(())
    }

    /// Tells a car's Pi what is cancelled, as long as it did not say that it knows ([`store::Owed`]): at once when it
    /// can take it, again on each new connection and after a while. After [`OWED_MS`] there is nothing left to end.
    pub fn settle_owed(&mut self, app: &AppState, car: CarId) -> ApiResult<()> {
        let (now, conn, there) = (app.now(), self.conn(car), self.reachable(app, car));
        let Some(l) = self.links.get_mut(&car).filter(|l| !l.rec.owed.none()) else { return Ok(()) };
        if now.saturating_sub(l.rec.owed.at_ms) >= OWED_MS {
            (l.rec.owed, l.cancelling) = Default::default();
            return self.save_link(app, car);
        }
        // (one that connects just now, which the broker has not told of here: its first status comes next. Sent twice, a
        // cancel of everything could end what was sent in between)
        if !there || conn.is_none() {
            return Ok(());
        }
        let all = l.rec.owed.all;
        let ids = l.rec.owed.ids.iter().take(if all { 0 } else { CANCEL_IDS }).cloned().collect::<BTreeSet<_>>();
        let mut tries = 0;
        if let Some(c) = l.cancelling.as_ref().filter(|c| c.conn == conn && (c.all || (!all && ids.is_subset(&c.ids))))
        {
            tries = c.tries + 1;
            if now < c.at_ms + again_after(c.tries) {
                return Ok(());
            }
        }
        let args = if all { ("all".to_string(), json!(true)) } else { ("ids".to_string(), json!(ids)) };
        if let Some(id) = self.system(app, car, "cancel", Map::from_iter([args]), "sys", None)?
            && let Some(l) = self.links.get_mut(&car)
        {
            l.cancelling = Some(Cancelling { id, conn, at_ms: now, all, ids, tries });
        }
        Ok(())
    }

    /// The Pi carried out a cancel: what it was about is owed no more.
    pub fn cancelled(&mut self, app: &AppState, car: CarId, id: &str) -> ApiResult<()> {
        let Some(l) = self.links.get_mut(&car) else { return Ok(()) };
        let Some(c) = l.cancelling.take_if(|c| c.id == id) else { return Ok(()) };
        let owed = &mut l.rec.owed;
        let mut told = BTreeSet::new();
        if !c.all {
            (told, owed.ids) = std::mem::take(&mut owed.ids).into_iter().partition(|i| c.ids.contains(i));
        } else if owed.at_ms <= c.at_ms {
            told = std::mem::take(owed).ids;
        }
        self.save_link(app, car)?;
        for id in told {
            if let Some(mut row) = self.sent_row(app, car, &id)?.filter(|r| r.cancel_told == Some(false)) {
                row.cancel_told = Some(true);
                self.changed(app, &row)?;
            }
        }
        self.settle_owed(app, car)
    }

    // ---- sending

    /// [`system`].
    pub fn system(
        &mut self,
        app: &AppState,
        car: CarId,
        verb: &str,
        args: Map<String, Value>,
        actor: &str,
        cc: Option<Cc>,
    ) -> ApiResult<Option<String>> {
        let verb = registry::row(verb).filter(|v| v.group == Group::System);
        let verb = verb.ok_or_else(|| ApiError::server("not a system verb"))?;
        if self.link(app, car)?.is_none() || !self.reachable(app, car) {
            return Ok(None);
        }
        let row = Row { origin: Origin::System, actor: actor.to_string(), ..Row::default() };
        Ok(self.send(app, car, verb, &args, row, cc)?.map(|r| r.id))
    }

    /// D.3: numbered, signed, kept, and handed to the broker for the pinned login alone. `None`: the Pi was not there
    /// after all, and nothing is kept of it.
    pub fn send(
        &mut self,
        app: &AppState,
        car: CarId,
        verb: &'static Verb,
        args: &Map<String, Value>,
        mut row: Row,
        cc: Option<Cc>,
    ) -> ApiResult<Option<Row>> {
        let own = row.origin == Origin::System;
        if !own {
            // (what is owed goes first: after this one, it would end this one too)
            self.settle_owed(app, car)?;
        }
        let e = app.service::<Engine>()?;
        let slug = ids::car(car);
        let l = self.links.get(&car).ok_or_else(pairing::not_paired)?;
        let (Some(login), Some(b)) = (l.login.clone(), broker_of(app)) else { return Ok(None) };
        let (vin_h, sm_kid) = (l.paired.vin_h.clone(), l.paired.sm_kid.clone());
        let now = app.now();
        if row.id.is_empty() {
            row.id = store::new_id(now)?;
        }
        fill(&mut row, car, verb, args, now);
        let hours = &mut self.hours;
        let sent = app.control_keys.with_next_seq(&slug, |key, seq| -> ApiResult<bool> {
            if key.kid() != sm_kid {
                return Err(pairing::needs_repair());
            }
            row.seq = seq;
            let req = Req {
                v: 1,
                car: slug.clone(),
                vin_h,
                id: row.wire_id().to_string(),
                seq,
                verb: row.verb.clone(),
                args: args.clone(),
                tier: row.tier,
                issued_ms: row.issued_ms,
                exec_deadline_ms: row.exec_deadline_ms,
                actor: row.actor.clone(),
                idem: row.idem.clone(),
                cc,
            };
            let sealed = Bytes::from(key.seal(Kind::Req, &req.to_bytes()));
            store::put(e.db(), hours, &row)?;
            // (a later try has an id of its own at the Pi, in its answer and in its log: kept, so that it is found by it)
            let of = row.sent_as.as_ref().map(|id| Row {
                id: id.clone(),
                car: slug.clone(),
                origin: Origin::System,
                verb: row.verb.clone(),
                status: "again".into(),
                try_of: Some(row.id.clone()),
                issued_ms: now,
                sent_ms: now,
                seq,
                at_ms: now,
                ..Row::default()
            });
            if let Some(one) = &of {
                store::put(e.db(), hours, one)?;
            }
            let to = b.publish_internal_qos(&Kind::Req.topic(&slug), sealed, 1, false, Some(&login));
            if to.subscribers == 0 {
                for id in std::iter::once(&row.id).chain(&row.sent_as) {
                    store::remove(e.db(), hours, &slug, id)?;
                }
            }
            Ok(to.subscribers > 0)
        })??;
        if !sent {
            return Ok(None);
        }
        self.went.went(&slug, now);
        self.due.insert(row.id.clone(), row.exec_deadline_ms);
        self.live.insert(row.id.clone(), row.clone());
        if !own
            && let Some(l) = self.links.get_mut(&car)
            && std::mem::take(&mut l.rec.owed.all)
            && let Err(e) = self.save_link(app, car)
        {
            // (the command is on its way: not an error of it)
            trouble(&slug, &e);
        }
        self.tell(app, &row);
        Ok(Some(row))
    }
}
