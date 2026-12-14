//! The car's and the Pi's own schedules, mirrored (docs/car-control.md, S): what the Sentry USB says in its signed
//! `sched` messages, shown as it is and never changed here.
//!
//! - **The mirror** ([`List`]) is the last list the Pi signed, whole. Nothing is merged, invented or kept beside it, and
//!   it is never sent anywhere: an edit is a command of its own ([`commands`]), and what the list shows changes only with
//!   the Pi's next message.
//! - **Taken in** by [`received`]: checked as any message of the Pi (G.6: its login, its topic, the pinned key, the car,
//!   the schema), then by its numbers (S.4, [`carlink::sched::mirror_action`]): an older or repeated one is dropped, one
//!   that contradicts what came before is ignored and said ([`notices`]).
//! - **Kept** as one record per car in the database's store [`NS`]: the bytes as signed (checked again with the pinned
//!   key each time they are read, so at every start too), the highest `n` and `ver`, the last [`VERSIONS`] versions and
//!   how the edits ended, all written together. The record names the pairing it is of: one of another pairing counts as
//!   none. [`settle_up`] removes what may not be kept any more (unpaired, paired again, another key, a repair needed:
//!   all of it; the schedules, the car or car control turned off: the list alone) and takes the list back from what the
//!   broker still holds once they are on again. Nothing is kept before a car is paired.
//! - **Edits under way** ([`pending`]) are the command service's rows; whether the list shows them is decided here, with
//!   each list taken in. However one ends, nothing is sent.

pub mod commands;
pub(crate) mod link;
pub mod pending;
mod view;

use super::pairing::{self, PairState, Paired};
use super::perm::{self, Control, Who};
use super::settings;
use crate::broker::InternalMsg;
use crate::ctx::{Viewer, audit_details, target};
use crate::events::Event;
use crate::resources::mqtt_broker::{self as broker, BrokerService};
use crate::resources::notices::Notice;
use crate::{ApiError, ApiResult, AppState, ids};
use axum::Router;
use base64::Engine as _;
use carlink::envelope::{self, Kind};
use carlink::keys::{Side, check_public, parse_key_text};
use carlink::registry::Group;
use carlink::sched::{Mirror, MirrorAction, check_sched, mirror_action};
use engine::Engine;
use model::CarId;
use pending::{Outcome, Row};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The namespace of the database's key/value store (a record per car, `c1`). A plain export leaves it out: the signed
/// messages name the car by its VIN's hash, as the pairings do.
pub const NS: &str = "car-sched";
/// The versions of a car's list kept.
pub const VERSIONS: usize = 100;
/// The Pi is online while its last status is at most this old (D.7).
pub const FRESH_MS: u64 = 75_000;
/// A message that contradicts what came before is said at most this often, and shown to admins this long after.
const CONFLICT_SAID_MS: u64 = 10 * 60_000;
const CONFLICT_SHOWN_MS: u64 = 7 * 86_400_000;
/// How far back the commands' rows are looked at.
const ROWS_MS: u64 = 86_400_000;
/// The warm-up's status goes to the open pages at most this often.
const WARM_EVERY: Duration = Duration::from_secs(5);

pub fn routes() -> Router<AppState> {
    Router::new().merge(view::routes()).merge(commands::routes())
}

/// What this part keeps in memory (`Inner::control_sched`).
#[derive(Default)]
pub struct Scheds {
    /// One change of the records at a time. Taken after the settings' lock, never before it.
    records: Mutex<()>,
    heard: Mutex<HashMap<CarId, Heard>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// A car's last verified status, as far as it matters here.
#[derive(Debug, Clone, Default)]
struct Heard {
    /// The login it came from: another pairing's says nothing.
    login: String,
    recv_ms: u64,
    ble: String,
    control_on: bool,
    warmup: Option<Value>,
    verbs: Vec<String>,
    /// How many statuses in a row named a newer list than the one here.
    behind: u32,
    /// The warm-up as the pages were sent it, and when.
    sent: Option<(Value, Instant)>,
    /// A change waits for [`WARM_EVERY`].
    due: bool,
}

// ---- the list

/// The Pi's list as it sent it.
#[derive(Debug, Clone, PartialEq)]
pub struct List {
    pub n: u64,
    pub ver: u64,
    pub origin: String,
    pub at_ms: u64,
    pub pi_ms: u64,
    pub shared: bool,
    pub tz: String,
    pub car_read: Option<Value>,
    pub items: Vec<Value>,
    pub pi_invalid: Option<u64>,
    /// When it came (this server's clock).
    pub recv_ms: u64,
}

impl List {
    /// Of a payload that passed [`check_sched`].
    fn read(m: &Map<String, Value>, recv_ms: u64) -> Option<List> {
        let int = |k: &str| m.get(k)?.as_u64();
        let text = |k: &str| m.get(k)?.as_str().map(str::to_string);
        Some(List {
            n: int("n")?,
            ver: int("ver")?,
            origin: text("origin")?,
            at_ms: int("at_ms")?,
            pi_ms: int("pi_ms")?,
            shared: m.get("shared")?.as_bool()?,
            tz: text("tz")?,
            car_read: m.get("car_read").filter(|v| !v.is_null()).cloned(),
            items: m.get("items")?.as_array()?.clone(),
            pi_invalid: int("pi_invalid"),
            recv_ms,
        })
    }

    pub fn item(&self, id: &str) -> Option<&Map<String, Value>> {
        self.items.iter().filter_map(Value::as_object).find(|i| i.get("id").and_then(Value::as_str) == Some(id))
    }

    /// When the Pi last read every list of the car (its clock).
    pub fn car_ok_ms(&self) -> Option<u64> {
        self.car_read.as_ref()?.get("ok_ms")?.as_u64()
    }

    /// The same on this server's clock (S.4): by how long before the message the read was.
    pub fn as_of_ms(&self) -> Option<u64> {
        Some(self.recv_ms.saturating_sub(self.pi_ms.saturating_sub(self.car_ok_ms()?)))
    }
}

fn id_of(item: &Value) -> &str {
    item.get("id").and_then(Value::as_str).unwrap_or("")
}

// ---- the record

/// A car's record in [`NS`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Record {
    /// The pairing it is of.
    login: String,
    pi_kid: String,
    pinned_ms: u64,
    last_n: u64,
    last_ver: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    stored: Option<Signed>,
    /// Whether the Pi shared its schedules as last known.
    shared: Option<bool>,
    /// Oldest first.
    versions: Vec<Version>,
    /// Command id -> how its edit ended, and when.
    settled: BTreeMap<String, (Outcome, u64)>,
    conflict_ms: Option<u64>,
}

/// A message as the Pi signed it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Signed {
    raw: String,
    recv_ms: u64,
}

/// What a version of the list changed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Version {
    ver: u64,
    origin: String,
    at_ms: u64,
    /// The first list here: what it changed is not known.
    first: bool,
    added: Vec<String>,
    changed: Vec<String>,
    removed: Vec<String>,
    /// Item id -> its name, of those named above that have one.
    names: BTreeMap<String, String>,
    /// Item id -> what is told of it ([`details`]); none in a version kept before there were any.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    details: BTreeMap<String, Value>,
    /// The account whose edit made it.
    #[serde(skip_serializing_if = "Option::is_none")]
    by: Option<String>,
}

impl Version {
    /// `before`: the list it replaces (`None`: not known).
    fn of(list: &List, before: Option<&List>) -> Version {
        let mut v = Version {
            ver: list.ver,
            origin: list.origin.clone(),
            at_ms: list.at_ms,
            first: before.is_none(),
            ..Version::default()
        };
        let Some(before) = before else { return v };
        let names = &mut v.names;
        let mut name = |i: &Value| {
            if let Some(n) = i.get("name").and_then(Value::as_str) {
                names.insert(id_of(i).to_string(), n.to_string());
            }
            id_of(i).to_string()
        };
        for i in &list.items {
            let Some(item) = i.as_object() else { continue };
            match before.item(id_of(i)) {
                None => {
                    v.details.insert(id_of(i).to_string(), details(None, item));
                    v.added.push(name(i));
                }
                Some(was) if item != was => {
                    v.details.insert(id_of(i).to_string(), details(Some(was), item));
                    v.changed.push(name(i));
                }
                Some(_) => {}
            }
        }
        for i in before.items.iter().filter(|i| list.item(id_of(i)).is_none()) {
            if let Some(item) = i.as_object() {
                v.details.insert(id_of(i).to_string(), details(None, item));
            }
            v.removed.push(name(i));
        }
        v
    }
}

/// What a version tells of one of its items: its times (`at`), and of a changed one the fields that changed, before
/// (`was`) and after (`now`). A position is never in it, only that the place is another one (`moved`).
fn details(was: Option<&Map<String, Value>>, item: &Map<String, Value>) -> Value {
    const COMMON: [&str; 7] = ["id", "type", "ver", "origin", "at_ms", "lat", "lon"];
    let at = ["start", "end", "precondition_time", "minutes"]
        .into_iter()
        .filter_map(|k| Some((k.to_string(), item.get(k).filter(|v| !v.is_null())?.clone())))
        .collect::<Map<_, _>>();
    let mut out = json!({ "at": at });
    let Some(was) = was else { return out };
    let get = |m: &Map<String, Value>, k: &str| m.get(k).cloned().unwrap_or(Value::Null);
    let keys: BTreeSet<&String> = was.keys().chain(item.keys()).collect();
    let keys = keys.into_iter().filter(|k| !COMMON.contains(&k.as_str()) && get(was, k) != get(item, k));
    let (mut before, mut after) = (Map::new(), Map::new());
    for k in keys {
        before.insert(k.clone(), get(was, k));
        after.insert(k.clone(), get(item, k));
    }
    (out["was"], out["now"]) = (Value::Object(before), Value::Object(after));
    if ["lat", "lon"].iter().any(|k| get(was, k) != get(item, k)) {
        out["moved"] = json!(true);
    }
    out
}

impl Record {
    fn new(p: &Paired) -> Record {
        Record { login: p.login.clone(), pi_kid: p.pi_kid.clone(), pinned_ms: p.pinned_ms, ..Record::default() }
    }

    fn is_of(&self, p: &Paired) -> bool {
        (&self.login, &self.pi_kid, self.pinned_ms) == (&p.login, &p.pi_kid, p.pinned_ms)
    }

    /// Decides what the list can tell of the edits, and notes whose the versions are; the commands that ended by it.
    fn settle(&mut self, rows: &[Row], list: Option<&List>, now: u64) -> Vec<(String, String)> {
        let mut done = Vec::new();
        for r in rows {
            if r.status == "done"
                && pending::is_edit(&r.verb)
                && let Some(s) = r.sched.as_ref().filter(|s| s.read_back)
            {
                self.made_by(s.ver, &r.account);
            }
            if self.settled.contains_key(&r.id) {
                continue;
            }
            let Some(o) = pending::decide(r, list, now) else { continue };
            if o == Outcome::Saved
                && let Some(ver) = pending::item_of(r).and_then(|id| list?.item(id)?.get("ver")?.as_u64())
            {
                self.made_by(ver, &r.account);
            }
            self.settled.insert(r.id.clone(), (o, now));
            done.push((r.id.clone(), r.account.clone()));
        }
        done
    }

    /// How those of `done` ended.
    fn ends_of(&self, done: &[(String, String)]) -> Vec<(String, Outcome)> {
        done.iter().filter_map(|(id, _)| Some((id.clone(), self.settled.get(id)?.0))).collect()
    }

    fn made_by(&mut self, ver: u64, account: &str) {
        if let Some(v) = self.versions.iter_mut().find(|v| v.ver == ver && v.origin == "sm") {
            v.by.get_or_insert_with(|| account.to_string());
        }
    }
}

fn db_error(what: &str, e: impl std::fmt::Display) -> ApiError {
    ApiError::server(format!("{what} a car's schedules: {e}"))
}

/// The car's record of this pairing (a new one when there is none, or only another pairing's).
fn read_record(e: &Engine, slug: &str, p: &Paired) -> ApiResult<Record> {
    let Some(bytes) = e.db().kv().get(NS, slug).map_err(|e| db_error("reading", e))? else {
        return Ok(Record::new(p));
    };
    match serde_json::from_slice::<Record>(&bytes) {
        Ok(r) if r.is_of(p) => Ok(r),
        Ok(_) => Ok(Record::new(p)),
        Err(e) => {
            tracing::error!("car control: what is kept of {slug}'s schedules can't be read, so it counts as none: {e}");
            Ok(Record::new(p))
        }
    }
}

fn write_record(e: &Engine, slug: &str, r: &Record) -> ApiResult<()> {
    let bytes = serde_json::to_vec(r).map_err(|e| db_error("saving", e))?;
    e.db().kv().put(NS, slug, &bytes).map_err(|e| db_error("saving", e))
}

/// The list a record keeps, its signature checked again (`None`: none, or one the pinned key did not sign).
fn list_of(r: &Record, slug: &str, p: &Paired) -> Option<List> {
    let s = r.stored.as_ref()?;
    let raw = base64::engine::general_purpose::STANDARD.decode(&s.raw).ok()?;
    List::read(&open(&raw, slug, p).ok()?, s.recv_ms)
}

/// What the Pi of `p` signed as its list: every check of G.6 but the login's. Otherwise why it is dropped.
fn open(raw: &[u8], slug: &str, p: &Paired) -> Result<Map<String, Value>, &'static str> {
    let key = parse_key_text(Side::Pi, &p.pi_pub).and_then(|k| check_public(&k)).map_err(|_| "no_key")?;
    let m = envelope::open(Kind::Sched, raw, &p.pi_kid, &key).map_err(|d| d.code())?.value;
    let is = |k: &str, v: &str| m.get(k).and_then(Value::as_str) == Some(v);
    if !is("car", slug) {
        return Err("wrong_car");
    }
    if !is("vin_h", &p.vin_h) {
        return Err("wrong_vin_h");
    }
    if !is("pi_kid", &p.pi_kid) {
        return Err("wrong_kid");
    }
    // (a name it lets through has no control or direction character and at most 40 characters)
    check_sched(&m).map_err(|_| "bad_schema")?;
    Ok(m)
}

/// Whether the car's list is kept here: car control, the car and its schedules are on. Also while a car turned itself
/// off (`auto_off`): the tab shows the list then too ([`perm::may_view_sched`]).
fn kept(s: &Control, slug: &str) -> bool {
    s.enabled && s.cars.get(slug).is_some_and(|c| c.enabled && c.groups.contains(Group::Schedules.name()))
}

/// The car's pairing when its messages count (not one that needs a repair).
fn usable(p: Option<Paired>) -> Option<Paired> {
    p.filter(|p| p.state != PairState::NeedsRepair)
}

/// A car's pairing, record and list, for a look.
struct Seen {
    paired: Option<Paired>,
    record: Record,
    list: Option<List>,
}

fn look(app: &AppState, car: CarId) -> ApiResult<Seen> {
    let e = app.service::<Engine>()?;
    let paired = pairing::paired(app, car)?;
    let Some(p) = usable(paired.clone()) else {
        return Ok(Seen { paired, record: Record::default(), list: None });
    };
    let slug = ids::car(car);
    let record = read_record(&e, &slug, &p)?;
    let list = list_of(&record, &slug, &p);
    Ok(Seen { paired, record, list })
}

// ---- taking in

/// What became of a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Took {
    /// The car's list now.
    Shown,
    /// Only its numbers noted: the car's schedules are off here.
    Noted,
    /// Contradicts what came before (S.4): ignored, and said.
    Conflict,
    /// Dropped, and why (`bad_signature`, `wrong_login`, `old`...).
    Dropped(&'static str),
}

/// Takes in a message of a car's `sched` topic, as the broker handed it over (a kept one among them: it is checked like
/// any other). The command service's reader calls it for each, holding none of its locks; what a failed signature means
/// for the pairing is its to say.
pub async fn received(app: &AppState, m: InternalMsg) -> ApiResult<Took> {
    app.blocking(move |app| {
        let Some(car) = car_of_topic(&m.topic) else { return Ok(Took::Dropped("wrong_type")) };
        let e = app.service::<Engine>()?;
        let (rows, mut ends) = (commands::rows(app, car), Vec::new());
        let took = {
            let _one = lock(&app.control_sched.records);
            take(app, &e, car, &m, &rows, &mut ends)?
        };
        commands::seen(app, car, &ends);
        Ok(took)
    })
    .await
}

fn topic(slug: &str) -> String {
    Kind::Sched.topic(slug)
}

fn car_of_topic(t: &str) -> Option<CarId> {
    ids::parse_car(t.split('/').nth(1)?).filter(|c| topic(&ids::car(*c)) == t)
}

/// The broker's login of a pairing.
fn login_id(e: &Engine, p: &Paired) -> ApiResult<Option<String>> {
    let logins = broker::load(e)?.map(|b| b.logins).unwrap_or_default();
    Ok(logins.into_iter().find(|l| l.is_carlink() && !l.disabled && l.username == p.login).map(|l| l.id))
}

/// The caller holds [`Scheds::records`]. `ends`: how the commands ended that the list decides are added to it.
fn take(
    app: &AppState,
    e: &Engine,
    car: CarId,
    m: &InternalMsg,
    rows: &[Row],
    ends: &mut Vec<(String, Outcome)>,
) -> ApiResult<Took> {
    let slug = ids::car(car);
    let Some(p) = usable(pairing::paired(app, car)?) else { return Ok(Took::Dropped("not_paired")) };
    if !app.car_exists(car) || login_id(e, &p)?.as_ref() != Some(&m.login_id) {
        return Ok(Took::Dropped("wrong_login"));
    }
    let payload = match open(&m.payload, &slug, &p) {
        Ok(v) => v,
        Err(why) => return Ok(Took::Dropped(why)),
    };
    let Some(list) = List::read(&payload, m.recv_ms) else { return Ok(Took::Dropped("bad_schema")) };
    let keep = kept(&settings::load(e)?, &slug);
    let mut r = read_record(e, &slug, &p)?;
    let before = list_of(&r, &slug, &p);
    let mirror = Mirror {
        last_n: r.last_n,
        last_ver: r.last_ver,
        stored: before.as_ref().map(|l| (l.shared, l.tz.clone(), l.items.clone())),
    };
    let now = app.now();
    match mirror_action(&mirror, list.n, list.ver, list.shared, &list.tz, &list.items) {
        MirrorAction::Drop => return Ok(Took::Dropped("old")),
        MirrorAction::Conflict => {
            if r.conflict_ms.is_none_or(|t| now >= t.saturating_add(CONFLICT_SAID_MS)) {
                r.conflict_ms = Some(now);
                write_record(e, &slug, &r)?;
                let name = app.car_name(car);
                let said = format!(
                    "Ignored a schedule list of {name}'s Sentry USB: it says version {}, which contradicts version {} \
                     sent before.",
                    list.ver, r.last_ver
                );
                say(app, car, "car-sched-version-conflict", &said, None);
            }
            return Ok(Took::Conflict);
        }
        MirrorAction::Accept => {}
    }
    (r.last_n, r.last_ver) = (list.n, list.ver);
    if !keep {
        r.stored = None;
        write_record(e, &slug, &r)?;
        return Ok(Took::Noted);
    }
    r.stored = Some(Signed { raw: base64::engine::general_purpose::STANDARD.encode(&m.payload), recv_ms: m.recv_ms });
    let new = r.versions.last().is_none_or(|v| v.ver < list.ver);
    if new {
        r.versions.push(Version::of(&list, before.as_ref()));
        let over = r.versions.len().saturating_sub(VERSIONS);
        r.versions.drain(..over);
    }
    let was_shared = r.shared.replace(list.shared);
    r.settled.retain(|_, (_, at)| now < at.saturating_add(ROWS_MS + pending::READ_BACK_MS));
    let done = r.settle(rows, Some(&list), now);
    write_record(e, &slug, &r)?;
    ends.extend(r.ends_of(&done));
    if let Some(h) = lock(&app.control_sched.heard).get_mut(&car) {
        h.behind = 0;
    }

    let name = app.car_name(car);
    if was_shared.is_some_and(|was| was != list.shared) {
        let how = if list.shared { "shares its schedules again" } else { "does not share its schedules any more" };
        say(app, car, "car-sched-sharing-changed", &format!("The Sentry USB of {name} {how}."), None);
    }
    if let Some(v) = r.versions.last().filter(|_| new) {
        say(app, car, "car-sched-mirror-updated", &version_said(&name, v, &list), None);
    }
    publish(app, car, Some(&list), true, done);
    Ok(Took::Shown)
}

fn version_said(car: &str, v: &Version, list: &List) -> String {
    let origin = match v.origin.as_str() {
        "pi" => "set on the Sentry USB",
        "sm" => "set here",
        "app" => "changed in the Tesla app",
        _ => "changed in the car or the Tesla app",
    };
    let named = |ids: &[String]| {
        let one = |id: &String| v.names.get(id).map_or_else(|| id.clone(), |n| format!("{n} ({id})"));
        ids.iter().map(one).collect::<Vec<_>>().join(", ")
    };
    let mut what: Vec<String> = [("added", &v.added), ("changed", &v.changed), ("removed", &v.removed)]
        .into_iter()
        .filter(|(_, ids)| !ids.is_empty())
        .map(|(w, ids)| format!("{w} {}", named(ids)))
        .collect();
    if what.is_empty() {
        what.push(if list.shared { format!("{} items", list.items.len()) } else { "not shared".into() });
    }
    format!("The schedules of {car} are now version {} ({origin}): {}.", v.ver, what.join("; "))
}

/// An audit entry of something the Pi did, or (`by`) of an account's edit. It never fails what it tells of.
fn say(app: &AppState, car: CarId, code: &str, said: &str, by: Option<&str>) {
    let details = audit_details(Some(&target("car", Some(car), "")), said);
    if let Err(e) = app.accounts.audit().record(by, None, code, &details) {
        tracing::error!("car control: the audit log could not record {code}: {e}");
    }
}

/// A row of the schedules' commands changed (its first status, `accepted`, the final, `unknown`, `cancelled`). The
/// command service calls it once the row is saved, holding none of its locks.
pub async fn command_changed(app: &AppState, car: CarId, row: Row) -> ApiResult<()> {
    app.blocking(move |app| {
        let e = app.service::<Engine>()?;
        let one = lock(&app.control_sched.records);
        let Seen { paired, mut record, list } = look(app, car)?;
        let mut ends = Vec::new();
        if usable(paired).is_some() && list.is_some() {
            let was = record.clone();
            let done = record.settle(std::slice::from_ref(&row), list.as_ref(), app.now());
            if record != was {
                write_record(&e, &ids::car(car), &record)?;
            }
            ends = record.ends_of(&done);
        }
        drop(one);
        commands::seen(app, car, &ends);
        if (row.status.as_str(), row.code.as_deref()) == ("refused", Some("changed_on_pi")) {
            let who = ids::parse_account(&row.account).and_then(|id| app.accounts.account(id)).map(|a| a.name);
            let said = conflict_said(&app.car_name(car), pending::item_of(&row), &row.verb);
            say(app, car, "car-sched-edit-conflict", &said, who.as_deref());
        }
        publish(app, car, list.as_ref(), false, vec![(row.id, row.account)]);
        Ok(())
    })
    .await
}

fn conflict_said(car: &str, item: Option<&str>, verb: &str) -> String {
    let item = item.unwrap_or("a schedule");
    format!("Did not change {item} of {car} ({verb}): it changed on the Sentry USB or in the car since it was loaded.")
}

/// A car's verified status came (D.7 `warmup`, `sched_ver`, and how the Pi is). The command service calls it for each,
/// newest last.
pub async fn status_changed(app: &AppState, car: CarId, status: Map<String, Value>, recv_ms: u64) -> ApiResult<()> {
    let (login, ver) = app
        .blocking_reads(move |app| {
            let seen = look(app, car)?;
            Ok((usable(seen.paired).map(|p| p.login), seen.list.map(|l| l.ver)))
        })
        .await?;
    let Some(login) = login else { return Ok(()) };
    let news = {
        let mut all = lock(&app.control_sched.heard);
        let h = all.entry(car).or_default();
        if h.login != login {
            *h = Heard { login, ..Heard::default() };
        }
        h.recv_ms = recv_ms;
        h.ble = status.get("ble").and_then(Value::as_str).unwrap_or_default().to_string();
        h.control_on = status.get("control_on").and_then(Value::as_bool).unwrap_or(false);
        let verbs = status.get("verbs").and_then(Value::as_array);
        h.verbs = verbs.into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
        h.warmup = status.get("warmup").and_then(Value::as_object).map(|w| Value::Object(warmup_shown(w)));
        let was = h.updating();
        let newer = status.get("sched_ver").and_then(Value::as_u64).zip(ver).is_some_and(|(s, v)| s > v);
        h.behind = if newer { h.behind.saturating_add(1) } else { 0 };
        let changed = h.sent.as_ref().map(|s| &s.0) != Some(&h.compared());
        let wait = h.sent.as_ref().map_or(Duration::ZERO, |s| WARM_EVERY.saturating_sub(s.1.elapsed()));
        if (!changed && was == h.updating()) || h.due {
            None
        } else if wait.is_zero() {
            h.sent = Some((h.compared(), Instant::now()));
            Some(wait)
        } else {
            h.due = true;
            Some(wait)
        }
    };
    match news {
        None => {}
        Some(Duration::ZERO) => publish_now(app, car).await?,
        Some(wait) => {
            let app = app.downgrade();
            tokio::spawn(async move {
                tokio::time::sleep(wait).await;
                let Some(app) = app.upgrade() else { return };
                if let Some(h) = lock(&app.control_sched.heard).get_mut(&car) {
                    h.due = false;
                    h.sent = Some((h.compared(), Instant::now()));
                }
                if let Err(e) = publish_now(&app, car).await {
                    tracing::warn!("car control: a warm-up status could not be sent to the open pages: {e}");
                }
            });
        }
    }
    Ok(())
}

async fn publish_now(app: &AppState, car: CarId) -> ApiResult<()> {
    app.blocking_reads(move |app| {
        let list = look(app, car)?.list;
        publish(app, car, list.as_ref(), true, Vec::new());
        Ok(())
    })
    .await
}

impl Heard {
    /// The list here is older than the one the Pi has, said twice: its next message is on its way (S.4).
    fn updating(&self) -> bool {
        self.behind >= 2
    }

    /// What of the warm-up counts as a change (not its reading's age).
    fn compared(&self) -> Value {
        let mut w = self.warmup.clone().unwrap_or(Value::Null);
        if let Some(o) = w.as_object_mut() {
            o.remove("age_ms");
        }
        w
    }
}

/// The warm-up of a status that passed its schema, its fields alone and its words cleaned.
fn warmup_shown(w: &Map<String, Value>) -> Map<String, Value> {
    const FIELDS: [&str; 11] = [
        "state",
        "msg",
        "test",
        "how",
        "pack_min_dc",
        "pack_max_dc",
        "in_window",
        "plugged_in",
        "held",
        "since_ms",
        "age_ms",
    ];
    let of = |k: &str| match w.get(k)? {
        Value::String(s) if k == "msg" => Some((k.to_string(), json!(clean(s)))),
        v => Some((k.to_string(), v.clone())),
    };
    FIELDS.iter().filter_map(|k| of(k)).collect()
}

/// The Pi's words as they are shown (D.6): no control or direction characters, single spaces, at most 200 characters.
fn clean(text: &str) -> String {
    let plain: String = text
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| !c.is_control() && !carlink::registry::is_format_char(*c))
        .collect();
    plain.split(' ').filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ").chars().take(200).collect()
}

// ---- the open pages

/// The `sched` event (G.1): the list as it is now, for who may see it. `news`: the list or the warm-up changed, not only
/// the commands `changed` (id and account).
fn publish(app: &AppState, car: CarId, list: Option<&List>, news: bool, changed: Vec<(String, String)>) {
    let (warmup, updating) = {
        let all = lock(&app.control_sched.heard);
        let h = all.get(&car);
        (h.and_then(|h| h.warmup.clone()), h.is_some_and(Heard::updating))
    };
    let read = list.and_then(|l| l.car_read.as_ref().map(|r| (l, r)));
    let data = json!({
        "car": ids::car(car), "ver": list.map(|l| l.ver), "shared": list.map(|l| l.shared),
        "car_read": read.map(|(l, r)| json!({ "state": r["state"], "as_of_ms": l.as_of_ms() })),
        "warmup_status": warmup, "updating": updating,
    });
    app.events.publish(Event::Sched { car, news, data: Arc::new(data), changed: Arc::new(changed) });
}

/// An [`Event::Sched`] as one stream sends it: `None` for an account that may not see the schedules, or when only
/// another's command changed. `account` and `admin` as they are now; it sees the car.
pub(crate) async fn event_for(
    app: &AppState,
    (account, admin): (accounts::AccountId, bool),
    car: CarId,
    (news, data): (bool, &Value),
    changed: &[(String, String)],
) -> Option<Value> {
    let id = ids::account(account);
    let mine: Vec<&String> = changed.iter().filter(|(_, a)| admin || *a == id).map(|(c, _)| c).collect();
    if !news && mine.is_empty() {
        return None;
    }
    let mut data = data.clone();
    data["pending_changed"] = json!(mine);
    let may = app.blocking_reads(move |app| {
        let s = settings::load(&*app.service::<Engine>()?)?;
        Ok(perm::may_view_sched(&s, Who { id: &id, admin, sees: true }, &ids::car(car), app.now()))
    });
    matches!(may.await, Ok(true)).then_some(data)
}

// ---- what may be kept

/// After a change of the pairings or of car control's settings, and at a start: removes what may not be kept any more,
/// and takes the list back from what the broker holds where it may be kept and is not there. A second run changes
/// nothing. The caller holds the settings' lock. A failure is logged: a record of another pairing
/// counts for nothing anyway, and the next change does it.
pub(super) fn settle_up(app: &AppState, e: &Engine) {
    if let Err(err) = try_settle_up(app, e) {
        tracing::error!("car control: the schedules kept could not be put in order: {err}");
    }
}

fn try_settle_up(app: &AppState, e: &Engine) -> ApiResult<()> {
    let kv = e.db().kv();
    let pairings = pairing::load(e)?;
    if pairings.cars.is_empty() && kv.unused() {
        // (a server nobody set up: nothing is written there)
        return Ok(());
    }
    let settings = settings::load(e)?;
    let _one = lock(&app.control_sched.records);
    for slug in kv.keys(NS).map_err(|e| db_error("listing", e))? {
        let paired = usable(pairings.cars.get(&slug).and_then(|p| p.paired.clone()));
        let record = match &paired {
            Some(p) => Some((p, read_record(e, &slug, p)?)).filter(|(p, r)| *r != Record::new(p)),
            None => None,
        };
        let gone = match record {
            None => {
                kv.delete(NS, &slug).map_err(|e| db_error("removing", e))?;
                true
            }
            Some((p, mut r)) => {
                let bad = r.stored.is_some() && list_of(&r, &slug, p).is_none();
                if bad {
                    tracing::warn!("car control: the schedules kept of {slug} are not as its Sentry USB signed them");
                }
                let gone = r.stored.is_some() && (bad || !kept(&settings, &slug));
                if gone {
                    r.stored = None;
                    write_record(e, &slug, &r)?;
                }
                gone
            }
        };
        if let Some(car) = ids::parse_car(&slug).filter(|_| gone) {
            if paired.is_none() {
                lock(&app.control_sched.heard).remove(&car);
            }
            publish(app, car, None, true, Vec::new());
        }
    }
    // the list from what the broker holds
    let Ok(broker) = app.service::<BrokerService>() else { return Ok(()) };
    for (slug, p) in &pairings.cars {
        let (Some(car), Some(p)) = (ids::parse_car(slug), usable(p.paired.clone())) else { continue };
        if !kept(&settings, slug) || read_record(e, slug, &p)?.stored.is_some() {
            continue;
        }
        let Some(login) = login_id(e, &p)? else { continue };
        if let Some(m) = broker.broker().retained_msg(&topic(slug), &login) {
            take(app, e, car, &m, &[], &mut Vec::new())?;
        }
    }
    Ok(())
}

/// For an admin: a Sentry USB of a car of theirs sent a list that contradicts the one before it.
pub(crate) fn notices(app: &AppState, v: &Viewer) -> Vec<Notice> {
    let Some(p) = app.service::<Engine>().ok().and_then(|e| pairing::load(&e).ok()) else { return Vec::new() };
    let of = |slug: &String| {
        let car = ids::parse_car(slug).filter(|c| v.sees_existing(app, *c))?;
        let at = look(app, car).ok()?.record.conflict_ms?;
        (app.now() < at.saturating_add(CONFLICT_SHOWN_MS)).then(|| Notice {
            code: "car_sched_conflict",
            level: "warning",
            message: format!(
                "The Sentry USB of {} sent a schedule list that contradicts an earlier one, and it was ignored. If it \
                 goes on, pair the car again.",
                app.car_name(car)
            ),
            since_ms: Some(at),
            fix_link: None,
            detail: Some(json!({ "car": slug })),
        })
    };
    p.cars.keys().filter_map(of).collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    pub(super) fn charge(id: u64, ver: u64) -> Value {
        json!({ "id": format!("ch-{id}"), "type": "charge", "ver": ver, "origin": "car", "at_ms": 5, "name": "Home",
                "days": 62, "start": 120, "end": 360, "one_time": false, "enabled": true, "lat": 37_000_000,
                "lon": -122_000_000 })
    }

    pub(super) fn warmup(ver: u64) -> Value {
        json!({ "id": "wu", "type": "warmup", "ver": ver, "origin": "pi", "at_ms": 5, "on": true, "mode": "range",
                "low_dc": -44, "high_dc": 211, "target_dc": 156, "how": "manual", "start": 240, "end": 420,
                "days": 127 })
    }

    pub(super) fn list(ver: u64, items: Vec<Value>) -> List {
        List {
            n: ver,
            ver,
            origin: "pi".into(),
            at_ms: 5,
            pi_ms: 1_000_000,
            shared: true,
            tz: "Etc/UTC".into(),
            car_read: Some(json!({ "state": "asleep", "ok_ms": 400_000 })),
            items,
            pi_invalid: None,
            recv_ms: 2_000_000,
        }
    }

    #[test]
    fn the_cars_copy_is_as_old_as_the_pi_says_on_this_servers_clock() {
        let mut l = list(1, vec![]);
        assert_eq!(l.as_of_ms(), Some(1_400_000));
        l.car_read = Some(json!({ "state": "never" }));
        assert_eq!(l.as_of_ms(), None);
        // a Pi whose clock stepped back since it read the car: as of the message, never after it
        l.car_read = Some(json!({ "state": "ok", "ok_ms": 1_000_500 }));
        assert_eq!(l.as_of_ms(), Some(2_000_000));
    }

    #[test]
    fn what_a_version_changed() {
        let a = list(4, vec![charge(1, 1), charge(2, 2), warmup(3)]);
        let b = list(6, vec![charge(2, 5), charge(3, 6), warmup(3)]);
        let v = Version::of(&b, Some(&a));
        assert_eq!((v.first, v.ver), (false, 6));
        assert_eq!((&v.added[..], &v.changed[..]), (&["ch-3".to_string()][..], &["ch-2".to_string()][..]));
        assert_eq!((&v.removed[..], v.names["ch-1"].as_str()), (&["ch-1".to_string()][..], "Home"));
        assert_eq!(
            version_said("Red Car", &v, &b),
            "The schedules of Red Car are now version 6 (set on the Sentry USB): added Home (ch-3); changed Home (ch-2); \
             removed Home (ch-1)."
        );
        assert_eq!(v.details["ch-1"], json!({ "at": { "start": 120, "end": 360 } }), "no place");
        assert_eq!(v.details["ch-2"]["was"], json!({}), "only its version");
        let mut off = charge(2, 7);
        (off["enabled"], off["name"], off["lat"]) = (json!(false), Value::Null, json!(38_000_000));
        let c = list(7, vec![off, charge(3, 6), warmup(3)]);
        let want = json!({ "at": { "start": 120, "end": 360 }, "was": { "enabled": true, "name": "Home" },
                           "now": { "enabled": false, "name": null }, "moved": true });
        assert_eq!(Version::of(&c, Some(&b)).details["ch-2"], want);
        // a version kept before there were any
        let old: Version = serde_json::from_value(json!({ "ver": 3, "changed": ["wu"] })).unwrap();
        assert!(old.details.is_empty());
        let first = Version::of(&b, None);
        assert!(first.first && first.added.is_empty());
    }

    #[test]
    fn the_pis_words_are_plain_text() {
        assert_eq!(clean(" a\u{202e}b \n\t c\u{0} "), "ab c");
        assert_eq!(clean(&"x".repeat(300)).len(), 200);
        let w = json!({ "state": "error", "msg": "bad\u{202e}", "test": false, "in_window": true, "since_ms": 1,
                        "held": true, "more": 1 });
        let want = json!({ "state": "error", "msg": "bad", "test": false, "in_window": true, "since_ms": 1,
                           "held": true });
        assert_eq!(Value::Object(warmup_shown(w.as_object().unwrap())), want);
    }

    #[test]
    fn only_a_cars_own_sched_topic() {
        assert_eq!(car_of_topic(&topic("c3")), Some(3));
        let status = Kind::Status.topic("c3");
        for t in [status.as_str(), "a/c3/sched", &format!("{}/x", topic("c3")), &topic("c03"), "x", ""] {
            assert_eq!(car_of_topic(t), None, "{t}");
        }
    }
}
