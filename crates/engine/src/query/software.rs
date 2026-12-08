//! `/cars/{car}/updates` (and the version an admin types for one), `/fleet/versions`, and `/cars/{car}/events`: a
//! car's drive, charge and software events exactly as MQTT publishes them.
//!
//! A version is only ever what someone said: imported from TeslaMate or TeslaFi (`teslamate`, `teslafi`: a backup,
//! or the local TeslaMate's database read by catch-up), read live by an input (`tesla_api`, `teslafi_api`,
//! `teslamate_local`) or typed by an admin (`owner`, kept sealed in the db's key/value store, per update). CAN logs
//! carry no version number, but the modules' firmware fingerprints ([`crate::firmware`]) show when an update
//! reflashed them: such an update is `detected_by: "fingerprint"`, lists the changed modules and fields, and its
//! version comes from the other sources by itself ([`fw_named`]): typed on it (`owner`, an override), else an
//! imported update of the same install, else a live input's version right after it, else an earlier update to the
//! same fingerprint set (`build_match`). The update another source gave for the same install is then not listed
//! again ([`shown_updates`]): one install, one row. Typing is never needed; the version the car's settings hold
//! (`software_version_typed`) is used only while the newest update has no name, when no update was ever named or
//! it is newer than the last named one ([`before_unnamed`]).
//!
//! Bounds: a car has a few dozen updates a year, so its update rows (start, end, version) are read whole; the charges
//! of an update's stretch are only counted, a db page at a time. The fleet's versions walk the cars in id order and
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

/// Where typed versions are kept: `<car>/<update id>` → [`Typed`].
const NS: &str = "update-version";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Typed {
    version: String,
    at_ms: u64,
}

fn typed_key(car: CarId, id: u64) -> String {
    format!("{car}/{id}")
}

fn typed(e: &Engine, car: CarId, id: u64) -> QResult<Option<Typed>> {
    Ok(crate::records::get(e.db(), NS, &typed_key(car, id))?)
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
    /// When the next update came; null for the current one.
    pub until_ms: Option<u64>,
    pub duration_ms: Option<u64>,
    /// From the end of the update before.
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
    pub between_ms: Option<[u64; 2]>,
    /// A fingerprint update with no readings at all for a whole day or more inside `between_ms`: it came somewhere
    /// in there, when is not known (its `start_ms` and `end_ms` are where the new set was first seen, and
    /// `duration_ms` is null).
    pub readings_gap: bool,
    /// Charges that started while the car ran this version.
    pub charges: u64,
    /// The rated range at 100 % at the end of those charges (their median).
    pub full_range_km: Option<f64>,
    /// The pack's own reading (CAN updates only).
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
    pub version: Option<String>,
    pub version_source: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Updates {
    pub items: Vec<UpdateView>,
    pub next: Option<String>,
    pub summary: UpdatesSummary,
}

/// A car's update rows, oldest first (small: see the module's notes).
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

/// A car's update rows as the lists show them, oldest first: [`listed_updates`], and with every source an update
/// another source gave for the same install as a fingerprint update the list shows ([`same_install`]: an import's,
/// or a live input's version change) is left out: one install is one row, the fingerprint update's, which takes that
/// version ([`fw_named`]). One source alone (`import:teslamate`, `tesla_api`, ...) still shows its own rows.
pub(crate) fn shown_updates(e: &Engine, car: CarId, filter: Option<super::SourceFilter>) -> QResult<Vec<UpdateRow>> {
    let rows = listed_updates(e, car, filter)?;
    if filter.is_some() {
        return Ok(rows);
    }
    joined(e, car, rows, true)
}

/// The car's update rows the module firmware history goes by, oldest first: [`listed_updates`] with every source,
/// without a live input's version change that is the same install as a fingerprint update (the update itself); the
/// imported ones stay, each a version that history shows.
pub(crate) fn history_updates(e: &Engine, car: CarId) -> QResult<Vec<UpdateRow>> {
    let rows = listed_updates(e, car, None)?;
    joined(e, car, rows, false)
}

/// `rows` without another source's update of the same install as a fingerprint update among them
/// ([`same_install`]); with `imports`, imported ones too, else only live inputs' version changes.
fn joined(e: &Engine, car: CarId, rows: Vec<UpdateRow>, imports: bool) -> QResult<Vec<UpdateRow>> {
    if !rows.iter().any(|u| crate::firmware::is_fingerprint(u.id)) {
        return Ok(rows);
    }
    let windows: Vec<(u64, u64)> = crate::firmware::history(e.db(), car)?
        .events
        .iter()
        .filter(|ev| rows.iter().any(|u| u.id == ev.id))
        .map(|ev| (ev.from_ms, ev.to_ms))
        .collect();
    // per fingerprint update, of each import and of each live input only the one update nearest the new set (a
    // second one of the same import or input in that time is another install, a hotfix the same day or one more
    // install across a gap in the readings: it stays a row)
    let mut gone: std::collections::HashSet<u64> = std::collections::HashSet::new();
    let keys = |u: &UpdateRow| -> Option<u8> {
        if !other_source(u) {
            return None;
        }
        match u.update.source.site() {
            Some(_) if !imports => None,
            Some(site) => model::ImportSite::ALL.iter().position(|s| *s == site).map(|p| p as u8),
            None => INPUT_ROWS.iter().position(|i| u.update.inputs.contains(*i)).map(|p| 16 + p as u8),
        }
    };
    for &(a, b) in &windows {
        let mut near: std::collections::HashMap<u8, (u64, u64)> = std::collections::HashMap::new();
        for u in rows.iter().filter(|u| same_install(&u.update, a, b)) {
            let Some(key) = keys(u) else { continue };
            let d = end_of(&u.update).abs_diff(b);
            let slot = near.entry(key).or_insert((d, u.id));
            if d < slot.0 {
                *slot = (d, u.id);
            }
        }
        gone.extend(near.values().map(|&(_, id)| id));
    }
    Ok(rows.into_iter().filter(|u| !gone.contains(&u.id)).collect())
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

/// Two versions that say the same: equal (a hotfix, `2026.44.25.1` after `2026.44.25`, is another version, and so is
/// every `2026.44.x` of `2026.44`).
pub(crate) fn agree(a: &str, b: &str) -> bool {
    a.trim() == b.trim()
}

/// Whether version `a` is newer than `b`, part by part as numbers (`2026.44.25.1` is newer than `2026.44.25`).
pub(crate) fn newer(a: &str, b: &str) -> bool {
    let parts = |s: &str| s.trim().split('.').map(|p| p.parse::<u64>().unwrap_or(0)).collect::<Vec<u64>>();
    parts(a) > parts(b)
}

/// The end of an update (its start while it has none).
fn end_of(u: &model::Update) -> u64 {
    u.end_ms.unwrap_or(u.start_ms).max(u.start_ms)
}

/// Each import's (`teslamate`, `teslafi`) update of the same install ([`same_install`]) with a version: TeslaMate's
/// update history has the install's own times, TeslaFi's the polls around the change. Of several of one import, the
/// one that ended nearest `to_ms` (the others are other installs: [`joined`] leaves only that one out); the imports in
/// that order, nearest first.
fn import_named(rows: &[UpdateRow], from_ms: u64, to_ms: u64) -> Vec<(String, &'static str)> {
    let mut out: Vec<(u64, String, &'static str)> = Vec::new();
    for site in model::ImportSite::ALL {
        let near = rows
            .iter()
            .filter(|u| !crate::firmware::is_fingerprint(u.id) && u.update.source.site() == Some(site))
            .filter(|u| same_install(&u.update, from_ms, to_ms))
            .min_by_key(|u| end_of(&u.update).abs_diff(to_ms));
        if let Some(u) = near
            && valid_version(u.update.version.trim())
        {
            out.push((end_of(&u.update).abs_diff(to_ms), u.update.version.trim().to_string(), site.word()));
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
        if !agree(&cv, &v) && !others.iter().any(|o| o.version == cv) {
            others.push(VersionOther { version: cv, source: cs });
        }
    }
    Named { version: Some(v), source: Some(s), others }
}

/// A car's update rows as the lists show them before installs are joined ([`shown_updates`]), oldest first: with
/// every source, or every import, an update both imports have is one row, the site's that the span shows where both
/// cover the time ([`Sites`]), else the earlier one of two of the same version within [`TWIN_MS`]. One source alone
/// (`import:teslamate`, `smo`, ...) shows its own rows whatever was chosen.
pub(crate) fn listed_updates(e: &Engine, car: CarId, filter: Option<super::SourceFilter>) -> QResult<Vec<UpdateRow>> {
    let all = all_updates(e, car)?;
    let settle = matches!(filter, None | Some(super::SourceFilter::Import(None)));
    if !settle {
        let keep = |u: &UpdateRow| filter.is_none_or(|f| f.keeps(u.update.source, u.update.inputs));
        return Ok(all.into_iter().filter(keep).collect());
    }
    let two_sites = model::ImportSite::ALL.iter().all(|s| all.iter().any(|u| u.update.source.site() == Some(*s)));
    let sites = if two_sites { super::system::Sites::new(e, car)? } else { super::system::Sites::default() };
    let mut out: Vec<UpdateRow> = Vec::with_capacity(all.len());
    for u in all {
        let up = &u.update;
        if !filter.is_none_or(|f| f.keeps(up.source, up.inputs)) || !sites.keeps(up.source, up.start_ms) {
            continue;
        }
        let twin = up.source.site().filter(|_| !up.version.is_empty()).is_some_and(|site| {
            out.iter()
                .rev()
                .take_while(|k| k.update.start_ms.saturating_add(TWIN_MS) >= up.start_ms)
                .any(|k| k.update.source.site().is_some_and(|other| other != site) && k.update.version == up.version)
        });
        if twin {
            continue;
        }
        // one install several live inputs (the Tesla API, TeslaFi, local TeslaMate) each saw change, or an import
        // has too: one row, the import's (its own times), else the first input's. Each input's row starts when it
        // last said the old version, which differs input by input: they are judged by their ends, the first reading
        // of the new version.
        let v = up.version.trim();
        let live = |k: &UpdateRow| input_update(&k.update) && !crate::firmware::is_fingerprint(k.id);
        let twin_of = |k: &UpdateRow| {
            other_source(k) && k.update.version.trim() == v && end_of(&k.update).abs_diff(end_of(up)) <= TWIN_MS
        };
        if !v.is_empty() && live(&u) && out.iter().any(twin_of) {
            continue;
        }
        if !v.is_empty() && up.source.site().is_some() {
            out.retain(|k| !(live(k) && twin_of(k)));
        }
        out.push(u);
    }
    Ok(out)
}

/// The version an update found from fingerprints shows ([`fw_named`]), and where it came from.
pub(crate) fn fw_version_of(
    e: &Engine,
    car: CarId,
    ev: &crate::firmware::FwEvent,
) -> QResult<(Option<String>, Option<&'static str>)> {
    let n = fw_named(e, car, ev)?;
    Ok((n.version, n.source))
}

/// The version an update found from fingerprints shows, by itself from the other sources, best first:
///
/// 1. typed on it (`owner`): an admin's override, kept whatever the sources say; a name an admin cleared stays
///    cleared;
/// 2. an imported update of the same install ([`import_named`]: TeslaMate's update history, a backup or the local
///    TeslaMate's database, or TeslaFi's);
/// 3. a live input's version right after it ([`input_named`]);
/// 4. another update to the same fingerprint set (`build_match`).
///
/// The first candidate is shown; the versions of the others that do not agree ([`agree`]) are listed beside it.
pub(crate) fn fw_named(e: &Engine, car: CarId, ev: &crate::firmware::FwEvent) -> QResult<Named> {
    fw_named_at(e, car, ev, true)
}

/// [`fw_named`]; `deep`: the version the update before it shows (however it was named) is one it replaced
/// ([`before_named`]), else only what the inputs and imports say of it (no further back).
fn fw_named_at(e: &Engine, car: CarId, ev: &crate::firmware::FwEvent, deep: bool) -> QResult<Named> {
    let (name, cleared) = crate::firmware::naming_of(e.db(), car, ev)?;
    let mut cands: Vec<(String, &'static str)> = Vec::new();
    match &name {
        Some((v, "owner")) => cands.push((v.clone(), "owner")),
        _ if cleared => return Ok(Named::default()),
        _ => {}
    }
    let rows = all_updates(e, car)?;
    cands.extend(import_named(&rows, ev.from_ms, ev.to_ms));
    let before = if deep { before_named(e, car, &rows, ev.from_ms, ev.to_ms)? } else { None };
    for (v, input) in input_named(e, car, ev, before.as_deref())? {
        cands.push((v, model::Origin::from(input).kind()));
    }
    if let Some((v, by)) = name
        && by != "owner"
    {
        cands.push((v, "build_match"));
    }
    Ok(settle(cands))
}

/// The version an update shows and where it came from ([`named_of`]).
pub(crate) fn version_of(e: &Engine, car: CarId, u: &UpdateRow) -> QResult<(Option<String>, Option<&'static str>)> {
    let n = named_of(e, car, u)?;
    Ok((n.version, n.source))
}

/// The version an update shows, where it came from, and what other sources said: typed by an admin, else the row's
/// own (imported, or a live input's version change). A fingerprint update's is [`fw_named`].
pub(crate) fn named_of(e: &Engine, car: CarId, u: &UpdateRow) -> QResult<Named> {
    if crate::firmware::is_fingerprint(u.id) {
        let Some(ev) = super::firmware::event(e, car, u.id)? else { return Ok(Named::default()) };
        return fw_named(e, car, &ev);
    }
    if let Some(t) = typed(e, car, u.id)? {
        return Ok(Named { version: Some(t.version), source: Some("owner"), others: Vec::new() });
    }
    let v = Some(u.update.version.trim().to_string()).filter(|v| !v.is_empty());
    let source = v.as_ref().map(|_| row_source(u));
    Ok(Named { version: v, source, others: Vec::new() })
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
/// (its `source_order`, [`Engine::source_order`]), so one input's version begun right after the update wins over
/// another's held from before; that one first, then each other input's by its first rule that names one (shown
/// beside when it disagrees). The version the update replaced, never: one an input said before the new set appeared
/// and changed away from in or right after the window, or `before` (what the update before it shows).
fn input_named(
    e: &Engine,
    car: CarId,
    ev: &crate::firmware::FwEvent,
    before: Option<&str>,
) -> QResult<Vec<(String, model::Input)>> {
    let (from_ms, to_ms) = (ev.from_ms, ev.to_ms);
    let seen = crate::records::input_versions(e.db(), car)?;
    let mut inputs: Vec<model::Input> = seen.iter().map(|s| s.input).collect();
    let order = e.source_order(car);
    inputs.sort_by_key(|&i| order.rank(i));
    inputs.dedup();
    let per: Vec<(model::Input, Vec<&crate::records::VersionSeen>)> =
        inputs.into_iter().map(|i| (i, seen.iter().filter(|s| s.input == i).collect())).collect();
    let replaced = replaced_versions(&per, before, from_ms, to_ms);
    let pick = |mine: &[&crate::records::VersionSeen], rule| {
        pick_named(mine, from_ms, to_ms, ev.gap, rule, &replaced).map(|s| s.version.clone())
    };
    let Some((winner, first)) =
        RULES.iter().find_map(|&rule| per.iter().find_map(|(input, mine)| pick(mine, rule).map(|v| (*input, v))))
    else {
        return Ok(Vec::new());
    };
    let mut out = vec![(first, winner)];
    for (input, mine) in per.iter().filter(|(i, _)| *i != winner) {
        if let Some(v) = RULES.iter().find_map(|&rule| pick(mine, rule)) {
            out.push((v, *input));
        }
    }
    Ok(out)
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
            if mine[k].version != mine[k - 1].version
                && mine[k - 1].first_ms < to_ms
                && (from_ms..=until).contains(&mine[k].first_ms)
            {
                out.push(mine[k - 1].version.clone());
            }
        }
    }
    out.extend(before.map(str::to_string));
    out
}

/// The version the newest update that ended before `from_ms` shows, however it was named (an import's, a live
/// input's change, or a fingerprint update's from the other sources: [`fw_named_at`], not further back); none when
/// that one has none (an older one is not what the car ran right before).
fn before_named(e: &Engine, car: CarId, rows: &[UpdateRow], from_ms: u64, to_ms: u64) -> QResult<Option<String>> {
    // (another source's update of this install that ended just before the old set was last seen is this one)
    let this = |u: &UpdateRow| other_source(u) && same_install(&u.update, from_ms, to_ms);
    let Some(u) =
        rows.iter().filter(|u| end_of(&u.update) < from_ms && !this(u)).max_by_key(|u| (end_of(&u.update), u.id))
    else {
        return Ok(None);
    };
    if !crate::firmware::is_fingerprint(u.id) {
        if let Some(t) = typed(e, car, u.id)? {
            return Ok(Some(t.version));
        }
        return Ok(Some(u.update.version.trim().to_string()).filter(|v| valid_version(v)));
    }
    if valid_version(u.update.version.trim()) {
        return Ok(Some(u.update.version.trim().to_string()));
    }
    let Some(ev) = super::firmware::event(e, car, u.id)? else { return Ok(None) };
    Ok(fw_named_at(e, car, &ev, false)?.version)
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
    let ok = |s: &&&crate::records::VersionSeen| valid_version(&s.version);
    let fresh = |s: &&&crate::records::VersionSeen| !replaced.iter().any(|r| agree(r, &s.version));
    match rule {
        Rule::After => {
            let until = to_ms.saturating_add(INPUT_NAME_WINDOW_MS);
            mine.iter().filter(ok).filter(fresh).find(|s| (to_ms..=until).contains(&s.first_ms)).copied()
        }
        Rule::During => {
            let before = mine.iter().rev().find(|s| s.first_ms < from_ms).map(|s| s.version.as_str());
            let changed = |k: usize| k.checked_sub(1).is_some_and(|j| mine[j].version != mine[k].version);
            (0..mine.len())
                .rev()
                .filter(|&k| {
                    let s = mine[k];
                    (from_ms..to_ms).contains(&s.first_ms) && before != Some(s.version.as_str()) && changed(k)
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

/// The row of `all[i]`: its version, the stretch until the next update, the charges in that stretch.
fn view(e: &Engine, c: &Car, all: &[UpdateRow], i: usize, shown: &Shown) -> QResult<UpdateView> {
    let u = &all[i];
    let up = &u.update;
    let now = crate::now_ms();
    let until = all.get(i + 1).map(|n| n.update.start_ms);
    let prev_end = i.checked_sub(1).map(|j| all[j].update.end_ms.unwrap_or(all[j].update.start_ms));
    let Named { version, source: version_source, others: version_others } = named_of(e, c.id, u)?;
    let from = up.end_ms.unwrap_or(up.start_ms);
    let (mut charges, mut ranges) = (0u64, Vec::new());
    each::<Charge>(e, c.id, from, until.unwrap_or(now.saturating_add(1)).max(from), None, shown, false, |ch| {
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
    let fw = super::firmware::event(e, c.id, u.id)?;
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
        until_ms: until,
        // across a gap in the readings, how long it took is not known
        duration_ms: (!fw.as_ref().is_some_and(|f| f.gap))
            .then_some(up.end_ms.unwrap_or(now).saturating_sub(up.start_ms)),
        since_previous_ms: prev_end.map(|p| up.start_ms.saturating_sub(p)),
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
        between_ms: fw.as_ref().map(|f| [f.from_ms, f.to_ms]),
        readings_gap: fw.as_ref().is_some_and(|f| f.gap),
        charges,
        full_range_km: r(full_range, 1),
        full_pack_kwh: None,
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
///    started, unless it is one it began saying before that update started while the update names another, or
///    names none and the car's fingerprints found it (the input still says the version from before);
/// 3. else the newest update's version, however it was named ([`named_of`]: from the other sources by itself);
/// 4. else [`before_unnamed`].
fn current(e: &Engine, c: &Car, all: &[UpdateRow]) -> QResult<Current> {
    let newest = match all.last() {
        Some(u) => Some((u, version_of(e, c.id, u)?)),
        None => None,
    };
    if let Some((u, (v, Some("owner")))) = &newest {
        return Ok((v.clone(), Some("owner"), Some(u.update.end_ms.unwrap_or(u.update.start_ms)), false));
    }
    let live = super::now::off_can_now(e, c.id, crate::now_ms())?.version;
    let live = match live {
        Some(l) => match &newest {
            Some((u, (v, _))) => {
                let after = l.at_ms >= u.update.start_ms;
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
            Some((u, (v, _))) if v.as_ref().is_none_or(|v| *v == l.value) => {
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
    before_unnamed(e, c.id, all)
}

/// What the car runs when its newest update (the last of `all`) has no name, and whether it is the car settings'
/// typed version (`software_version_typed`):
///
/// 1. the typed version when it is newer than the newest named version before (an owner who typed the version of
///    the install no source named), or when no update was ever named; since the newest update's end;
/// 2. else the newest named version before it (the summary's `build_changed_since` then says the builds changed),
///    since its end.
pub(crate) fn before_unnamed(e: &Engine, car: CarId, all: &[UpdateRow]) -> QResult<Current> {
    let typed = super::fleet::settings_of(e, car)?.software_version_typed.filter(|t| valid_version(t.trim()));
    let newest_end = all.last().map(|u| end_of(&u.update));
    let mut named = None;
    for u in all.iter().rev().skip(1) {
        if let (Some(v), s) = version_of(e, car, u)? {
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

/// `/cars/{car}/updates`: the updates that started in the period, newest first, and a summary of them (the current
/// version is the car's, whatever the period).
pub fn updates(e: &Engine, car: CarId, period: &Period, paging: &Paging) -> QResult<Scoped<Updates>> {
    let c = car_of(e, car)?;
    let (a, b) = period.bounds()?;
    let limit = paging.limit()?;
    let sig = format!("updates|{car}|{}", period.sig());
    let after = read_after(paging, &sig)?;
    let all = shown_updates(e, car, None)?;
    let shown = Shown::new(e, car, None)?;
    let sel: Vec<usize> = (0..all.len()).filter(|&i| (a..b).contains(&all[i].update.start_ms)).collect();
    let mut gaps: Vec<u64> = sel
        .iter()
        .filter_map(|&i| {
            let p = i.checked_sub(1)?;
            Some(all[i].update.start_ms.saturating_sub(all[p].update.end_ms.unwrap_or(all[p].update.start_ms)))
        })
        .collect();
    gaps.sort_unstable();
    let key = |i: usize| (all[i].update.start_ms as f64, all[i].id.to_string());
    let page: Vec<usize> = sel
        .iter()
        .rev()
        .copied()
        .filter(|&i| after.as_ref().is_none_or(|k| cmp_key(&key(i), k, true) == Ordering::Greater))
        .take(limit + 1)
        .collect();
    let more = page.len() > limit;
    let mut items = Vec::with_capacity(page.len().min(limit));
    for &i in page.iter().take(limit) {
        items.push(view(e, &c, &all, i, &shown)?);
    }
    let next = match page.get(limit.saturating_sub(1)) {
        Some(&i) if more => Some(super::make_after(&key(i), &sig)?),
        _ => None,
    };
    let (cv, cs, since, setting) = current(e, &c, &all)?;
    let (changed_since, named_end) = build_changed_since(e, car, &all)?;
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
                let (version, version_source) = version_of(e, car, u)?;
                Some(LastUpdate {
                    id: u.id.to_string(),
                    start_ms: u.update.start_ms,
                    end_ms: u.update.end_ms,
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
fn build_changed_since(e: &Engine, car: CarId, all: &[UpdateRow]) -> QResult<(Option<u64>, Option<u64>)> {
    let mut since = None;
    for u in all.iter().rev() {
        let (v, _) = version_of(e, car, u)?;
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
    let key = typed_key(car, id);
    match version.map(str::trim) {
        Some(v) if !valid_version(v) => return Err(QueryError::invalid("version", "A version such as 2026.38.4.")),
        // a fingerprint update's name is kept with its fingerprint set, so later updates to the same set get it
        v if crate::firmware::is_fingerprint(id) => {
            if !e.fw_set_name(car, id, v)? {
                return Err(QueryError::NotFound("no_such_update"));
            }
        }
        Some(v) => crate::records::put(e.db(), NS, &key, &Typed { version: v.to_string(), at_ms: crate::now_ms() })?,
        None => {
            e.db().kv().delete(NS, &key)?;
        }
    }
    let shown = Shown::new(e, car, None)?;
    // a fingerprint update's row is written again with its name
    let all = if crate::firmware::is_fingerprint(id) { all_updates(e, car)? } else { all };
    let i = all.iter().position(|u| u.id == id).unwrap_or(i);
    // among the updates the list shows (its neighbours there), unless it is one the list leaves out
    let listed = shown_updates(e, car, None)?;
    let (all, i) = match listed.iter().position(|u| u.id == id) {
        Some(k) => (listed, k),
        None => (all, i),
    };
    Ok(UpdateOne { update: view(e, &c, &all, i, &shown)?, time_zone: c.time_zone.clone() })
}

/// The update's start and end, for the change's live event.
pub fn update_span(e: &Engine, car: CarId, id: u64) -> QResult<(u64, u64)> {
    let u: UpdateRow = e.db().get(car, id)?.ok_or(QueryError::NotFound("no_such_update"))?;
    Ok((u.update.start_ms, u.update.end_ms.unwrap_or(u.update.start_ms)))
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
        let all = shown_updates(e, car, None)?;
        let (version, version_source, _, _) = current(e, &c, &all)?;
        let row = VersionRow {
            car: CarRef(car),
            name: c.name.clone(),
            version,
            version_source,
            build_changed_since: build_changed_since(e, car, &all)?.0,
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
pub const EVENT_TYPES: [&str; 6] =
    ["drive_started", "drive_ended", "charge_started", "charge_ended", "software_changed", "user_present"];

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
                "drive_started, drive_ended, charge_started, charge_ended, software_changed or user_present",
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
/// `user_present` comes from no signal yet, so it gives no rows.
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
        let mut n = 0usize;
        each::<Drive>(e, car, reach, top, None, &shown, true, |d| {
            let (sp, ep) = (name_at(d.start.as_ref()), name_at(d.end.as_ref()));
            let id = d.id.to_string();
            if has("drive_ended") && live != Some(d.id) && (a..b).contains(&d.end_ms) {
                let k = (d.end_ms as f64, format!("drive_ended:{id}"));
                if past(&k) {
                    let (t, p) = message(
                        &layout,
                        &mqtt::Event::DriveEnded { drive: Box::new(d.clone()), start_place: sp.clone(), end_place: ep },
                    );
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
            if let Some(k) = super::charges::cost_of(e, &c, &ch)? {
                ch.cost = Some(k.amount);
            }
            let id = ch.id.to_string();
            if has("charge_ended") && cx.live != Some(ch.id) && (a..b).contains(&ch.end_ms) {
                let k = (ch.end_ms as f64, format!("charge_ended:{id}"));
                if past(&k) {
                    let (t, p) = message(
                        &layout,
                        &mqtt::Event::ChargeEnded { charge: Box::new(ch.clone()), place: place.clone() },
                    );
                    best.offer(k, row("charge_ended", &id, ch.end_ms, t, p));
                    n += 1;
                }
            }
            if has("charge_started") && (a..b).contains(&ch.start_ms) {
                let k = (ch.start_ms as f64, format!("charge_started:{id}"));
                if past(&k) {
                    let (t, p) = message(&layout, &mqtt::Event::ChargeStarted { charge: Box::new(ch.clone()), place });
                    best.offer(k, row("charge_started", &id, ch.start_ms, t, p));
                    n += 1;
                }
            }
            Ok(n <= limit)
        })?;
    }
    if has("software_changed") {
        for u in shown_updates(e, car, None)?.iter().rev() {
            let Some(at) = u.update.end_ms.filter(|t| *t <= now) else { continue };
            if !(a..b).contains(&at) {
                continue;
            }
            let id = u.id.to_string();
            let k = (at as f64, format!("software_changed:{id}"));
            if !past(&k) {
                continue;
            }
            let (version, source) = version_of(e, car, u)?;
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
    }

    /// An imported update names a fingerprint update when it is the same install: around its window, not a week
    /// away, nor one that took days (made-up versions).
    #[test]
    fn an_imported_update_of_the_same_install_names_a_fingerprint_update() {
        const M: u64 = 60_000;
        let (from, to) = (100_000 * M, 100_009 * M);
        let tm = |id: u64, a: u64, b: u64, v: &str| {
            row(1 << 63 | id, model::Source::Teslamate, model::Inputs::default(), a, b, v)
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
        // no version text: nothing
        assert!(import_named(&[tm(1, from, to, "")], from, to).is_empty());
        // of two imports, the one that ended nearest the new set first, the other beside it
        let two = [fi(1, from - 30 * M, to + 600 * M, "2026.44.0"), tm(2, from, to + M, "2026.44.1")];
        assert_eq!(
            import_named(&two, from, to),
            [("2026.44.1".to_string(), "teslamate"), ("2026.44.0".to_string(), "teslafi")]
        );
        // of two installs of one import (across a gap in the readings), only the nearest
        let two = [tm(1, from - 30 * M, from - 20 * M, "2026.44.0"), tm(2, from, to + M, "2026.44.1")];
        assert_eq!(import_named(&two, from, to), [("2026.44.1".to_string(), "teslamate")]);
    }
}
