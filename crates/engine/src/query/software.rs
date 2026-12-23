//! `/cars/{car}/updates` (and the version an admin types for one), `/fleet/versions`, and `/cars/{car}/events`: a
//! car's drive, charge and software events exactly as MQTT publishes them.
//!
//! A version is only ever what someone said: imported from TeslaMate or TeslaFi (`teslamate`, `teslafi`: a backup,
//! or the local TeslaMate's database read by catch-up), read live by an input (`tesla_api`, `teslafi_api`,
//! `teslamate_local`) or typed by an admin (`owner`, kept sealed in the db's key/value store, per update). CAN logs
//! carry no version number, but the modules' firmware fingerprints ([`crate::firmware`]) show when an update
//! reflashed them: such an update is `detected_by: "fingerprint"`, lists the changed modules and fields, and its
//! version comes from the other sources by itself ([`Naming::fw_named`]): typed on it (`owner`, an override), or on
//! the other source's update of the same install that is folded into it (an override too), else an imported update
//! of the same install, else a live input's version right after it, else an earlier update to the same fingerprint
//! set (`build_match`). Versions are matched by their version part ([`version_part`]): TeslaMate's text carries
//! the build hash after it (`2026.44.25 0123456789ab`), kept as imported, never shown. The update another source
//! gave for the same install is then not listed again ([`shown_updates`]): one install, one row, and a version said
//! again with no other between is the same install. A row known only between two readings (TeslaFi's, a live input's)
//! is dated by the first one of the new version ([`changed_ms`]). A fingerprint update whose old and new fingerprints
//! were seen more than a day apart says little of when it came: another source's row of the same install dates it
//! ([`Dated`]). Typing is never needed; the version the car's
//! settings hold (`software_version_typed`) is used only while the newest update has no name, when no update was ever
//! named or it is newer than the last named one ([`before_unnamed`]).
//!
//! Bounds: a car has a few dozen updates a year, so its update rows (start, end, version) are read whole; the charges
//! of an update's stretch are only counted, a db page at a time. Naming them reads what it needs once per request
//! ([`Naming`]: the rows, the firmware history, the inputs' versions, the typed names), never once per update. The
//! fleet's versions walk the cars in id order and
//! stop once the page is full. Events read drives and charges newest first and stop once the page is full.

use super::drives::{Best, each, page_of};
use super::reports::full_range_of;
use super::system::Shown;
use super::{CarRef, List, Paging, Period, QResult, QueryError, Scoped, car_of, cmp_key, r, read_after, scoped};
use crate::Engine;
use db::UpdateRow;
use model::{Car, CarId, Charge, Drive};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

/// Where typed versions are kept: `<car>/<update id>` → [`Typed`], and all of a car's together under
/// `<car>/updates` ([`typed_all`]: one read names every update of the car), with `<car>/updates-checked` beside it.
const NS: &str = "update-version";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Typed {
    version: String,
    at_ms: u64,
}

fn typed_key(car: CarId, id: u64) -> String {
    format!("{car}/{id}")
}

/// The key of a car's typed versions all together: update id → [`Typed`].
fn typed_all_key(car: CarId) -> String {
    format!("{car}/updates")
}

/// The key of the mark that a car's record of them all has every update's own record (`true`).
fn typed_checked_key(car: CarId) -> String {
    format!("{car}/updates-checked")
}

/// The versions typed on a car's updates, by update id.
pub(crate) type TypedAll = std::collections::HashMap<u64, Typed>;

/// Every version typed on a car's updates (the car's record of them all; [`typed_all_held`] makes it once where an
/// older version kept none, or may have left some out).
fn typed_all(e: &Engine, car: CarId) -> QResult<TypedAll> {
    if let Some(m) = typed_checked(e, car)? {
        return Ok(m.into_iter().collect());
    }
    let _held = e.db().kv().lock_record(NS, &typed_all_key(car))?;
    Ok(typed_all_held(e, car)?.into_iter().collect())
}

/// The car's record of them all, once it is known to have every update's own ([`typed_checked_key`]).
fn typed_checked(e: &Engine, car: CarId) -> QResult<Option<BTreeMap<u64, Typed>>> {
    // (the mark first: it is written after the record, so the record read after it is the whole one; a mark that can't
    // be read is as none, so it never keeps the names from being shown)
    if crate::records::get::<bool>(e.db(), NS, &typed_checked_key(car)).ok().flatten() != Some(true) {
        return Ok(None);
    }
    Ok(crate::records::get(e.db(), NS, &typed_all_key(car))?)
}

/// [`typed_all`] with the lock of the car's record of them all held: that record, else one made whole
/// ([`typed_gathered`]).
fn typed_all_held(e: &Engine, car: CarId) -> QResult<BTreeMap<u64, Typed>> {
    if let Some(m) = typed_checked(e, car)? {
        return Ok(m);
    }
    let stored: Option<BTreeMap<u64, Typed>> = crate::records::get(e.db(), NS, &typed_all_key(car))?;
    match typed_gathered(e, car, stored.clone().unwrap_or_default()) {
        Ok(m) => Ok(m),
        // a damaged file, say: what the record has is still shown, and the next read tries again
        Err(err) => stored.ok_or(err),
    }
}

/// The car's record of them all (`m`: what is stored of it) with each update's own record it lacks (the namespace's
/// keys listed), written and marked as whole. An older version kept only the updates' own records, or gathered them
/// from a listing that could miss some. A forgotten version has no record of its own, so none comes back.
fn typed_gathered(e: &Engine, car: CarId, mut m: BTreeMap<u64, Typed>) -> QResult<BTreeMap<u64, Typed>> {
    let prefix = format!("{car}/");
    for k in e.db().kv().keys(NS)? {
        let Some(id) = k.strip_prefix(&prefix).and_then(|rest| rest.parse::<u64>().ok()) else { continue };
        if m.contains_key(&id) {
            continue;
        }
        if let Some(t) = crate::records::get::<Typed>(e.db(), NS, &k)? {
            m.insert(id, t);
        }
    }
    crate::records::put(e.db(), NS, &typed_all_key(car), &m)?;
    crate::records::put(e.db(), NS, &typed_checked_key(car), &true)?;
    Ok(m)
}

/// Types (`Some`) or forgets (`None`) the version of an update (not a fingerprint update's: [`set_version`]): its own
/// record and the car's record of them all.
fn set_typed(e: &Engine, car: CarId, id: u64, version: Option<&str>) -> QResult<()> {
    let _held = e.db().kv().lock_record(NS, &typed_all_key(car))?;
    let mut all = typed_all_held(e, car)?;
    let key = typed_key(car, id);
    match version {
        Some(v) => {
            let t = Typed { version: v.to_string(), at_ms: crate::now_ms() };
            crate::records::put(e.db(), NS, &key, &t)?;
            all.insert(id, t);
        }
        None => {
            e.db().kv().delete(NS, &key)?;
            all.remove(&id);
        }
    }
    crate::records::put(e.db(), NS, &typed_all_key(car), &all)?;
    Ok(())
}

/// The name an admin typed on a module's first fingerprint segment (no update came with it).
pub(crate) fn typed_first(e: &Engine, car: CarId, module: &str) -> QResult<Option<String>> {
    Ok(crate::records::get::<Typed>(e.db(), NS, &format!("{car}/first:{module}"))?.map(|t| t.version))
}

/// Types (`Some`) or forgets (`None`) the name of a module's first fingerprint segment.
pub(crate) fn set_typed_first(e: &Engine, car: CarId, module: &str, version: Option<&str>) -> QResult<()> {
    let key = format!("{car}/first:{module}");
    match version {
        Some(v) => crate::records::put(e.db(), NS, &key, &Typed { version: v.to_string(), at_ms: crate::now_ms() })?,
        None => {
            e.db().kv().delete(NS, &key)?;
        }
    }
    Ok(())
}

/// `2026.38.4` style: a four-digit year, a week of one or two digits, and up to two more parts of up to three digits.
pub fn valid_version(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    let digits = |p: &str, lo: usize, hi: usize| (lo..=hi).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit());
    (2..=4).contains(&parts.len())
        && digits(parts[0], 4, 4)
        && digits(parts[1], 1, 2)
        && parts[2..].iter().all(|p| digits(p, 1, 3))
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UpdateView {
    pub id: String,
    pub car: CarRef,
    pub start_ms: u64,
    /// Null while the update goes on.
    pub end_ms: Option<u64>,
    /// When the version changed ([`changed_ms`]): what the list is ordered, paged and picked for a period by.
    pub changed_ms: u64,
    /// When the next update came (its `changed_ms`); null for the current one.
    pub until_ms: Option<u64>,
    /// Null where how long it took is not known: a row known only between two readings, or across `readings_gap`.
    pub duration_ms: Option<u64>,
    /// From the end of the update before to `changed_ms`.
    pub since_previous_ms: Option<u64>,
    pub version: Option<String>,
    /// `teslamate`, `teslafi`, `tesla_api`, `teslafi_api`, `teslamate_local` (a live input's version, named on a
    /// fingerprint update a day or less after it), `owner`, `build_match`, or null without a version.
    pub version_source: Option<&'static str>,
    /// Other versions sources gave this update that do not agree with `version` (a typo typed, or a source that is
    /// wrong): left out of the JSON when there are none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub version_others: Vec<VersionOther>,
    /// `ota_status`, `fingerprint`, `teslamate`, `teslafi`, `tesla_api`, `teslafi_api` or `teslamate_local`.
    pub detected_by: &'static str,
    pub build_id: Option<String>,
    pub changed_modules: Vec<String>,
    /// A fingerprint update's changed fields (old and new values as lowercase hex); empty for the others.
    pub changes: Vec<super::firmware::ChangeView>,
    /// A fingerprint update's version: typed on it (`owner`), or taken from an earlier update to the same fingerprint
    /// set (`auto`); null without a version and on the other updates.
    pub named_by: Option<&'static str>,
    /// A fingerprint update: the last time the old fingerprints were seen and the first time the new ones were.
    /// TeslaFi's and a live input's row: its last reading of the old version and its first of the new one. Null on
    /// the others.
    pub between_ms: Option<[u64; 2]>,
    /// A fingerprint update with no readings at all for a whole day or more inside `between_ms`: it came somewhere
    /// in there, when is not known (its `start_ms` and `end_ms` are where the new set was first seen, and
    /// `duration_ms` is null).
    pub readings_gap: bool,
    /// A fingerprint update dated by another source's row of the same install ([`Dated`]), as `between_ms` is more
    /// than a day long or a `readings_gap`: which source (the words of `version_source`). Left out of the JSON
    /// where its own readings date it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dated_by: Option<&'static str>,
    /// Charges that started while the car ran this version.
    pub charges: u64,
    /// The rated range at 100 % at the end of those charges (their median).
    pub full_range_km: Option<f64>,
    /// The full pack as the pack's own readings of the car's logs said it from this update to the next one (their
    /// median): null where no log of that time has one.
    pub full_pack_kwh: Option<f64>,
    #[serde(flatten)]
    pub from: super::Sources,
}

/// [`UpdateView::version_others`]: a version another source gave, and which (the same words as `version_source`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VersionOther {
    pub version: String,
    pub source: &'static str,
}

/// An update's version, where it came from, and what other sources said that does not agree.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Named {
    pub version: Option<String>,
    pub source: Option<&'static str>,
    pub others: Vec<VersionOther>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UpdatesSummary {
    pub count: u64,
    pub median_gap_ms: Option<u64>,
    pub current_version: Option<String>,
    pub current_version_source: Option<&'static str>,
    pub current_version_since_ms: Option<u64>,
    /// When the module builds changed after the current version was named (null: they did not, or no builds known).
    pub build_changed_since: Option<u64>,
    /// The car's newest update whatever the period (null: none), so a period without one can say when it was.
    pub last_update: Option<LastUpdate>,
}

/// [`UpdatesSummary::last_update`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LastUpdate {
    pub id: String,
    pub start_ms: u64,
    pub end_ms: Option<u64>,
    /// As the row's.
    pub changed_ms: u64,
    pub version: Option<String>,
    pub version_source: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Updates {
    pub items: Vec<UpdateView>,
    pub next: Option<String>,
    pub summary: UpdatesSummary,
}

/// A car's update rows by their stored start, oldest first (small: see the module's notes). The lists order them by
/// when the version changed ([`changed_ms`]).
pub(crate) fn all_updates(e: &Engine, car: CarId) -> QResult<Vec<UpdateRow>> {
    let mut out = Vec::new();
    super::reports::overlapping::<UpdateRow>(e, car, 0, u64::MAX, None, false, |u| {
        out.push(u);
        Ok(out.len() < 100_000)
    })?;
    out.sort_by_key(|u| (u.update.start_ms, u.id));
    Ok(out)
}

/// The same install read by both imports, outside the spans both cover (one import has a hole there): rows of the
/// two sites with the same version this close are one update (ms). No version is installed twice in a day.
const TWIN_MS: u64 = 86_400_000;

/// What naming a car's updates reads, read once for a whole request: its update rows (one scan), its fingerprint
/// updates (one decode of the firmware history), and, once a fingerprint update is named, the versions its live
/// inputs said and the names typed on its fingerprint updates. Each fingerprint update's name is worked out once
/// ([`Naming::fw_named`]), so naming every update of a car (the summary's [`before_unnamed`], the Now's newest
/// update, a page of the list) reads the store a fixed number of times, not once or more per update.
pub(crate) struct Naming<'a> {
    e: &'a Engine,
    car: CarId,
    rows: Vec<UpdateRow>,
    events: Vec<crate::firmware::FwEvent>,
    seen: std::cell::OnceCell<Vec<crate::records::VersionSeen>>,
    names: std::cell::OnceCell<crate::firmware::Names>,
    typed: std::cell::OnceCell<TypedAll>,
    order: std::cell::OnceCell<model::SourceOrder>,
    memo: std::cell::RefCell<std::collections::HashMap<(u64, bool), Named>>,
    dates: std::cell::OnceCell<std::collections::HashMap<u64, Dated>>,
}

/// When an install the fingerprints found came, as another source's row of it says ([`dated_by_others`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Dated {
    pub start_ms: u64,
    pub end_ms: u64,
    /// The source (the words of `version_source`).
    pub by: &'static str,
    /// The install's own times (TeslaMate's), not the first reading of the new version.
    pub install: bool,
}

/// A fingerprint update whose old and new sets were seen further apart than this is dated by another source.
const WIDE_MS: u64 = 86_400_000;

/// When the install of `ev` came by the other sources' `rows`, where its own window says little: across a gap in the
/// readings it is placed at the window's end, else at its start, either of them weeks off maybe. The version is the
/// one the other source's row of this install says (never one an owner typed: that names it, and dates nothing), and
/// the first row of that version in the window counts, with no other version between: TeslaMate writes a row for each
/// try. TeslaMate's own install times, unless another source read the new version before them. `None`: no such row,
/// none before the new fingerprints were seen, or one that says the version the car ran before the window too.
fn dated_by_others(rows: &[UpdateRow], ev: &crate::firmware::FwEvent) -> Option<Dated> {
    let (from, to) = (ev.from_ms, ev.to_ms);
    if !ev.gap && to.saturating_sub(from) <= WIDE_MS {
        return None;
    }
    let said = |u: &UpdateRow| Some(version_part(&u.update.version).to_string()).filter(|v| valid_version(v));
    let version = import_named(rows, from, to).into_iter().next().map(|(v, _)| v).or_else(|| {
        let live = folded(rows, from, to, false).into_iter().filter(|u| said(u).is_some());
        live.min_by_key(|u| end_of(&u.update).abs_diff(to)).and_then(said)
    })?;
    let mut order: Vec<&UpdateRow> = rows.iter().filter(|u| !crate::firmware::is_fingerprint(u.id)).collect();
    order.sort_by_key(|u| by_change(u));
    let this = |u: &UpdateRow| {
        other_source(u) && same_install(&u.update, from, to) && version_part(&u.update.version) == version
    };
    let newest = order.iter().rposition(|u| this(u))?;
    let mut first: Option<&UpdateRow> = None;
    let mut exact: Option<&UpdateRow> = None;
    for &u in order[..=newest].iter().rev() {
        if version_part(&u.update.version) != version {
            break;
        }
        if changed_ms(&u.update).saturating_add(SAME_INSTALL_SLACK_MS) < from {
            // (the car ran it before: these rows only say it again)
            return None;
        }
        if this(u) {
            first = Some(u);
            if u.update.source == model::Source::Teslamate {
                exact = Some(u);
            }
        }
    }
    let first = first?;
    let read = changed_ms(&first.update);
    let (u, start, end) = match exact.filter(|x| x.update.start_ms <= read.saturating_add(SAME_INSTALL_SLACK_MS)) {
        Some(x) => (x, x.update.start_ms, end_of(&x.update)),
        None => (first, read, read),
    };
    if start >= to {
        return None;
    }
    let start_ms = start.max(from);
    let end_ms = end.min(to).max(start_ms);
    let whole = (start_ms, end_ms) == (start, end) && u.update.end_ms.is_some();
    Some(Dated { start_ms, end_ms, by: row_source(u), install: whole && u.update.source == model::Source::Teslamate })
}

impl<'a> Naming<'a> {
    pub(crate) fn new(e: &'a Engine, car: CarId) -> QResult<Naming<'a>> {
        let rows = all_updates(e, car)?;
        let events = if rows.iter().any(|u| crate::firmware::is_fingerprint(u.id)) {
            crate::firmware::history(e.db(), car)?.events
        } else {
            Vec::new()
        };
        Ok(Naming {
            e,
            car,
            rows,
            events,
            seen: std::cell::OnceCell::new(),
            names: std::cell::OnceCell::new(),
            typed: std::cell::OnceCell::new(),
            order: std::cell::OnceCell::new(),
            memo: std::cell::RefCell::new(std::collections::HashMap::new()),
            dates: std::cell::OnceCell::new(),
        })
    }

    /// When the install of the fingerprint update `id` came, where another source dates it ([`dated_by_others`]).
    pub(crate) fn dated(&self, id: u64) -> Option<Dated> {
        let all = self.dates.get_or_init(|| {
            self.events.iter().filter_map(|ev| Some((ev.id, dated_by_others(&self.rows, ev)?))).collect()
        });
        all.get(&id).copied()
    }

    /// The order of the lists ([`by_change`]), a fingerprint update another source dates at that time.
    fn placed(&self, u: &UpdateRow) -> (u64, u64) {
        self.dated(u.id).map_or_else(|| by_change(u), |d| (d.start_ms, u.id))
    }

    /// A car's update rows as the lists show them ([`shown_updates`]), oldest first by when the version changed
    /// ([`changed_ms`]). With every source, a fingerprint update another source dates has that one's times.
    pub(crate) fn shown(&self, filter: Option<super::SourceFilter>) -> QResult<Vec<UpdateRow>> {
        let none = TypedAll::new();
        let typed = if settles(filter) { self.typed()? } else { &none };
        let mut rows = listed_from(self.e, self.car, typed, self.rows.clone(), filter, None)?;
        if filter.is_none() {
            rows = joined(&self.events, rows, true);
            for u in &mut rows {
                if let Some(d) = self.dated(u.id) {
                    (u.update.start_ms, u.update.end_ms) = (d.start_ms, Some(d.end_ms));
                }
            }
        }
        if settles(filter) {
            rows = self.without_repeats(rows)?;
        }
        rows.sort_by_key(by_change);
        Ok(rows)
    }

    /// `rows` (some of the car's) without the ones that only say again the version the car already ran: TeslaMate
    /// writes a row for each try at an install, and one import may see a version weeks after another did. Rows of one
    /// version with nothing else between them are one install and the first of them that is shown stays. What ends
    /// such a run is judged on every stored row, shown or not: another version, or an update nobody named. Only an
    /// import's or a live input's row is ever left out, never one an owner typed a version on, one the car itself
    /// told of or one the fingerprints found, and only while another row of its run is shown.
    fn without_repeats(&self, rows: Vec<UpdateRow>) -> QResult<Vec<UpdateRow>> {
        let typed = self.typed()?;
        let may_go = |u: &UpdateRow| other_source(u) && !typed.contains_key(&u.id);
        if rows.len() < 2 || !rows.iter().any(may_go) {
            return Ok(rows);
        }
        let ids: std::collections::HashSet<u64> = rows.iter().map(|u| u.id).collect();
        let mut order: Vec<&UpdateRow> = self.rows.iter().collect();
        order.sort_by_key(|u| self.placed(u));
        // each run's rows that are shown, oldest first
        let mut runs: Vec<Vec<&UpdateRow>> = Vec::new();
        let mut said: Option<String> = None;
        for u in order {
            let v = self.run_version(u)?;
            if v.is_none() || v != said {
                runs.push(Vec::new());
                said = v;
            }
            if ids.contains(&u.id)
                && let Some(run) = runs.last_mut()
            {
                run.push(u);
            }
        }
        let mut gone: std::collections::HashSet<u64> = std::collections::HashSet::new();
        for run in &runs {
            // (a try before the one the fingerprints found, inside the time they changed in, is that install too)
            let found: Vec<&crate::firmware::FwEvent> = run.iter().filter_map(|u| self.event(u.id)).collect();
            for (i, u) in run.iter().enumerate() {
                let again = i > 0 || found.iter().any(|ev| same_install(&u.update, ev.from_ms, ev.to_ms));
                if again && may_go(u) {
                    gone.insert(u.id);
                }
            }
        }
        Ok(rows.into_iter().filter(|u| !gone.contains(&u.id)).collect())
    }

    /// The version a row says the car ran from then on, for [`Naming::without_repeats`]: a fingerprint update's is
    /// that of the other source's row folded into it (its repeats say that one, whatever an owner typed on the
    /// update), else its name. `None` for no version, or a text that is none.
    fn run_version(&self, u: &UpdateRow) -> QResult<Option<String>> {
        let part = |v: Option<String>| v.map(|v| version_part(&v).to_string()).filter(|v| valid_version(v));
        if !crate::firmware::is_fingerprint(u.id) {
            return Ok(part(row_named(self.typed()?, u).version));
        }
        let Some(ev) = self.event(u.id) else { return Ok(None) };
        for x in folded(&self.rows, ev.from_ms, ev.to_ms, true) {
            if let Some(v) = part(row_named(self.typed()?, x).version) {
                return Ok(Some(v));
            }
        }
        Ok(part(self.fw_named(ev, true)?.version))
    }

    /// The fingerprint update `id`, if it is one.
    pub(crate) fn event(&self, id: u64) -> Option<&crate::firmware::FwEvent> {
        if !crate::firmware::is_fingerprint(id) {
            return None;
        }
        self.events.iter().find(|ev| ev.id == id)
    }

    fn seen(&self) -> QResult<&[crate::records::VersionSeen]> {
        if let Some(s) = self.seen.get() {
            return Ok(s);
        }
        let s = crate::records::input_versions(self.e.db(), self.car)?;
        Ok(self.seen.get_or_init(|| s))
    }

    /// The order the car's inputs win in, read once ([`Engine::source_order`]).
    fn order(&self) -> model::SourceOrder {
        *self.order.get_or_init(|| self.e.source_order(self.car))
    }

    /// The versions typed on the car's updates, read once ([`typed_all`]).
    fn typed(&self) -> QResult<&TypedAll> {
        if let Some(t) = self.typed.get() {
            return Ok(t);
        }
        let t = typed_all(self.e, self.car)?;
        Ok(self.typed.get_or_init(|| t))
    }

    fn names(&self) -> QResult<&crate::firmware::Names> {
        if let Some(n) = self.names.get() {
            return Ok(n);
        }
        let n = crate::firmware::names_of(self.e.db(), self.car)?;
        Ok(self.names.get_or_init(|| n))
    }

    /// The version an update shows, where it came from, and what other sources said ([`named_of`]).
    pub(crate) fn named(&self, u: &UpdateRow) -> QResult<Named> {
        if !crate::firmware::is_fingerprint(u.id) {
            return Ok(row_named(self.typed()?, u));
        }
        let Some(ev) = self.event(u.id) else { return Ok(Named::default()) };
        self.fw_named(ev, true)
    }

    /// The version an update shows and where it came from.
    pub(crate) fn version(&self, u: &UpdateRow) -> QResult<(Option<String>, Option<&'static str>)> {
        let n = self.named(u)?;
        Ok((n.version, n.source))
    }

    /// The version an update found from fingerprints shows and where it came from ([`Naming::fw_named`]).
    pub(crate) fn fw_version(&self, ev: &crate::firmware::FwEvent) -> QResult<(Option<String>, Option<&'static str>)> {
        let n = self.fw_named(ev, true)?;
        Ok((n.version, n.source))
    }

    /// The version an update found from fingerprints shows, by itself from the other sources, best first:
    ///
    /// 1. typed on it (`owner`): an admin's override, kept whatever the sources say; a name an admin cleared stays
    ///    cleared;
    /// 2. typed on another source's update of the same install the list folds into it ([`folded`]: an import's, or
    ///    a live input's version change, typed before it was folded): an owner's override too, never dropped;
    /// 3. an imported update of the same install ([`import_named`]: TeslaMate's update history, a backup or the
    ///    local TeslaMate's database, or TeslaFi's);
    /// 4. a live input's version right after it ([`input_named`]);
    /// 5. another update to the same fingerprint set (`build_match`).
    ///
    /// The first candidate is shown; the versions of the others that do not agree ([`agree`]) are listed beside it.
    /// `deep`: the version the update before it shows (however it was named) is one it replaced
    /// ([`Naming::before_named`]), else only what the inputs and imports say of it (no further back).
    pub(crate) fn fw_named(&self, ev: &crate::firmware::FwEvent, deep: bool) -> QResult<Named> {
        if let Some(n) = self.memo.borrow().get(&(ev.id, deep)) {
            return Ok(n.clone());
        }
        let n = self.fw_named_now(ev, deep)?;
        self.memo.borrow_mut().insert((ev.id, deep), n.clone());
        Ok(n)
    }

    fn fw_named_now(&self, ev: &crate::firmware::FwEvent, deep: bool) -> QResult<Named> {
        let (name, cleared) = self.names()?.naming(ev);
        let mut cands: Vec<(String, &'static str)> = Vec::new();
        match &name {
            Some((v, "owner")) => cands.push((v.clone(), "owner")),
            _ if cleared => return Ok(Named::default()),
            _ => {}
        }
        for u in folded(&self.rows, ev.from_ms, ev.to_ms, true) {
            if let Some(t) = self.typed()?.get(&u.id) {
                cands.push((version_part(&t.version).to_string(), "owner"));
            }
        }
        cands.extend(import_named(&self.rows, ev.from_ms, ev.to_ms));
        let before = if deep { self.before_named(ev.from_ms, ev.to_ms)? } else { None };
        for (v, input) in input_named(self.order(), self.seen()?, ev, before.as_deref()) {
            cands.push((v, model::Origin::from(input).kind()));
        }
        if let Some((v, by)) = name
            && by != "owner"
        {
            cands.push((v, "build_match"));
        }
        Ok(settle(cands))
    }

    /// The version the newest update that ended before `from_ms` shows, however it was named (an import's, a live
    /// input's change, or a fingerprint update's from the other sources: [`Naming::fw_named`], not further back);
    /// none when that one has none (an older one is not what the car ran right before).
    fn before_named(&self, from_ms: u64, to_ms: u64) -> QResult<Option<String>> {
        // (another source's update of this install that ended just before the old set was last seen is this one)
        let this = |u: &UpdateRow| other_source(u) && same_install(&u.update, from_ms, to_ms);
        let Some(u) = self
            .rows
            .iter()
            .filter(|u| end_of(&u.update) < from_ms && !this(u))
            .max_by_key(|u| (end_of(&u.update), u.id))
        else {
            return Ok(None);
        };
        if !crate::firmware::is_fingerprint(u.id) {
            return Ok(row_named(self.typed()?, u).version.filter(|v| valid_version(v)));
        }
        let v = version_part(&u.update.version);
        if valid_version(v) {
            return Ok(Some(v.to_string()));
        }
        let Some(ev) = self.event(u.id) else { return Ok(None) };
        Ok(self.fw_named(ev, false)?.version)
    }
}

/// A car's update rows as the lists show them, oldest first: [`listed_from`], and with every source an update
/// another source gave for the same install as a fingerprint update the list shows ([`same_install`]: an import's,
/// or a live input's version change) is left out: one install is one row, the fingerprint update's, which takes that
/// version ([`Naming::fw_named`]), or the version an owner typed on the row left out. Then a version said again with
/// no other between is left out too ([`Naming::without_repeats`]). One source alone (`import:teslamate`, `tesla_api`,
/// ...) still shows its own rows.
pub(crate) fn shown_updates(e: &Engine, car: CarId, filter: Option<super::SourceFilter>) -> QResult<Vec<UpdateRow>> {
    Naming::new(e, car)?.shown(filter)
}

/// The car's update rows the module firmware history goes by ([`history_updates`]), and how each is named there.
pub(crate) struct HistoryUpdates<'a> {
    naming: Naming<'a>,
    /// Oldest first.
    pub rows: Vec<UpdateRow>,
    /// An import's row the lists leave out for a live input's version change of the same install an owner typed a
    /// version on: import row id → that change's id.
    stand_in: std::collections::HashMap<u64, u64>,
}

impl HistoryUpdates<'_> {
    /// When the build of a fingerprint update came: as the lists date it by another source, else when the new
    /// fingerprints were first seen.
    pub(crate) fn build_ms(&self, ev: &crate::firmware::FwEvent) -> u64 {
        self.naming.dated(ev.id).map_or(ev.to_ms, |d| d.start_ms)
    }

    /// The version a row shows there and where it came from: an import's row the lists leave out for a live input's
    /// change an owner typed a version on shows that version (`owner`), else the row's own ([`Naming::version`]).
    pub(crate) fn version(&self, u: &UpdateRow) -> QResult<(Option<String>, Option<&'static str>)> {
        if let Some(live) = self.stand_in.get(&u.id)
            && let Some(t) = self.naming.typed()?.get(live)
        {
            return Ok((Some(t.version.clone()), Some("owner")));
        }
        self.naming.version(u)
    }
}

/// The car's update rows the module firmware history goes by, oldest first: [`listed_from`] with every source,
/// without a live input's version change that is the same install as a fingerprint update (the update itself); the
/// imported ones stay, each a version that history shows, read from the stored rows whatever the lists leave out:
/// one the lists leave out for a live input's change an owner typed a version on stays, with that version
/// ([`HistoryUpdates::version`]), and that change goes. A version an import says again stays here (the history names a
/// module's first stretch by it), only TeslaFi's window around TeslaMate's install goes, as in the lists.
pub(crate) fn history_updates(e: &Engine, car: CarId) -> QResult<HistoryUpdates<'_>> {
    let naming = Naming::new(e, car)?;
    let mut stand_in = std::collections::HashMap::new();
    let rows = listed_from(e, car, naming.typed()?, naming.rows.clone(), None, Some(&mut stand_in))?;
    let mut rows = joined(&naming.events, rows, false);
    rows.sort_by_key(by_change);
    Ok(HistoryUpdates { naming, rows, stand_in })
}

/// `rows` without another source's update of the same install as a fingerprint update among them ([`folded`]);
/// with `imports`, imported ones too, else only live inputs' version changes.
fn joined(events: &[crate::firmware::FwEvent], rows: Vec<UpdateRow>, imports: bool) -> Vec<UpdateRow> {
    if !rows.iter().any(|u| crate::firmware::is_fingerprint(u.id)) {
        return rows;
    }
    let ids: std::collections::HashSet<u64> = rows.iter().map(|u| u.id).collect();
    let mut gone: std::collections::HashSet<u64> = std::collections::HashSet::new();
    for ev in events.iter().filter(|ev| ids.contains(&ev.id)) {
        gone.extend(folded(&rows, ev.from_ms, ev.to_ms, imports).iter().map(|u| u.id));
    }
    rows.into_iter().filter(|u| !gone.contains(&u.id)).collect()
}

/// Of `rows`, the other sources' updates of the install of the fingerprint update whose old set was last seen at
/// `from_ms` and the new one first at `to_ms` ([`same_install`]) that the list folds into it: of each import (with
/// `imports`) and of each live input only the one that ended nearest the new set (a second one of the same import
/// or input in that time is another install, a hotfix the same day or one more install across a gap in the
/// readings: it stays a row). The imports, then the inputs, in their fixed order.
fn folded(rows: &[UpdateRow], from_ms: u64, to_ms: u64, imports: bool) -> Vec<&UpdateRow> {
    let key = |u: &UpdateRow| -> Option<u8> {
        if !other_source(u) {
            return None;
        }
        match u.update.source.site() {
            Some(_) if !imports => None,
            Some(site) => model::ImportSite::ALL.iter().position(|s| *s == site).map(|p| p as u8),
            None => INPUT_ROWS.iter().position(|i| u.update.inputs.contains(*i)).map(|p| 16 + p as u8),
        }
    };
    let mut near: std::collections::BTreeMap<u8, (u64, &UpdateRow)> = std::collections::BTreeMap::new();
    for u in rows.iter().filter(|u| same_install(&u.update, from_ms, to_ms)) {
        let Some(k) = key(u) else { continue };
        let d = end_of(&u.update).abs_diff(to_ms);
        let slot = near.entry(k).or_insert((d, u));
        if d < slot.0 {
            *slot = (d, u);
        }
    }
    near.into_values().map(|(_, u)| u).collect()
}

/// The live inputs whose version changes are update rows of their own.
const INPUT_ROWS: [model::Input; 3] = [model::Input::TeslaApi, model::Input::TeslafiApi, model::Input::TeslamateLocal];

/// Whether an update is a live input's version change (the Tesla API, TeslaFi or local TeslaMate), which a rebuild
/// from the logs does not make again.
pub(crate) fn input_update(u: &model::Update) -> bool {
    u.source == model::Source::Live
        && INPUT_ROWS.iter().any(|i| u.inputs.contains(*i))
        && !u.inputs.contains(model::Input::Smo)
}

/// An update row another source gave (an import's, or an API input's version change), not the car's own.
fn other_source(u: &UpdateRow) -> bool {
    let api = [model::Input::TeslaApi, model::Input::TeslafiApi, model::Input::TeslamateLocal];
    !crate::firmware::is_fingerprint(u.id)
        && (u.update.source.site().is_some()
            || (api.iter().any(|i| u.update.inputs.contains(*i)) && !u.update.inputs.contains(model::Input::Smo)))
}

/// How far around a fingerprint update's window another source's update may start or end and still be the same
/// install (clocks, and an input's polls).
const SAME_INSTALL_SLACK_MS: u64 = 3_600_000;

/// Another source's update longer than this says too little of when it came to be one install.
const SAME_INSTALL_SPAN_MS: u64 = 3 * 86_400_000;

/// Whether another source's update `u` is the install of the fingerprint update whose old set was last seen at
/// `from_ms` and the new one first at `to_ms`: it ended after the old set was last seen (an hour's slack) and a day
/// after the new one at the latest ([`INPUT_NAME_WINDOW_MS`]: an input that polls the car once awake again). An
/// import's also started before the new set was seen (an hour's slack) and took three days at most; a live input's
/// starts when it last said the old version, which says nothing of the install (its end, the first reading of the
/// new one, does).
pub(crate) fn same_install(u: &model::Update, from_ms: u64, to_ms: u64) -> bool {
    let end = u.end_ms.unwrap_or(u.start_ms).max(u.start_ms);
    let near =
        end.saturating_add(SAME_INSTALL_SLACK_MS) >= from_ms && end <= to_ms.saturating_add(INPUT_NAME_WINDOW_MS);
    near && (u.source.site().is_none()
        || (u.start_ms <= to_ms.saturating_add(SAME_INSTALL_SLACK_MS) && end - u.start_ms <= SAME_INSTALL_SPAN_MS))
}

/// The version of a version text: its first word. TeslaMate's text carries the build's hash after it
/// (`2026.44.25 0123456789ab`, kept as TeslaMate gave it); TeslaFi and the live inputs give the version alone. Every
/// match, check, fold and name goes by this, and a row shows it.
pub(crate) fn version_part(s: &str) -> &str {
    s.split_whitespace().next().unwrap_or("")
}

/// Two versions that say the same: equal versions ([`version_part`]: whatever build hash follows), but a hotfix,
/// `2026.44.25.1` after `2026.44.25`, is another version, and so is every `2026.44.x` of `2026.44`.
pub(crate) fn agree(a: &str, b: &str) -> bool {
    version_part(a) == version_part(b)
}

/// Whether version `a` is newer than `b`, part by part as numbers (`2026.44.25.1` is newer than `2026.44.25`).
pub(crate) fn newer(a: &str, b: &str) -> bool {
    let parts = |s: &str| version_part(s).split('.').map(|p| p.parse::<u64>().unwrap_or(0)).collect::<Vec<u64>>();
    parts(a) > parts(b)
}

/// The end of an update (its start while it has none).
fn end_of(u: &model::Update) -> u64 {
    u.end_ms.unwrap_or(u.start_ms).max(u.start_ms)
}

/// Each import's (`teslamate`, `teslafi`) update of the same install ([`same_install`]) with a version: TeslaMate's
/// update history has the install's own times, TeslaFi's the polls around the change. Of several of one import, the
/// one that ended nearest `to_ms` (the others are other installs: [`joined`] leaves only that one out); the imports in
/// that order, nearest first. The version alone ([`version_part`]: TeslaMate's build hash left out).
fn import_named(rows: &[UpdateRow], from_ms: u64, to_ms: u64) -> Vec<(String, &'static str)> {
    let mut out: Vec<(u64, String, &'static str)> = Vec::new();
    for site in model::ImportSite::ALL {
        let near = rows
            .iter()
            .filter(|u| !crate::firmware::is_fingerprint(u.id) && u.update.source.site() == Some(site))
            .filter(|u| same_install(&u.update, from_ms, to_ms))
            .min_by_key(|u| end_of(&u.update).abs_diff(to_ms));
        if let Some(u) = near
            && valid_version(version_part(&u.update.version))
        {
            out.push((end_of(&u.update).abs_diff(to_ms), version_part(&u.update.version).to_string(), site.word()));
        }
    }
    out.sort_by_key(|c| c.0);
    out.into_iter().map(|(_, v, s)| (v, s)).collect()
}

/// The version of the candidates (best first) an update shows: the first; the others that do not agree with it
/// ([`agree`]) are kept to be shown beside.
fn settle(cands: Vec<(String, &'static str)>) -> Named {
    let Some((v, s)) = cands.first().cloned() else { return Named::default() };
    let mut others: Vec<VersionOther> = Vec::new();
    for (cv, cs) in cands {
        if !agree(&cv, &v) && !others.iter().any(|o| agree(&o.version, &cv)) {
            others.push(VersionOther { version: cv, source: cs });
        }
    }
    Named { version: Some(v), source: Some(s), others }
}

/// Whether an update row's start and end are two readings, the last one of the old version and the first one of the
/// new, not when an install began and ended: TeslaFi's history (worked out from the polls around a change) and a live
/// input's version change. It was installed somewhere between them, how long it took is not known.
pub(crate) fn between_readings(u: &model::Update) -> bool {
    u.source == model::Source::Teslafi || input_update(u)
}

/// When an update row says the version changed: where only two readings are known ([`between_readings`]) the first one
/// of the new version (the start may be weeks before it), else the row's own start. The one time the updates are
/// ordered, paged, picked for a period and compared by, on every page.
pub(crate) fn changed_ms(u: &model::Update) -> u64 {
    if between_readings(u) { end_of(u) } else { u.start_ms }
}

/// The order of the lists, oldest first: by when the version changed ([`changed_ms`]), then by id.
fn by_change(u: &UpdateRow) -> (u64, u64) {
    (changed_ms(&u.update), u.id)
}

/// Whether the list with `filter` makes one row of the rows of one install ([`listed_from`]).
fn settles(filter: Option<super::SourceFilter>) -> bool {
    matches!(filter, None | Some(super::SourceFilter::Import(None)))
}

/// Of the car's rows `all`, those left out because TeslaFi's window (the polls around a change, days or weeks apart)
/// and TeslaMate's own install of that version inside it are one install: TeslaFi's row goes for TeslaMate's exact
/// times. TeslaMate's go instead when an owner typed a version on TeslaFi's row and none on them. Only rows that are
/// `visible` stand for another, so no install is left out for a row nobody sees.
fn windows_told(
    all: &[UpdateRow],
    typed: &TypedAll,
    visible: impl Fn(&UpdateRow) -> bool,
) -> std::collections::HashSet<u64> {
    let mut gone = std::collections::HashSet::new();
    for f in all.iter().filter(|u| u.update.source == model::Source::Teslafi && visible(u)) {
        let v = version_part(&f.update.version);
        if v.is_empty() {
            continue;
        }
        let from = f.update.start_ms.saturating_sub(SAME_INSTALL_SLACK_MS);
        let to = end_of(&f.update).saturating_add(SAME_INSTALL_SLACK_MS);
        let exact: Vec<u64> = all
            .iter()
            .filter(|u| u.update.source == model::Source::Teslamate && version_part(&u.update.version) == v)
            .filter(|u| (from..=to).contains(&end_of(&u.update)) && visible(u))
            .map(|u| u.id)
            .collect();
        if exact.is_empty() {
            continue;
        }
        if typed.contains_key(&f.id) {
            gone.extend(exact.into_iter().filter(|id| !typed.contains_key(id)));
        } else {
            gone.insert(f.id);
        }
    }
    gone
}

/// The car's update rows `all` (oldest start first; `typed`: the versions typed on them, [`typed_all`]) as the lists
/// show them before installs are joined ([`Naming::shown`]): with every source, or every import, an update both
/// imports have is one row, the site's that the span shows where both cover the time ([`Sites`]), else TeslaMate's
/// when it lies in TeslaFi's window ([`windows_told`]), else the earlier one of two of the same version within
/// [`TWIN_MS`]. One source alone (`import:teslamate`, `smo`, ...) shows its own rows whatever was chosen.
/// Versions match by [`version_part`] (TeslaMate's text has the build hash, TeslaFi's and the inputs' not). Of two
/// rows of one install, the one an owner typed a version on is kept, never the one without it: an owner's override
/// is never folded away. With `stand_in` (the module firmware history, [`history_updates`]), an import's row is kept
/// even then, the live input's typed change goes instead, and the import row's id is noted with that change's.
fn listed_from(
    e: &Engine,
    car: CarId,
    typed: &TypedAll,
    all: Vec<UpdateRow>,
    filter: Option<super::SourceFilter>,
    mut stand_in: Option<&mut std::collections::HashMap<u64, u64>>,
) -> QResult<Vec<UpdateRow>> {
    if !settles(filter) {
        let keep = |u: &UpdateRow| filter.is_none_or(|f| f.keeps(u.update.source, u.update.inputs));
        return Ok(all.into_iter().filter(keep).collect());
    }
    let two_sites = model::ImportSite::ALL.iter().all(|s| all.iter().any(|u| u.update.source.site() == Some(*s)));
    let sites = if two_sites { super::system::Sites::new(e, car)? } else { super::system::Sites::default() };
    let typed_on = |id: u64| typed.contains_key(&id);
    let live = |k: &UpdateRow| input_update(&k.update) && !crate::firmware::is_fingerprint(k.id);
    // (a window between two readings is shown when its site is the one shown anywhere in it: the other site's span at
    // its ends does not say what came between them, and an install of the other site hidden in there is told by it)
    let visible = |u: &UpdateRow| {
        let up = &u.update;
        filter.is_none_or(|f| f.keeps(up.source, up.inputs))
            && sites.keeps_within(up.source, up.start_ms, changed_ms(up))
    };
    let told = windows_told(&all, typed, visible);
    let mut out: Vec<UpdateRow> = Vec::with_capacity(all.len());
    for u in all {
        if told.contains(&u.id) || !visible(&u) {
            continue;
        }
        let up = &u.update;
        let v = version_part(&up.version);
        if v.is_empty() {
            out.push(u);
            continue;
        }
        let site = up.source.site();
        // the other import's row of this version within a day (both imports read this install)
        let site_twin = |k: &UpdateRow| {
            site.is_some_and(|s| k.update.source.site().is_some_and(|o| o != s))
                && k.update.start_ms.saturating_add(TWIN_MS) >= up.start_ms
                && version_part(&k.update.version) == v
        };
        // one install several live inputs (the Tesla API, TeslaFi, local TeslaMate) each saw change, or an import
        // has too: one row, the import's (its own times), else the first input's. Each input's row starts when it
        // last said the old version, which differs input by input: they are judged by their ends, the first reading
        // of the new version.
        let twin_of = |k: &UpdateRow| {
            other_source(k) && version_part(&k.update.version) == v && end_of(&k.update).abs_diff(end_of(up)) <= TWIN_MS
        };
        let is_live = live(&u);
        let beaten: Vec<u64> = out.iter().filter(|k| site_twin(k) || (is_live && twin_of(k))).map(|k| k.id).collect();
        let mut gone: Vec<u64> = Vec::new();
        if !beaten.is_empty() {
            if !typed_on(u.id) {
                continue;
            }
            // the owner's version typed on this one: it is the row kept, its twins without one go (but an import's,
            // in the firmware history: kept, this one's version noted for it, and this one goes)
            let mut stands = false;
            for id in beaten {
                if typed_on(id) {
                    continue;
                }
                let import = out.iter().any(|k| k.id == id && k.update.source.site().is_some());
                match stand_in.as_deref_mut() {
                    Some(m) if is_live && import => {
                        m.insert(id, u.id);
                        stands = true;
                    }
                    _ => gone.push(id),
                }
            }
            if stands {
                out.retain(|k| !gone.contains(&k.id));
                continue;
            }
        }
        if site.is_some() {
            // a live input's rows of this install go for the import's, unless an owner typed a version on one: then
            // that one stays the install's row (in the firmware history, the import's stays, that version noted)
            let mut typed_live = None;
            for k in out.iter().filter(|k| live(k) && twin_of(k)) {
                if typed_on(k.id) {
                    typed_live.get_or_insert(k.id);
                    if stand_in.is_none() {
                        continue;
                    }
                }
                gone.push(k.id);
            }
            if let Some(l) = typed_live
                && !typed_on(u.id)
            {
                match stand_in.as_deref_mut() {
                    Some(m) => {
                        m.insert(u.id, l);
                    }
                    None => {
                        out.retain(|k| !gone.contains(&k.id));
                        continue;
                    }
                }
            }
        }
        out.retain(|k| !gone.contains(&k.id));
        out.push(u);
    }
    Ok(out)
}

/// A row's own version (not a fingerprint update's): typed by an admin (`typed`: the car's, [`typed_all`]), else the
/// row's, the version alone ([`version_part`]).
fn row_named(typed: &TypedAll, u: &UpdateRow) -> Named {
    if let Some(t) = typed.get(&u.id) {
        return Named { version: Some(t.version.clone()), source: Some("owner"), others: Vec::new() };
    }
    let v = Some(version_part(&u.update.version).to_string()).filter(|v| !v.is_empty());
    let source = v.as_ref().map(|_| row_source(u));
    Named { version: v, source, others: Vec::new() }
}

/// Where a row's own version came from: its import's site, the API input that gave it, else `owner`.
fn row_source(u: &UpdateRow) -> &'static str {
    if let Some(site) = u.update.source.site() {
        return site.word();
    }
    [model::Input::TeslaApi, model::Input::TeslafiApi, model::Input::TeslamateLocal]
        .into_iter()
        .find(|i| u.update.inputs.contains(*i))
        .map_or("owner", |i| model::Origin::from(i).kind())
}

/// How long after a fingerprint update a live input's new version still names it.
pub(crate) const INPUT_NAME_WINDOW_MS: u64 = 24 * 3600 * 1000;

/// How a live input's stretches name an update ([`input_named`]), in the order they are tried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rule {
    /// The first version the input began reporting from `to_ms` until a day after it (what it said right after the
    /// new set appeared, even when it said that version before too: it may predate the window, or the window be
    /// wrong), unless that is a version the update replaced (an input that first answered after the install with
    /// what it had kept from before it).
    After,
    /// The newest one it changed to between `from_ms` and `to_ms` that is not the one it said before `from_ms` (the
    /// input saw the update before the logs did).
    During,
    /// The one it began reporting in the window (or before it, across a gap in the readings only: the window is
    /// days wide then) and still reported after the new set appeared, unless that is a version the update replaced
    /// (an input that polled once more before it noticed). A version an input said while the old set was still seen
    /// is the old one.
    Holding,
}

const RULES: [Rule; 3] = [Rule::After, Rule::During, Rule::Holding];

/// The versions the live inputs said the car ran after the fingerprint update `ev` (its old set last seen at
/// `from_ms`, the new one first at `to_ms`): each [`Rule`] in turn across every input, the inputs in the car's order
/// (`order`: its `source_order`), so one input's version begun right after the update wins over
/// another's held from before; that one first, then each other input's by its first rule that names one (shown
/// beside when it disagrees). The version the update replaced, never: one an input said before the new set appeared
/// and changed away from in or right after the window, or `before` (what the update before it shows). `seen`: the
/// car's input versions.
fn input_named(
    order: model::SourceOrder,
    seen: &[crate::records::VersionSeen],
    ev: &crate::firmware::FwEvent,
    before: Option<&str>,
) -> Vec<(String, model::Input)> {
    let (from_ms, to_ms) = (ev.from_ms, ev.to_ms);
    let mut inputs: Vec<model::Input> = seen.iter().map(|s| s.input).collect();
    if inputs.is_empty() {
        return Vec::new();
    }
    inputs.sort_by_key(|&i| order.rank(i));
    inputs.dedup();
    let per: Vec<(model::Input, Vec<&crate::records::VersionSeen>)> =
        inputs.into_iter().map(|i| (i, seen.iter().filter(|s| s.input == i).collect())).collect();
    let replaced = replaced_versions(&per, before, from_ms, to_ms);
    let pick = |mine: &[&crate::records::VersionSeen], rule| {
        pick_named(mine, from_ms, to_ms, ev.gap, rule, &replaced).map(|s| version_part(&s.version).to_string())
    };
    let Some((winner, first)) =
        RULES.iter().find_map(|&rule| per.iter().find_map(|(input, mine)| pick(mine, rule).map(|v| (*input, v))))
    else {
        return Vec::new();
    };
    let mut out = vec![(first, winner)];
    for (input, mine) in per.iter().filter(|(i, _)| *i != winner) {
        if let Some(v) = RULES.iter().find_map(|&rule| pick(mine, rule)) {
            out.push((v, *input));
        }
    }
    out
}

/// The versions an update in `[from_ms, to_ms]` replaced, as far as anything says: one an input said before the new
/// set appeared and changed away from between `from_ms` and a day after `to_ms` (a version it began saying after
/// the new set and changed away from the same day is a hotfix after this update, not the one it replaced), and
/// `before`, the version the update before it shows.
fn replaced_versions(
    per: &[(model::Input, Vec<&crate::records::VersionSeen>)],
    before: Option<&str>,
    from_ms: u64,
    to_ms: u64,
) -> Vec<String> {
    let until = to_ms.saturating_add(INPUT_NAME_WINDOW_MS);
    let mut out: Vec<String> = Vec::new();
    for (_, mine) in per {
        for k in 1..mine.len() {
            if !agree(&mine[k].version, &mine[k - 1].version)
                && mine[k - 1].first_ms < to_ms
                && (from_ms..=until).contains(&mine[k].first_ms)
            {
                out.push(version_part(&mine[k - 1].version).to_string());
            }
        }
    }
    out.extend(before.map(|b| version_part(b).to_string()));
    out
}

/// [`input_named`]'s `rule` for one input's stretches (oldest first): the stretch that names the update, if one does.
/// `gap`: no readings for a whole day or more inside the window.
fn pick_named<'a>(
    mine: &[&'a crate::records::VersionSeen],
    from_ms: u64,
    to_ms: u64,
    gap: bool,
    rule: Rule,
    replaced: &[String],
) -> Option<&'a crate::records::VersionSeen> {
    let ok = |s: &&&crate::records::VersionSeen| valid_version(version_part(&s.version));
    let fresh = |s: &&&crate::records::VersionSeen| !replaced.iter().any(|r| agree(r, &s.version));
    match rule {
        Rule::After => {
            let until = to_ms.saturating_add(INPUT_NAME_WINDOW_MS);
            mine.iter().filter(ok).filter(fresh).find(|s| (to_ms..=until).contains(&s.first_ms)).copied()
        }
        Rule::During => {
            let before = mine.iter().rev().find(|s| s.first_ms < from_ms).map(|s| s.version.as_str());
            let changed = |k: usize| k.checked_sub(1).is_some_and(|j| !agree(&mine[j].version, &mine[k].version));
            (0..mine.len())
                .rev()
                .filter(|&k| {
                    let s = mine[k];
                    (from_ms..to_ms).contains(&s.first_ms) && before.is_none_or(|b| !agree(b, &s.version)) && changed(k)
                })
                .map(|k| &mine[k])
                .find(ok)
                .copied()
        }
        Rule::Holding => mine
            .iter()
            .filter(ok)
            .rev()
            .find(|s| s.first_ms < to_ms && s.last_ms >= to_ms)
            .filter(|s| gap || s.first_ms >= from_ms)
            .filter(fresh)
            .copied(),
    }
}

/// The row of `all[i]`: its version, the stretch until the next update, the charges in that stretch and the pack's
/// readings (of `days`, the days the car has logs of).
fn view(n: &Naming, c: &Car, all: &[UpdateRow], i: usize, shown: &Shown, days: &BTreeSet<u32>) -> QResult<UpdateView> {
    let e = n.e;
    let u = &all[i];
    let up = &u.update;
    let now = crate::now_ms();
    let changed = changed_ms(up);
    let readings = between_readings(up);
    let until = all.get(i + 1).map(|n| changed_ms(&n.update));
    let prev_end = i.checked_sub(1).map(|j| end_of(&all[j].update));
    let Named { version, source: version_source, others: version_others } = n.named(u)?;
    let from = up.end_ms.unwrap_or(up.start_ms);
    let (mut charges, mut ranges) = (0u64, Vec::new());
    let to = until.unwrap_or(now.saturating_add(1)).max(from);
    each::<Charge>(e, c.id, from, to, None, shown, false, |ch| {
        charges += 1;
        if ranges.len() < 10_000
            && let Some(v) = full_range_of(&ch)
        {
            ranges.push(v);
        }
        Ok(true)
    })?;
    ranges.sort_by(f64::total_cmp);
    let full_range = match ranges.len() {
        0 => None,
        n if n % 2 == 1 => Some(ranges[n / 2]),
        n => Some((ranges[n / 2 - 1] + ranges[n / 2]) / 2.0),
    };
    let site = up.source.site();
    let fw = n.event(u.id).cloned();
    // (one source alone shows the row's own times)
    let dated = n.dated(u.id).filter(|d| (up.start_ms, up.end_ms) == (d.start_ms, Some(d.end_ms)));
    let named_by = match (&fw, version_source) {
        (Some(_), Some("owner")) => Some("owner"),
        (Some(_), Some(_)) => Some("auto"),
        _ => None,
    };
    Ok(UpdateView {
        id: u.id.to_string(),
        car: CarRef(c.id),
        start_ms: up.start_ms,
        end_ms: up.end_ms,
        changed_ms: changed,
        until_ms: until,
        // between two readings, or across a gap in them, how long it took is not known, unless TeslaMate says it
        duration_ms: (!readings && dated.map_or(!fw.as_ref().is_some_and(|f| f.gap), |d| d.install))
            .then_some(up.end_ms.unwrap_or(now).saturating_sub(up.start_ms)),
        since_previous_ms: prev_end.map(|p| changed.saturating_sub(p)),
        version,
        version_source,
        version_others,
        detected_by: if let Some(site) = site {
            site.word()
        } else if fw.is_some() {
            "fingerprint"
        } else if other_source(u) {
            row_source(u)
        } else {
            "ota_status"
        },
        build_id: fw.as_ref().map(|f| f.set.clone()),
        changed_modules: fw.as_ref().map(super::firmware::modules_of).unwrap_or_default(),
        changes: fw.as_ref().map(super::firmware::changes_of).unwrap_or_default(),
        named_by,
        between_ms: match &fw {
            Some(f) => Some([f.from_ms, f.to_ms]),
            None => (readings && changed > up.start_ms).then_some([up.start_ms, changed]),
        },
        readings_gap: fw.as_ref().is_some_and(|f| f.gap),
        dated_by: dated.map(|d| d.by),
        charges,
        full_range_km: r(full_range, 1),
        // (an install still going on has not begun its stretch yet)
        full_pack_kwh: r(up.end_ms.and_then(|_| super::battery::kept_full_pack(e, c.id, days, from, to)), 2),
        from: super::Sources::of(up.source, up.inputs),
    })
}

/// A current version ([`current`]): the version, where it came from, since when, and whether it is the car settings'
/// typed one.
pub(crate) type Current = (Option<String>, Option<&'static str>, Option<u64>, bool);

/// What the car runs now (`all`: its updates as the list shows them, oldest first), where that came from, since
/// when, and whether it is the car settings' typed version:
///
/// 1. a version an admin typed on the newest update;
/// 2. else the version a live input reads (the inputs in their order) when it read it after the newest update
///    came ([`changed_ms`]), unless it is one it began saying before that update started while the update names
///    another, or names none and the car's fingerprints found it (the input still says the version from before);
/// 3. else the newest update's version, however it was named ([`named_of`]: from the other sources by itself);
/// 4. else [`before_unnamed`].
fn current(n: &Naming, c: &Car, all: &[UpdateRow]) -> QResult<Current> {
    let e = n.e;
    let newest = match all.last() {
        Some(u) => Some((u, n.version(u)?)),
        None => None,
    };
    if let Some((u, (v, Some("owner")))) = &newest {
        return Ok((v.clone(), Some("owner"), Some(u.update.end_ms.unwrap_or(u.update.start_ms)), false));
    }
    let live = super::now::off_can_now(e, c.id, crate::now_ms())?.version;
    let live = match live {
        Some(l) => match &newest {
            Some((u, (v, _))) => {
                let after = l.at_ms >= changed_ms(&u.update);
                // (an input that read again after the update, still saying the version from before it)
                let held = match v {
                    Some(v) if agree(v, &l.value) => false,
                    None if !crate::firmware::is_fingerprint(u.id) => false,
                    _ => crate::records::input_versions(e.db(), c.id)?
                        .iter()
                        .rev()
                        .find(|s| s.input == l.input && s.version == l.value)
                        .is_none_or(|s| s.first_ms < u.update.start_ms),
                };
                (after && !held).then_some(l)
            }
            None => Some(l),
        },
        None => None,
    };
    if let Some(l) = live {
        let since = match &newest {
            Some((u, (v, _))) if v.as_ref().is_none_or(|v| agree(v, &l.value)) => {
                Some(u.update.end_ms.unwrap_or(u.update.start_ms))
            }
            _ => crate::records::input_versions(e.db(), c.id)?
                .iter()
                .rev()
                .find(|s| s.input == l.input && s.version == l.value)
                .map(|s| s.first_ms),
        };
        return Ok((Some(l.value), Some(model::Origin::from(l.input).kind()), since, false));
    }
    if let Some((u, (v @ Some(_), s))) = &newest {
        return Ok((v.clone(), *s, Some(u.update.end_ms.unwrap_or(u.update.start_ms)), false));
    }
    before_unnamed(n, all)
}

/// What the car runs when its newest update (the last of `all`) has no name, and whether it is the car settings'
/// typed version (`software_version_typed`):
///
/// 1. the typed version when it is newer than the newest named version before (an owner who typed the version of
///    the install no source named), or when no update was ever named; since the newest update's end;
/// 2. else the newest named version before it (the summary's `build_changed_since` then says the builds changed),
///    since its end.
///
/// `n`: what naming reads, read once ([`Naming`]): each update before is named from it, no store read per update.
pub(crate) fn before_unnamed(n: &Naming, all: &[UpdateRow]) -> QResult<Current> {
    let typed = super::fleet::settings_of(n.e, n.car)?.software_version_typed.filter(|t| valid_version(t.trim()));
    let newest_end = all.last().map(|u| end_of(&u.update));
    let mut named = None;
    for u in all.iter().rev().skip(1) {
        if let (Some(v), s) = n.version(u)? {
            named = Some((v, s, end_of(&u.update)));
            break;
        }
    }
    Ok(match (named, typed) {
        (Some((v, _, _)), Some(t)) if newer(&t, &v) => (Some(t), Some("owner"), newest_end, true),
        (Some((v, s, end)), _) => (Some(v), s, Some(end), false),
        (None, Some(t)) => (Some(t), Some("owner"), newest_end, true),
        (None, None) => (None, None, newest_end, false),
    })
}

/// `/cars/{car}/updates`: the updates that came in the period ([`changed_ms`]), newest first, and a summary of them
/// (the current version is the car's, whatever the period).
pub fn updates(e: &Engine, car: CarId, period: &Period, paging: &Paging) -> QResult<Scoped<Updates>> {
    let c = car_of(e, car)?;
    let (a, b) = period.bounds()?;
    let limit = paging.limit()?;
    // (`updates-2`: a cursor from when the list went by the rows' starts is refused, never read as another place in it)
    let sig = format!("updates-2|{car}|{}", period.sig());
    let after = read_after(paging, &sig)?;
    let naming = Naming::new(e, car)?;
    let all = naming.shown(None)?;
    let shown = Shown::new(e, car, None)?;
    let sel: Vec<usize> = (0..all.len()).filter(|&i| (a..b).contains(&changed_ms(&all[i].update))).collect();
    let mut gaps: Vec<u64> = sel
        .iter()
        .filter_map(|&i| {
            let p = i.checked_sub(1)?;
            Some(changed_ms(&all[i].update).saturating_sub(end_of(&all[p].update)))
        })
        .collect();
    gaps.sort_unstable();
    let key = |i: usize| (changed_ms(&all[i].update) as f64, all[i].id.to_string());
    let page: Vec<usize> = sel
        .iter()
        .rev()
        .copied()
        .filter(|&i| after.as_ref().is_none_or(|k| cmp_key(&key(i), k, true) == Ordering::Greater))
        .take(limit + 1)
        .collect();
    let more = page.len() > limit;
    let mut items = Vec::with_capacity(page.len().min(limit));
    let days = crate::records::meta(e.db(), car)?.days;
    for &i in page.iter().take(limit) {
        items.push(view(&naming, &c, &all, i, &shown, &days)?);
    }
    let next = match page.get(limit.saturating_sub(1)) {
        Some(&i) if more => Some(super::make_after(&key(i), &sig)?),
        _ => None,
    };
    let (cv, cs, since, setting) = current(&naming, &c, &all)?;
    let (changed_since, named_end) = build_changed_since(&naming, &all)?;
    // after a build change the version shown is the last named one: it ran from when it was named until the change
    // (never from the change itself: that is the unnamed update's end); the car settings' typed version is the one
    // after the change
    let since = match changed_since {
        Some(t) if !setting => since.filter(|s| *s < t).or(named_end.filter(|s| *s < t)),
        _ => since,
    };
    let median = match gaps.len() {
        0 => None,
        n if n % 2 == 1 => Some(gaps[n / 2]),
        n => Some((gaps[n / 2 - 1] + gaps[n / 2]) / 2),
    };
    let summary = UpdatesSummary {
        count: sel.len() as u64,
        median_gap_ms: median,
        current_version: cv,
        current_version_source: cs,
        current_version_since_ms: since,
        build_changed_since: changed_since,
        last_update: match all.last() {
            Some(u) => {
                let (version, version_source) = naming.version(u)?;
                Some(LastUpdate {
                    id: u.id.to_string(),
                    start_ms: u.update.start_ms,
                    end_ms: u.update.end_ms,
                    changed_ms: changed_ms(&u.update),
                    version,
                    version_source,
                })
            }
            None => None,
        },
    };
    Ok(scoped(&c, Updates { items, next, summary }))
}

/// When the module builds changed after the newest named version: the end of the oldest fingerprint update without
/// a version after the newest update with one (null: none since, or no update was ever named); and the end of that
/// named update (null: none named).
fn build_changed_since(n: &Naming, all: &[UpdateRow]) -> QResult<(Option<u64>, Option<u64>)> {
    let mut since = None;
    for u in all.iter().rev() {
        let (v, _) = n.version(u)?;
        if v.is_some() {
            return Ok((since, Some(u.update.end_ms.unwrap_or(u.update.start_ms))));
        }
        if crate::firmware::is_fingerprint(u.id) {
            since = Some(u.update.end_ms.unwrap_or(u.update.start_ms));
        }
    }
    Ok((None, None))
}

/// One update as `PATCH` answers it: the row with the car's zone.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UpdateOne {
    #[serde(flatten)]
    pub update: UpdateView,
    pub time_zone: String,
}

/// `PATCH /cars/{car}/updates/{update}` `{ version }`: an admin names the version of an update (`None` forgets the
/// typed one, so an imported version shows again). `no_such_update` for an id the car has not.
pub fn set_version(e: &Engine, car: CarId, id: u64, version: Option<&str>) -> QResult<UpdateOne> {
    let c = car_of(e, car)?;
    let all = all_updates(e, car)?;
    let i = all.iter().position(|u| u.id == id).ok_or(QueryError::NotFound("no_such_update"))?;
    match version.map(str::trim) {
        Some(v) if !valid_version(v) => return Err(QueryError::invalid("version", "A version such as 2026.38.4.")),
        // a fingerprint update's name is kept with its fingerprint set, so later updates to the same set get it
        v if crate::firmware::is_fingerprint(id) => {
            if !e.fw_set_name(car, id, v)? {
                return Err(QueryError::NotFound("no_such_update"));
            }
        }
        v => set_typed(e, car, id, v)?,
    }
    let shown = Shown::new(e, car, None)?;
    // a fingerprint update's row is written again with its name: read after the change
    let naming = Naming::new(e, car)?;
    let all = if crate::firmware::is_fingerprint(id) { naming.rows.clone() } else { all };
    let i = all.iter().position(|u| u.id == id).unwrap_or(i);
    // among the updates the list shows (its neighbours there), unless it is one the list leaves out
    let listed = naming.shown(None)?;
    let (all, i) = match listed.iter().position(|u| u.id == id) {
        Some(k) => (listed, k),
        None => {
            let mut all = all;
            all.sort_by_key(by_change);
            let i = all.iter().position(|u| u.id == id).unwrap_or(i);
            (all, i)
        }
    };
    let days = crate::records::meta(e.db(), car)?.days;
    Ok(UpdateOne { update: view(&naming, &c, &all, i, &shown, &days)?, time_zone: c.time_zone.clone() })
}

/// The update's start and end, for the change's live event: with the time the lists show it at, where another source
/// dates it ([`Dated`]).
pub fn update_span(e: &Engine, car: CarId, id: u64) -> QResult<(u64, u64)> {
    let u: UpdateRow = e.db().get(car, id)?.ok_or(QueryError::NotFound("no_such_update"))?;
    let (start, end) = (u.update.start_ms, u.update.end_ms.unwrap_or(u.update.start_ms));
    let dated = if crate::firmware::is_fingerprint(id) { Naming::new(e, car)?.dated(id) } else { None };
    Ok(dated.map_or((start, end), |d| (start.min(d.start_ms), end.max(d.end_ms))))
}

// ---------------------------------------------------------------- /fleet/versions

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VersionRow {
    pub car: CarRef,
    pub name: String,
    pub version: Option<String>,
    pub version_source: Option<&'static str>,
    pub build_changed_since: Option<u64>,
    /// When the newest update ended.
    pub last_update_ms: Option<u64>,
    pub time_zone: String,
}

/// `/fleet/versions`: each car's current version (as its updates' summary gives it), in car id order; `search`
/// matches the name and the version. Walks the cars after the cursor and stops once the page is full.
pub fn versions(e: &Engine, cars: &[CarId], search: Option<&str>, paging: &Paging) -> QResult<List<VersionRow>> {
    let limit = paging.limit()?;
    let needle = search.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());
    let sig = format!("versions|{cars:?}|{needle:?}");
    let after = read_after(paging, &sig)?;
    let mut ids = cars.to_vec();
    ids.sort_unstable();
    ids.dedup();
    let mut items = Vec::new();
    let mut more = false;
    for car in ids {
        let key = (car as f64, String::new());
        if after.as_ref().is_some_and(|k| cmp_key(&key, k, false) != Ordering::Greater) {
            continue;
        }
        let c = car_of(e, car)?;
        let naming = Naming::new(e, car)?;
        let all = naming.shown(None)?;
        let (version, version_source, _, _) = current(&naming, &c, &all)?;
        let row = VersionRow {
            car: CarRef(car),
            name: c.name.clone(),
            version,
            version_source,
            build_changed_since: build_changed_since(&naming, &all)?.0,
            last_update_ms: all.last().map(|u| u.update.end_ms.unwrap_or(u.update.start_ms)),
            time_zone: c.time_zone.clone(),
        };
        if let Some(n) = &needle
            && !row.name.to_lowercase().contains(n.as_str())
            && !row.version.as_deref().is_some_and(|v| v.to_lowercase().contains(n.as_str()))
        {
            continue;
        }
        if items.len() == limit {
            more = true;
            break;
        }
        items.push(row);
    }
    let next = match items.last() {
        Some(last) if more => Some(super::make_after(&(last.car.0 as f64, String::new()), &sig)?),
        _ => None,
    };
    Ok(List { items, next, total: None })
}

// ---------------------------------------------------------------- /cars/{car}/events

/// The event types a car's events list knows.
pub const EVENT_TYPES: [&str; 8] = mqtt::Event::TYPES;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EventRow {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub at_ms: u64,
    pub topic: String,
    pub retained: bool,
    /// Exactly what MQTT publishes.
    pub payload: serde_json::Value,
}

/// `types=` checked: `400` on `types` for one the list does not know. Absent: all.
pub fn parse_types(s: Option<&str>) -> QResult<Vec<&'static str>> {
    let Some(s) = s.map(str::trim).filter(|s| !s.is_empty()) else { return Ok(EVENT_TYPES.to_vec()) };
    let mut out = Vec::new();
    for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let t = EVENT_TYPES.iter().find(|t| **t == part).ok_or_else(|| {
            QueryError::bad(
                "types",
                "drive_started, drive_ended, charge_started, charge_ended, software_changed, user_present, \
                 update_offered or update_gone",
            )
        })?;
        if !out.contains(t) {
            out.push(*t);
        }
    }
    Ok(out)
}

/// The MQTT settings events are rendered with: those saved under the `mqtt` setting, else the defaults (the default
/// prefix, metric units, no positions).
pub fn mqtt_settings(e: &Engine) -> QResult<mqtt::Settings> {
    Ok(e.db().setting("mqtt")?.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default())
}

fn message(layout: &mqtt::Layout, ev: &mqtt::Event) -> (String, serde_json::Value) {
    let m = mqtt::render::event_message(layout, ev);
    let payload = serde_json::from_str(&m.payload).unwrap_or(serde_json::Value::String(m.payload));
    (m.topic, payload)
}

/// `/cars/{car}/events`: the car's events newest first, each as MQTT publishes it with `settings` (its prefix, units
/// and whether positions go out). Drives and charges are read newest first, and reading stops once the page is full.
/// `user_present` is sent by MQTT as it happens and kept nowhere, so it gives no rows.
pub fn events(
    e: &Engine,
    car: CarId,
    types: &[&'static str],
    period: &Period,
    paging: &Paging,
    settings: &mqtt::Settings,
) -> QResult<Scoped<List<EventRow>>> {
    let c = car_of(e, car)?;
    let (a, b) = period.bounds()?;
    let limit = paging.limit()?;
    let mut tsorted = types.to_vec();
    tsorted.sort_unstable();
    let sig = format!("events|{car}|{tsorted:?}|{}", period.sig());
    let after = read_after(paging, &sig)?;
    let layout =
        mqtt::Layout::new(settings).map_err(|err| QueryError::Engine(crate::Error::Damaged(err.to_string())))?;
    let has = |t: &str| types.contains(&t);
    let past = |k: &(f64, String)| after.as_ref().is_none_or(|x| cmp_key(k, x, true) == Ordering::Greater);
    // nothing after the cursor's time (an event never comes before its row's start)
    let top = after.as_ref().map_or(b, |k| b.min((k.0 as u64).saturating_add(1)));
    let shown = Shown::new(e, car, None)?;
    let places = e.places();
    let name_at = |p: Option<&model::Position>| p.and_then(|p| places.place_at(p.lat, p.lon)).map(|pl| pl.name.clone());
    let now = crate::now_ms();
    let mut best: Best<EventRow> = Best::new(limit + 1, true, after.clone());
    let row = |kind: &'static str, rid: &str, at: u64, topic: String, payload| EventRow {
        id: format!("{kind}:{rid}"),
        kind,
        at_ms: at,
        topic,
        retained: false,
        payload,
    };
    let reach = a.saturating_sub(super::reports::LONGEST_DRIVE_MS);
    if has("drive_started") || has("drive_ended") {
        let live = super::drives::ctx(e, &c)?.live;
        let mut rated = super::drives::RatedWhenNeeded::default();
        let mut n = 0usize;
        each::<Drive>(e, car, reach, top, None, &shown, true, |d| {
            let (sp, ep) = (name_at(d.start.as_ref()), name_at(d.end.as_ref()));
            let id = d.id.to_string();
            if has("drive_ended") && live != Some(d.id) && (a..b).contains(&d.end_ms) {
                let k = (d.end_ms as f64, format!("drive_ended:{id}"));
                if past(&k) {
                    // (with the energy and the top speed its page shows)
                    let drive = Box::new(rated.as_ended(e, &c, &d)?);
                    let (t, p) =
                        message(&layout, &mqtt::Event::DriveEnded { drive, start_place: sp.clone(), end_place: ep });
                    best.offer(k, row("drive_ended", &id, d.end_ms, t, p));
                    n += 1;
                }
            }
            if has("drive_started") && (a..b).contains(&d.start_ms) {
                let k = (d.start_ms as f64, format!("drive_started:{id}"));
                if past(&k) {
                    let (t, p) =
                        message(&layout, &mqtt::Event::DriveStarted { drive: Box::new(d.clone()), start_place: sp });
                    best.offer(k, row("drive_started", &id, d.start_ms, t, p));
                    n += 1;
                }
            }
            // drives don't overlap: every older one's events come before these
            Ok(n <= limit)
        })?;
    }
    if has("charge_started") || has("charge_ended") {
        let cx = super::charges::ctx(e, &c)?;
        let mut n = 0usize;
        each::<Charge>(e, car, reach, top, None, &shown, true, |mut ch| {
            let place = name_at(ch.position.as_ref());
            // (as the lists show it: an import's amount of unknown currency is no cost)
            ch.cost = super::charges::cost_of(e, &c, &ch)?.map(|k| k.amount);
            let id = ch.id.to_string();
            if has("charge_ended") && cx.live != Some(ch.id) && (a..b).contains(&ch.end_ms) {
                let k = (ch.end_ms as f64, format!("charge_ended:{id}"));
                if past(&k) {
                    // (with the energies and the kind its page shows)
                    let charge = Box::new(super::charges::as_ended(e, &ch, &cx)?);
                    let (t, p) = message(&layout, &mqtt::Event::ChargeEnded { charge, place: place.clone() });
                    best.offer(k, row("charge_ended", &id, ch.end_ms, t, p));
                    n += 1;
                }
            }
            if has("charge_started") && (a..b).contains(&ch.start_ms) {
                let k = (ch.start_ms as f64, format!("charge_started:{id}"));
                if past(&k) {
                    let (t, p) = message(
                        &layout,
                        &mqtt::Event::ChargeStarted {
                            charge: Box::new(super::charges::as_started(e, &ch, &cx)?),
                            place,
                        },
                    );
                    best.offer(k, row("charge_started", &id, ch.start_ms, t, p));
                    n += 1;
                }
            }
            Ok(n <= limit)
        })?;
    }
    if has("software_changed") {
        let naming = Naming::new(e, car)?;
        for u in naming.shown(None)?.iter().rev() {
            let Some(at) = u.update.end_ms.filter(|t| *t <= now) else { continue };
            if !(a..b).contains(&at) {
                continue;
            }
            let id = u.id.to_string();
            let k = (at as f64, format!("software_changed:{id}"));
            if !past(&k) {
                continue;
            }
            let (version, source) = naming.version(u)?;
            let payload = serde_json::json!({
                "event_type": "software_changed",
                "car": car,
                "update": id,
                "at": mqtt::render::iso_utc(at),
                "version": version,
                "version_source": source,
            });
            best.offer(k, row("software_changed", &id, at, layout.topics.event(car), payload));
        }
    }
    if has("update_offered") || has("update_gone") {
        for (id, at, event) in super::offers::events(e, car, a, b)? {
            let kind = event.event_type();
            let k = (at as f64, format!("{kind}:{id}"));
            if has(kind) && past(&k) {
                let (t, p) = message(&layout, &event);
                best.offer(k, row(kind, &id, at, t, p));
            }
        }
    }
    let (items, next) = page_of(best, limit, &sig)?;
    Ok(scoped(&c, List { items, next, total: None }))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn versions_and_event_types() {
        assert!(valid_version("2026.38.4") && valid_version("2026.2") && valid_version("2026.38.4.1"));
        assert!(!valid_version("26.38") && !valid_version("2026") && !valid_version("2026.38.x") && !valid_version(""));
        assert_eq!(parse_types(None).unwrap().len(), EVENT_TYPES.len());
        assert_eq!(
            parse_types(Some("drive_ended, drive_ended,charge_started")).unwrap(),
            ["drive_ended", "charge_started"]
        );
        assert_eq!(parse_types(Some("door_opened")).unwrap_err().code(), "bad_input");
    }

    #[test]
    fn an_input_names_an_update_by_what_it_reported_right_after_the_new_set() {
        use crate::records::VersionSeen;
        const H: u64 = 3_600_000;
        let s = |v: &str, a: u64, b: u64| VersionSeen {
            input: model::Input::TeslamateLocal,
            version: v.into(),
            first_ms: a,
            last_ms: b,
        };
        let pick_gap = |all: &[VersionSeen], from: u64, to: u64, gap: bool| {
            let mine: Vec<&VersionSeen> = all.iter().collect();
            RULES.into_iter().find_map(|r| pick_named(&mine, from, to, gap, r, &[])).map(|s| s.version.clone())
        };
        let pick = |all: &[VersionSeen], from: u64, to: u64| pick_gap(all, from, to, false);
        let (from, to) = (100 * H, 400 * H);
        // across a gap in the readings (the window days wide), reported first before the window (it predates it,
        // or the window was too wide) and still after the new set appeared: it names the update
        let all = [s("2026.40.2", 0, 50 * H), s("2026.44.1", 60 * H, 500 * H)];
        assert_eq!(pick_gap(&all, from, to, true).as_deref(), Some("2026.44.1"));
        // without a gap, a version said while the old set was still seen is the old one: no name
        assert_eq!(pick(&all, from, to), None);
        // begun in the window and still said after it: it names the update
        let all = [s("2026.44.1", 200 * H, 500 * H)];
        assert_eq!(pick(&all, from, to).as_deref(), Some("2026.44.1"));
        // a version begun right after the new set wins over one held from before
        let all = [s("2026.40.2", 0, 401 * H), s("2026.44.1", 402 * H, 500 * H)];
        assert_eq!(pick(&all, from, to).as_deref(), Some("2026.44.1"));
        // a change seen before the logs saw the new set
        let all = [s("2026.40.2", 0, 150 * H), s("2026.44.1", 200 * H, 300 * H)];
        assert_eq!(pick(&all, from, to).as_deref(), Some("2026.44.1"));
        // nothing reported after the new set appeared, and no change: no name
        let all = [s("2026.40.2", 0, 150 * H)];
        assert_eq!(pick(&all, from, to), None);
        // a change more than a day after the new set, and nothing held across it: no name
        let all = [s("2026.40.2", 0, 150 * H), s("2026.44.1", to + 30 * H, to + 40 * H)];
        assert_eq!(pick(&all, from, to), None);
        // not a version: skipped
        let all = [s("unknown", 0, 500 * H)];
        assert_eq!(pick(&all, from, to), None);
    }

    fn seen(input: model::Input, v: &str, a: u64, b: u64) -> crate::records::VersionSeen {
        crate::records::VersionSeen { input, version: v.into(), first_ms: a, last_ms: b }
    }

    fn row(id: u64, source: model::Source, inputs: model::Inputs, a: u64, b: u64, v: &str) -> UpdateRow {
        UpdateRow {
            id,
            update: model::Update { car: 1, start_ms: a, end_ms: Some(b), version: v.into(), source, inputs },
        }
    }

    /// The rules across inputs: one input's version begun right after the update wins over another's held from
    /// before (made-up versions), whatever order the inputs come in.
    #[test]
    fn a_version_begun_after_the_update_wins_over_one_held_from_before_on_another_input() {
        use model::Input::{TeslafiApi, TeslamateLocal};
        const M: u64 = 60_000;
        let (from, to) = (1_000 * M, 1_009 * M);
        // TeslaFi polled once after the install still saying the old version; TeslaMate's version changed after it
        let fi = [seen(TeslafiApi, "2026.40.2", 0, to + 3 * M)];
        let tm = [
            seen(TeslamateLocal, "2026.40.2", 0, from - 60 * M),
            seen(TeslamateLocal, "2026.44.1", to + 5 * M, to + 9 * M),
        ];
        let per = vec![(TeslafiApi, fi.iter().collect::<Vec<_>>()), (TeslamateLocal, tm.iter().collect::<Vec<_>>())];
        let replaced = replaced_versions(&per, None, from, to);
        assert_eq!(replaced, ["2026.40.2"]);
        let named = RULES.into_iter().find_map(|r| {
            per.iter().find_map(|(i, mine)| pick_named(mine, from, to, false, r, &replaced).map(|s| (*i, s)))
        });
        assert_eq!(named.map(|(i, s)| (i, s.version.as_str())), Some((TeslamateLocal, "2026.44.1")));
        // TeslaFi alone, holding the version the update before the install shows: no name
        let per = vec![(TeslafiApi, fi.iter().collect::<Vec<_>>())];
        let replaced = replaced_versions(&per, Some("2026.40.2"), from, to);
        assert_eq!(pick_named(&per[0].1, from, to, false, Rule::Holding, &replaced), None);
        // nor with nothing saying it was replaced (the owner's earlier version only typed in the car settings): it
        // said that version while the old set was still seen, so it is the old one
        assert_eq!(pick_named(&per[0].1, from, to, false, Rule::Holding, &[]), None);
        // an input that first answered after the install with the version it kept from before: not after it
        let late = [seen(TeslamateLocal, "2026.40.2", to + 2 * M, to + 9 * M)];
        let mine: Vec<_> = late.iter().collect();
        assert_eq!(pick_named(&mine, from, to, false, Rule::After, &["2026.40.2".into()]), None);
        // a hotfix the same day: the version begun right after the install names it, not the hotfix, and it is not
        // one the install replaced
        let tm = [
            seen(TeslamateLocal, "2026.40.2", 0, from - 60 * M),
            seen(TeslamateLocal, "2026.44.1", to + 5 * M, to + 60 * M),
            seen(TeslamateLocal, "2026.44.1.1", to + 600 * M, to + 700 * M),
        ];
        let per = vec![(TeslamateLocal, tm.iter().collect::<Vec<_>>())];
        let replaced = replaced_versions(&per, None, from, to);
        assert_eq!(replaced, ["2026.40.2"]);
        assert_eq!(
            pick_named(&per[0].1, from, to, false, Rule::After, &replaced).map(|s| s.version.as_str()),
            Some("2026.44.1")
        );
    }

    #[test]
    fn versions_that_agree_and_the_others_kept_beside() {
        assert!(agree("2026.4", "2026.4") && agree(" 2026.44.25", "2026.44.25"));
        // TeslaMate's text, the build's hash after the version: the version is what is matched
        assert_eq!(version_part("2026.44.25 0123456789ab"), "2026.44.25");
        assert_eq!((version_part(" 2026.44.25 "), version_part(""), version_part("   ")), ("2026.44.25", "", ""));
        assert!(
            agree("2026.44.25 0123456789ab", "2026.44.25") && agree("2026.44.25 0123456789ab", "2026.44.25 fedcba")
        );
        assert!(!agree("2026.44.25 0123456789ab", "2026.44.25.1"));
        assert!(newer("2026.44.25.1", "2026.44.25 0123456789ab") && !newer("2026.44.25 0123456789ab", "2026.44.25"));
        // a hotfix is another version
        assert!(!agree("2026.44.25", "2026.44.25.1") && !agree("2026.44", "2026.44.1"));
        assert!(!agree("2026.44.2", "2026.44.25") && !agree("2026.44", "2026.45"));
        assert!(
            newer("2026.44.25.1", "2026.44.25") && newer("2026.44.10", "2026.44.9") && !newer("2026.40.2", "2026.44.1")
        );
        // an import and a live input that disagree: the import's, the other beside it
        let n = settle(vec![("2026.44.25".into(), "teslamate"), ("2026.44.25.1".into(), "teslafi_api")]);
        assert_eq!((n.version.as_deref(), n.source, n.others.len()), (Some("2026.44.25"), Some("teslamate"), 1));
        let n = settle(vec![("2026.44.25".into(), "teslamate"), ("2026.44.25".into(), "teslafi_api")]);
        assert_eq!((n.version.as_deref(), n.source, n.others.len()), (Some("2026.44.25"), Some("teslamate"), 0));
        // an admin's name stays as typed, and a source that disagrees is listed beside it
        let n = settle(vec![
            ("2026.44.2".into(), "owner"),
            ("2026.44.25".into(), "teslamate"),
            ("2026.44.25.1".into(), "teslafi_api"),
        ]);
        assert_eq!((n.version.as_deref(), n.source), (Some("2026.44.2"), Some("owner")));
        assert_eq!(
            n.others,
            [
                VersionOther { version: "2026.44.25".into(), source: "teslamate" },
                VersionOther { version: "2026.44.25.1".into(), source: "teslafi_api" }
            ]
        );
        assert_eq!(settle(Vec::new()), Named::default());
        // two that disagree with the version shown but agree with each other are one beside it
        let n = settle(vec![
            ("2026.44.2".into(), "owner"),
            ("2026.44.25".into(), "teslamate"),
            ("2026.44.25".into(), "teslafi_api"),
        ]);
        assert_eq!(n.others, [VersionOther { version: "2026.44.25".into(), source: "teslamate" }]);
    }

    /// An imported update names a fingerprint update when it is the same install: around its window, not a week
    /// away, nor one that took days (made-up versions).
    #[test]
    fn an_imported_update_of_the_same_install_names_a_fingerprint_update() {
        const M: u64 = 60_000;
        let (from, to) = (100_000 * M, 100_009 * M);
        // TeslaMate's `updates.version` as TeslaMate writes it, the build's hash after the version
        let tm = |id: u64, a: u64, b: u64, v: &str| {
            let text = if v.is_empty() { String::new() } else { format!("{v} 0123456789ab") };
            row(1 << 63 | id, model::Source::Teslamate, model::Inputs::default(), a, b, &text)
        };
        let fi = |id: u64, a: u64, b: u64, v: &str| {
            row(1 << 63 | id, model::Source::Teslafi, model::Inputs::default(), a, b, v)
        };
        // TeslaMate's own install times
        assert_eq!(import_named(&[tm(1, from, to, "2026.44.1")], from, to), [("2026.44.1".to_string(), "teslamate")]);
        // TeslaFi's polls around the change, the car asleep for hours after it
        assert_eq!(
            import_named(&[fi(1, from - 30 * M, to + 600 * M, "2026.44.1")], from, to),
            [("2026.44.1".to_string(), "teslafi")]
        );
        // a week before, or a day and more after: another install
        assert_eq!(import_named(&[tm(1, from - 7 * 1440 * M, from - 7 * 1440 * M + 9 * M, "2026.40.2")], from, to), []);
        assert!(import_named(&[tm(1, to + 1500 * M, to + 1510 * M, "2026.44.5")], from, to).is_empty());
        // a TeslaFi change between polls four days apart says too little
        assert!(import_named(&[fi(1, from - 4 * 1440 * M, to + M, "2026.44.1")], from, to).is_empty());
        // no version text: nothing; nor a text that is no version
        assert!(import_named(&[tm(1, from, to, "")], from, to).is_empty());
        assert!(import_named(&[fi(1, from, to, "unknown 0123456789ab")], from, to).is_empty());
        // of two imports, the one that ended nearest the new set first, the other beside it
        let two = [fi(1, from - 30 * M, to + 600 * M, "2026.44.0"), tm(2, from, to + M, "2026.44.1")];
        assert_eq!(
            import_named(&two, from, to),
            [("2026.44.1".to_string(), "teslamate"), ("2026.44.0".to_string(), "teslafi")]
        );
        // TeslaMate's with its build hash and TeslaFi's without, of one version: both, the version alone
        let two = [fi(1, from - 30 * M, to + 600 * M, "2026.44.25"), tm(2, from, to + M, "2026.44.25")];
        assert_eq!(
            import_named(&two, from, to),
            [("2026.44.25".to_string(), "teslamate"), ("2026.44.25".to_string(), "teslafi")]
        );
        // of two installs of one import (across a gap in the readings), only the nearest
        let two = [tm(1, from - 30 * M, from - 20 * M, "2026.44.0"), tm(2, from, to + M, "2026.44.1")];
        assert_eq!(import_named(&two, from, to), [("2026.44.1".to_string(), "teslamate")]);
    }
}
