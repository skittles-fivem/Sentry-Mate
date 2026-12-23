//! `/cars/{car}/signals/latest` and `/cars/{car}/signals`: the car's DBC signals as decoded from its stored logs, by
//! their series names (`DI_vehicleSpeed`, `UI_SOC`, ...), in the units the car sends them.
//!
//! The latest values come from the newest decoded log. A signal over a period is read from the logs of the period
//! (each decoded again, frame by frame, into buckets as they stream past): at most [`MAX_LOGS`] of them per answer,
//! spread evenly over the period when it holds more, and at most [`decoding::MAX_DECODED_BYTES`] of their lines in
//! all (shared out over the logs), so a long period is a thinner read, never an unbounded one. Both stop once their
//! request is gone ([`decoding::with_cancel`]).

use super::{List, Paging, QResult, QueryError, Scoped, car_of, decoding, make_after, r, read_after, scoped};
use crate::Engine;
use crate::records::{self, Outcome};
use model::CarId;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};

/// Logs decoded for one `/signals` answer at most.
pub const MAX_LOGS: usize = 240;
/// `/signals` default window: the last hour.
pub const DEFAULT_WINDOW_MS: u64 = 3_600_000;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SignalRow {
    pub series: String,
    /// `0x243`.
    pub message_id: String,
    /// `vehicle`, `chassis`, or the DBC's own bus name.
    pub bus: String,
    /// `None` when the car sent that it has no reading (`available` is false then).
    pub value: Option<f64>,
    /// Whether the last value sent is a reading: false where the DBC, or Sentry Mate's own reading of the signal,
    /// says that raw value means "not available", or where it is a temperature none can be ([`timeline::NoReading`]).
    /// Always true for a `named` signal, whose value name says it.
    pub available: bool,
    pub unit: Option<String>,
    /// The value's name, for a signal with named values.
    pub value_name: Option<String>,
    pub comment: Option<String>,
    pub at_ms: Option<u64>,
    /// Always true now (every signal has a history); kept for compatibility. `kind` tells the two apart.
    pub has_series: bool,
    /// `number`, or `named` for an enumeration (named values that cover the signal: gear, charge status, ...).
    pub kind: &'static str,
}

fn bus_word(dbc_bus: &str) -> String {
    match dbc_bus {
        "VehicleBus" => "vehicle".into(),
        "ChassisBus" => "chassis".into(),
        other => other.to_ascii_lowercase(),
    }
}

fn profile_of(c: &model::Car) -> dbc::Profile {
    dbc::Profile::from_name(c.profile().dbc_name())
}

/// A stored log and its sidecar, decoded frame by frame within `budget` bytes of lines: `f(time_ms, signal, value)`.
/// The bytes of lines read (a log that cannot be read again gives what it gave before the trouble).
fn decode_log(
    e: &Engine,
    profile: dbc::Profile,
    name: &str,
    budget: u64,
    mut f: impl FnMut(u64, &'static dbc::Signal, f64),
) -> QResult<u64> {
    if decoding::cancelled() {
        return Err(decoding::stopped());
    }
    // (a damaged file is as one that is gone: it costs its own readings, not the whole answer)
    let read = |n: &str| e.store().read_found_here(n).map_err(|x| crate::Error::Store(x.to_string()));
    let Some(bytes) = read(name)? else { return Ok(0) };
    let side: serde_json::Value =
        read(&format!("{name}.json"))?.and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let mut decoder = dbc::Decoder::new(profile, &side);
    let done = decoding::read(&bytes, budget, |l| {
        if let logfmt::Line::Frame(fr) = logfmt::Line::parse(l) {
            let t = fr.time_us / 1000;
            for (sig, v) in decoder.decode(&fr) {
                if v.is_finite() {
                    f(t, sig, v);
                }
            }
        }
    })?;
    Ok(done)
}

/// The car's decoded logs meeting `[a, b)`, oldest first.
fn decoded_logs(e: &Engine, car: CarId, a: u64, b: u64) -> QResult<Vec<(String, (u64, u64))>> {
    let meta = records::meta(e.db(), car)?;
    Ok(records::entries_between(e.db(), car, &meta, a, b)?
        .into_iter()
        .filter(|(_, en)| en.usable && matches!(en.outcome, Outcome::Decoded { .. }))
        .map(|(n, en)| {
            let s = en.span();
            (n, s)
        })
        .collect())
}

/// A signal's raw value (what its named values are keyed by) of a physical one.
fn raw_of(sig: &dbc::Signal, v: f64) -> i64 {
    let f = if sig.factor == 0.0 { 1.0 } else { sig.factor };
    ((v - sig.offset) / f).round() as i64
}

/// Whether a signal is an enumeration (gear, charge status, ...), charted as the times it changed: its named values cover
/// every raw value it can have, or it has names and is a plain number (no scale, offset or unit). A number that names
/// only a sentinel or two (`SNA`, ...) is a series, without those values.
pub(crate) fn enumerated(sig: &dbc::Signal) -> bool {
    let Some(names) = sig.values.as_ref().filter(|m| !m.is_empty()) else { return false };
    if sig.factor == 1.0 && sig.offset == 0.0 && sig.unit.trim().is_empty() {
        return true;
    }
    let by_length = if sig.length < 63 { 1u64 << sig.length } else { u64::MAX };
    let (lo, hi) = (raw_of(sig, sig.min), raw_of(sig, sig.max));
    let by_range = if hi > lo { hi.abs_diff(lo).saturating_add(1) } else { by_length };
    names.len() as u64 >= by_length.min(by_range)
}

/// `named` for an enumeration, else `number`.
fn kind_of(sig: &dbc::Signal) -> &'static str {
    if enumerated(sig) { "named" } else { "number" }
}

/// A value of a series signal that is one of its named sentinels (`SNA`, ...): no reading.
fn sentinel(sig: &dbc::Signal, v: f64) -> bool {
    sig.values.as_ref().is_some_and(|m| m.contains_key(&raw_of(sig, v)))
}

/// The `most` newest decoded logs of a car, the newest first.
fn newest_logs(e: &Engine, car: CarId, most: usize) -> QResult<Vec<String>> {
    let meta = records::meta(e.db(), car)?;
    let mut out = Vec::new();
    for &d in meta.days.iter().rev() {
        if out.len() >= most {
            break;
        }
        let rec = records::day_shared(e.db(), car, d)?;
        let mut day: Vec<(u64, &String)> = rec
            .logs
            .iter()
            .filter(|(_, en)| en.usable && matches!(en.outcome, Outcome::Decoded { .. }))
            .map(|(n, en)| (en.span().1, n))
            .collect();
        day.sort_unstable_by(|a, b| b.cmp(a));
        out.extend(day.into_iter().take(most - out.len()).map(|(_, n)| n.clone()));
    }
    Ok(out)
}

/// The newest decoded log of a car, by name.
pub fn newest_log(e: &Engine, car: CarId) -> QResult<Option<String>> {
    Ok(newest_logs(e, car, 1)?.pop())
}

/// The logs [`last_values`] decodes at most.
pub const LAST_LOGS: usize = 3;

/// The logs of the last AC charge [`last_values`] decodes at most.
const CHARGE_LOGS: usize = 2;
/// The newest charges looked at for the last AC one.
const CHARGES: usize = 50;
/// The current the car was asked to charge with, and the most it takes as its charge port says.
const AMPS_ASKED: &str = "UI_acChargeCurrentLimit";
const AMPS_LIMIT: &str = "CP_acChargeCurrentLimit";
/// An AC current outside this is no reading (127 A is the signal's word for "not known").
pub const AC_AMPS: std::ops::RangeInclusive<f64> = 1.0..=80.0;

/// What [`last_values`] is worked out from: its answer stays the same while this does.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LastKey {
    /// The logs looked at, the newest first (empty: the car has no decoded log).
    pub logs: Vec<String>,
    /// The car's DBC.
    pub profile: &'static str,
    /// The car's last AC charge and when it ended.
    pub charge: Option<(model::ChargeId, u64)>,
}

impl LastKey {
    /// Nothing is stored of the car that could say anything.
    pub fn none(&self) -> bool {
        self.logs.is_empty() && self.charge.is_none()
    }
}

/// What the car's newest logs last said of some signals.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LastValues {
    pub key: LastKey,
    /// By signal name: the value, and when the car sent it. A signal in none of the logs is left out.
    pub values: HashMap<&'static str, (f64, u64)>,
    pub charge: LastCharge,
}

/// The currents of the car's last AC charge (A), each with its time.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LastCharge {
    /// The car was asked to charge with it.
    pub asked: Option<(f64, u64)>,
    /// It charged with it, most of the time.
    pub ran: Option<(f64, u64)>,
    /// The most it would take.
    pub limit: Option<(f64, u64)>,
}

/// The last AC charge of a car, and its [`LastKey`] for [`last_values`]. Quick: nothing is decoded.
pub fn last_key(e: &Engine, car: CarId) -> QResult<LastKey> {
    let profile = profile_of(&car_of(e, car)?).name();
    let charge = last_ac_charge(e, car)?.map(|c| (c.id, c.end_ms));
    Ok(LastKey { logs: newest_logs(e, car, LAST_LOGS)?, profile, charge })
}

fn last_ac_charge(e: &Engine, car: CarId) -> QResult<Option<model::Charge>> {
    let places = e.places();
    // (the charges the lists show: an import's copy of the last charge is not it)
    let shown = super::system::Shown::new(e, car, None)?;
    let (mut seen, mut last) = (0, None);
    super::drives::each_by::<model::Charge>(e, car, 0, u64::MAX, None, &shown, true, CHARGES, |c| {
        seen += 1;
        if super::charges::kind_of(&c, &places).kind == Some(model::ChargeKind::Ac) {
            last = Some(c);
        }
        Ok(last.is_none() && seen < CHARGES)
    })?;
    Ok(last)
}

/// The last value of each of the signals `names` (the DBC's names, those of the car's own DBC alone) in the car's
/// newest decoded logs: the newest log first, and an older one only for what is still missing, at most [`LAST_LOGS`]
/// of them. And the currents of its last AC charge, from its logs and what is kept of it. All the logs together are
/// read up to [`decoding::MAX_DECODED_BYTES`].
pub fn last_values(e: &Engine, car: CarId, names: &[&'static str]) -> QResult<LastValues> {
    let profile = profile_of(&car_of(e, car)?);
    let key = last_key(e, car)?;
    let known: std::collections::HashSet<&str> =
        profile.dbc().messages.values().flat_map(|m| &m.signals).map(|s| s.name.as_str()).collect();
    let mut missing: HashMap<&str, &'static str> =
        names.iter().filter(|n| known.contains(*n)).map(|n| (*n, *n)).collect();
    let mut left = decoding::MAX_DECODED_BYTES;
    let mut out = LastValues { key, ..LastValues::default() };
    for log in &out.key.logs {
        if missing.is_empty() || left == 0 {
            break;
        }
        let mut found: HashMap<&'static str, (f64, u64)> = HashMap::new();
        let read = decode_log(e, profile, log, left, |t, sig, v| {
            if let Some(name) = missing.get(sig.name.as_str())
                && found.get(name).is_none_or(|(_, was)| *was <= t)
                && (*name != AMPS_ASKED || AC_AMPS.contains(&v))
            {
                found.insert(name, (v, t));
            }
        })?;
        left = left.saturating_sub(read);
        missing.retain(|n, _| !found.contains_key(n));
        out.values.extend(found);
    }
    if let Some(c) = last_ac_charge(e, car)? {
        out.charge = charge_amps(e, &c, profile, &mut left)?;
    }
    Ok(out)
}

fn charge_amps(e: &Engine, c: &model::Charge, profile: dbc::Profile, left: &mut u64) -> QResult<LastCharge> {
    let mut out = LastCharge::default();
    let span = c.start_ms..=c.end_ms.max(c.start_ms);
    for (log, _) in decoded_logs(e, c.car, *span.start(), *span.end() + 1)?.iter().rev().take(CHARGE_LOGS) {
        if *left == 0 || (out.asked.is_some() && out.limit.is_some()) {
            break;
        }
        let (mut asked, mut limit) = (None::<(f64, u64)>, None::<(f64, u64)>);
        let read = decode_log(e, profile, log, *left, |t, sig, v| {
            if !AC_AMPS.contains(&v) || !span.contains(&t) {
                return;
            }
            match sig.name.as_str() {
                AMPS_ASKED if asked.is_none_or(|(_, was)| was <= t) => asked = Some((v, t)),
                // (it is less while the charge begins and ends)
                AMPS_LIMIT if limit.is_none_or(|(most, _)| most <= v) => limit = Some((v, t)),
                _ => {}
            }
        })?;
        *left = left.saturating_sub(read);
        (out.asked, out.limit) = (out.asked.or(asked), out.limit.or(limit));
    }
    // (a voltage of the pack is that of a row without the charger's own figures)
    let mut ran: Vec<f64> = e
        .db()
        .read_points_past_damage::<model::ChargePoint>(c.car, c.source, *span.start(), *span.end() + 1)?
        .iter()
        .filter(|p| p.voltage_v.is_none_or(|v| v <= 300.0))
        .filter_map(|p| p.current_a.filter(|a| AC_AMPS.contains(a)))
        .collect();
    ran.sort_by(f64::total_cmp);
    out.ran = ran.get(ran.len() / 2).map(|a| (*a, *span.end()));
    Ok(out)
}

/// The car's newest stored values, each with when it was recorded and the input it is from: what its logs of any age,
/// and its other inputs, said last ([`model::Now`]'s sample).
#[derive(Debug, Clone, Default)]
pub struct Recorded {
    pub sample: model::Sample,
    times: BTreeMap<String, u64>,
    from: BTreeMap<String, model::Input>,
}

impl Recorded {
    /// Gives the sample's field `f` its time and input.
    pub fn set(&mut self, f: &str, at_ms: u64, from: model::Input) {
        self.times.insert(f.to_string(), at_ms);
        self.from.insert(f.to_string(), from);
    }

    /// When the sample's field `f` (`extra.trunk_open`) was recorded, and by what (`None`: not known).
    pub fn when(&self, f: &str) -> Option<(u64, model::Input)> {
        Some((*self.times.get(f)?, self.from.get(f).copied().unwrap_or(model::Input::Smo)))
    }
}

pub fn recorded(e: &Engine, car: CarId) -> QResult<Recorded> {
    let read = e.now_read(car)?;
    let Some(now) = read.now else { return Ok(Recorded::default()) };
    Ok(Recorded { sample: now.sample, times: read.at, from: read.from })
}

/// The most rows of a page of [`latest`], more than a log has signals: every page decodes the whole log again, and the
/// next one may be of a newer log, so the list is read in one.
pub const MAX_ROWS: usize = 5000;

/// `/cars/{car}/signals/latest`: every signal decoded from the newest log, by series name. `search` keeps the rows
/// whose series, comment, message id, bus, unit or value name hold every word of it. A page has up to [`MAX_ROWS`].
pub fn latest(e: &Engine, car: CarId, search: Option<&str>, paging: &Paging) -> QResult<Scoped<List<SignalRow>>> {
    let c = car_of(e, car)?;
    let profile = profile_of(&c);
    let mut last: HashMap<&'static str, (&'static dbc::Signal, f64, u64)> = HashMap::new();
    if let Some(name) = newest_log(e, car)? {
        decode_log(e, profile, &name, decoding::MAX_DECODED_BYTES, |t, sig, v| {
            last.insert(sig.series.as_str(), (sig, v, t));
        })?;
    }
    let words: Vec<String> =
        search.map(|s| s.to_lowercase().split_whitespace().map(str::to_string).collect()).unwrap_or_default();
    let mut rows: Vec<SignalRow> = last
        .into_values()
        .map(|(sig, v, t)| {
            let named = sig.values.as_ref();
            let available = enumerated(sig) || !timeline::NoReading::of(profile, sig).is(v);
            SignalRow {
                series: sig.series.clone(),
                message_id: format!("0x{:03X}", sig.message_id),
                bus: bus_word(&sig.bus),
                value: r(available.then_some(v), 6),
                available,
                unit: Some(sig.unit.clone()).filter(|u| !u.is_empty()),
                value_name: named.and_then(|m| m.get(&raw_of(sig, v)).cloned()),
                comment: sig.comment.clone().filter(|c| !c.is_empty()),
                at_ms: Some(t),
                has_series: true,
                kind: kind_of(sig),
            }
        })
        .filter(|row| {
            if words.is_empty() {
                return true;
            }
            let hay = [
                Some(row.series.as_str()),
                row.comment.as_deref(),
                Some(row.message_id.as_str()),
                Some(row.bus.as_str()),
                row.unit.as_deref(),
                row.value_name.as_deref(),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
            words.iter().all(|w| hay.contains(w.as_str()))
        })
        .collect();
    rows.sort_by(|a, b| a.series.cmp(&b.series));
    // paged by name (unique), so a signal that comes or goes between two pages moves no other row
    let sig = format!("signals-latest|{car}|{search:?}");
    let limit = paging.limit_up_to(MAX_ROWS)?;
    if let Some((_, name)) = read_after(paging, &sig)? {
        rows.retain(|row| row.series.as_str() > name.as_str());
    }
    let more = rows.len() > limit;
    rows.truncate(limit);
    let next = match rows.last() {
        Some(last) if more => Some(make_after(&(0.0, last.series.clone()), &sig)?),
        _ => None,
    };
    Ok(scoped(&c, List { items: rows, next, total: None }))
}

/// `/signals` options.
#[derive(Debug, Clone, Default)]
pub struct SignalsQuery {
    pub series: Vec<String>,
    pub from_ms: Option<u64>,
    pub to_ms: Option<u64>,
    /// 2 to 20000, default 2000.
    pub max_points: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SignalColumns {
    pub series: Vec<String>,
    pub units: BTreeMap<String, Option<String>>,
    pub t_ms: Vec<u64>,
    /// A number series: each bucket's mean. A named series: the raw value of the last frame decoded in the bucket.
    pub values: BTreeMap<String, Vec<Option<f64>>>,
    /// `number` or `named`, by series.
    pub kinds: BTreeMap<String, &'static str>,
    /// Number series only: each bucket's smallest and largest value.
    pub min: BTreeMap<String, Vec<Option<f64>>>,
    pub max: BTreeMap<String, Vec<Option<f64>>>,
    /// Named series only: each time the value changed (or the data ended), oldest first.
    pub changes: BTreeMap<String, Vec<SignalChange>>,
    /// Named series only: whether `changes` was thinned to at most one entry per bucket.
    pub thinned: BTreeMap<String, bool>,
    /// Named series only: the DBC's whole value table, by raw value.
    pub value_names: BTreeMap<String, BTreeMap<i64, String>>,
    pub bucket_ms: u64,
    pub coverage_pct: Vec<f64>,
    pub state: Vec<Option<&'static str>>,
    /// Logs of the period, and how many were read (fewer when the period holds more than [`MAX_LOGS`]).
    pub logs: usize,
    pub logs_read: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SignalChange {
    pub t_ms: u64,
    /// Null: no data from here.
    pub value: Option<f64>,
    pub name: Option<String>,
}

/// A frame of a named signal further than this after the one before it ends the data of the first.
const GAP_MS: u64 = 120_000;

#[derive(Debug, Clone, Copy)]
struct Cell {
    sum: f64,
    count: u32,
    min: f64,
    max: f64,
}

/// A number series' buckets: mean, smallest, largest.
struct NumberAcc {
    cells: Vec<Cell>,
}

impl NumberAcc {
    fn new(n: usize) -> Self {
        Self { cells: vec![Cell { sum: 0.0, count: 0, min: f64::INFINITY, max: f64::NEG_INFINITY }; n] }
    }

    fn push(&mut self, i: usize, v: f64) {
        let c = &mut self.cells[i];
        c.sum += v;
        c.count += 1;
        c.min = c.min.min(v);
        c.max = c.max.max(v);
    }

    fn mean(&self) -> Vec<Option<f64>> {
        self.cells.iter().map(|c| if c.count == 0 { None } else { r(Some(c.sum / f64::from(c.count)), 6) }).collect()
    }

    fn extreme(&self, max: bool) -> Vec<Option<f64>> {
        let pick = |c: &Cell| if max { c.max } else { c.min };
        self.cells.iter().map(|c| if c.count == 0 { None } else { r(Some(pick(c)), 6) }).collect()
    }
}

/// The changes, the last value of each bucket, and whether the changes were thinned.
type Finished = (Vec<(u64, Option<f64>)>, Vec<Option<f64>>, bool);

/// A named series: the last value of each bucket and the changes, bounded in memory.
struct NamedAcc {
    first: u64,
    w: u64,
    n: usize,
    max_points: usize,
    last: Vec<Option<f64>>,
    /// `(t_ms, value)`; thinned in place once it holds more than `cap`.
    changes: Vec<(u64, Option<f64>)>,
    /// Entries ever made, thinned away or not.
    total: usize,
    prev_t: Option<u64>,
    /// The value in force (None: no data, or none yet).
    cur: Option<f64>,
}

impl NamedAcc {
    fn new(first: u64, w: u64, n: usize, max_points: usize) -> Self {
        Self { first, w, n, max_points, last: vec![None; n], changes: Vec::new(), total: 0, prev_t: None, cur: None }
    }

    fn bucket(&self, t: u64) -> usize {
        usize::try_from(t.saturating_sub(self.first) / self.w).unwrap_or(usize::MAX).min(self.n.saturating_sub(1))
    }

    fn entry(&mut self, t: u64, v: Option<f64>) {
        self.changes.push((t, v));
        self.total += 1;
        if self.changes.len() > 4 * self.max_points + 1000 {
            self.thin(false);
        }
    }

    /// One frame (in time order) of bucket `i`.
    fn push(&mut self, t: u64, i: usize, v: f64) {
        let t = t.max(self.prev_t.unwrap_or(0));
        if let Some(p) = self.prev_t
            && t - p > GAP_MS
            && self.cur.is_some()
        {
            self.entry(p + 1, None);
            self.cur = None;
        }
        if self.cur != Some(v) {
            self.entry(t, Some(v));
            self.cur = Some(v);
        }
        self.prev_t = Some(t);
        self.last[i] = Some(v);
    }

    /// At most one entry per bucket: the first change's time with the value in force at the bucket's end; equal
    /// neighbours merged.
    /// `merge` joins equal neighbours: only for the last pass, as a bucket still open may yet change.
    fn thin(&mut self, merge: bool) {
        let mut out: Vec<(u64, Option<f64>)> = Vec::new();
        let mut at: Option<usize> = None;
        for &(t, v) in &self.changes {
            let b = self.bucket(t);
            if at == Some(b) {
                if let Some(l) = out.last_mut() {
                    l.1 = v;
                }
            } else {
                out.push((t, v));
                at = Some(b);
            }
        }
        let mut merged: Vec<(u64, Option<f64>)> = Vec::with_capacity(out.len());
        for e in out {
            if !merge || merged.last().is_none_or(|l| l.1 != e.1) {
                merged.push(e);
            }
        }
        self.changes = merged;
    }

    /// The data ends with the last frame: the changes, and whether they were thinned.
    fn finish(mut self) -> Finished {
        if let (Some(p), Some(_)) = (self.prev_t, self.cur) {
            self.entry(p + 1, None);
        }
        let thinned = self.total > self.max_points;
        if thinned {
            self.thin(true);
        }
        (self.changes, self.last, thinned)
    }
}

enum Acc {
    Number(NumberAcc),
    Named(NamedAcc),
}

/// `/cars/{car}/signals`: the signals over the period (default the last hour), as columns: each bucket of a number
/// the mean, smallest and largest of the values in it, of a named signal its last value, and its changes; null where
/// nothing was decoded.
pub fn signals(e: &Engine, car: CarId, q: &SignalsQuery, now_ms: u64) -> QResult<Scoped<SignalColumns>> {
    let c = car_of(e, car)?;
    let (a, b) = super::Period::new(q.from_ms, q.to_ms).window(DEFAULT_WINDOW_MS, now_ms)?;
    let max = q.max_points.unwrap_or(2000);
    if !(2..=20_000).contains(&max) {
        return Err(QueryError::bad("max_points", "2 to 20000"));
    }
    if q.series.is_empty() {
        return Err(QueryError::bad("series", "name at least one series (from /signals/latest)"));
    }
    let profile = profile_of(&c);
    let dbc = profile.dbc();
    let mut wanted: HashMap<&str, usize> = HashMap::new();
    let mut units = BTreeMap::new();
    let mut sigs: Vec<&'static dbc::Signal> = Vec::new();
    for (i, name) in q.series.iter().enumerate() {
        let sig = dbc.messages.values().flat_map(|m| m.signals.iter()).find(|s| &s.series == name);
        let Some(sig) = sig else {
            return Err(QueryError::bad("series", &format!("{name} is not a signal of this car")));
        };
        sigs.push(sig);
        wanted.insert(sig.series.as_str(), i);
        units.insert(name.clone(), Some(sig.unit.clone()).filter(|u| !u.is_empty()));
    }
    let w = super::series::bucket_for(a, b, max);
    let first = a / w * w;
    let n = usize::try_from((b.saturating_sub(1) / w).saturating_sub(a / w) + 1).unwrap_or(0).min(max as usize);
    let max_points = max as usize;
    let mut accs: Vec<Acc> = sigs
        .iter()
        .map(|sig| {
            if enumerated(sig) {
                Acc::Named(NamedAcc::new(first, w, n, max_points))
            } else {
                Acc::Number(NumberAcc::new(n))
            }
        })
        .collect();
    let no_reading: Vec<timeline::NoReading> = sigs.iter().map(|sig| timeline::NoReading::of(profile, sig)).collect();
    let logs = decoded_logs(e, car, a, b)?;
    let chosen: Vec<&(String, (u64, u64))> = if logs.len() <= MAX_LOGS {
        logs.iter().collect()
    } else {
        (0..MAX_LOGS).filter_map(|i| logs.get(i * logs.len() / MAX_LOGS)).collect()
    };
    // the lines' budget shared out over the logs: what one leaves unused goes to the ones after it
    let mut left = decoding::MAX_DECODED_BYTES;
    for (j, (name, _)) in chosen.iter().enumerate() {
        let share = left / (chosen.len() - j) as u64;
        left -= decode_log(e, profile, name, share, |t, sig, v| {
            if t < a || t >= b {
                return;
            }
            let Some(&k) = wanted.get(sig.series.as_str()) else { return };
            let numeric = matches!(accs[k], Acc::Number(_));
            if numeric && (sentinel(sig, v) || no_reading[k].is(v)) {
                return;
            }
            let Some(i) = t.checked_sub(first).and_then(|d| usize::try_from(d / w).ok()).filter(|&i| i < n) else {
                return;
            };
            match &mut accs[k] {
                Acc::Number(acc) => acc.push(i, v),
                Acc::Named(acc) => acc.push(t, i, v),
            }
        })?;
    }
    let t_ms: Vec<u64> = (0..n as u64).map(|i| first + i * w).collect();
    let mut values = BTreeMap::new();
    let (mut kinds, mut min, mut maxes) = (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
    let (mut changes, mut thinned, mut value_names) = (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
    for ((name, acc), sig) in q.series.iter().zip(accs).zip(&sigs) {
        kinds.insert(name.clone(), kind_of(sig));
        match acc {
            Acc::Number(acc) => {
                values.insert(name.clone(), acc.mean());
                min.insert(name.clone(), acc.extreme(false));
                maxes.insert(name.clone(), acc.extreme(true));
            }
            Acc::Named(acc) => {
                let (list, last, was_thinned) = acc.finish();
                values.insert(name.clone(), last.into_iter().map(|v| r(v, 6)).collect());
                let named = sig.values.as_ref();
                let list = list
                    .into_iter()
                    .map(|(t_ms, v)| SignalChange {
                        t_ms,
                        value: r(v, 6),
                        name: v.and_then(|v| named.and_then(|m| m.get(&raw_of(sig, v)).cloned())),
                    })
                    .collect();
                changes.insert(name.clone(), list);
                thinned.insert(name.clone(), was_thinned);
                let table = named.map(|m| m.iter().map(|(k, v)| (*k, v.clone())).collect()).unwrap_or_default();
                value_names.insert(name.clone(), table);
            }
        }
    }
    let (coverage, state) = super::series::coverage_and_state(e, car, &t_ms, w, b, Some(super::SourceFilter::Live))?;
    Ok(scoped(
        &c,
        SignalColumns {
            series: q.series.clone(),
            units,
            t_ms,
            values,
            kinds,
            min,
            max: maxes,
            changes,
            thinned,
            value_names,
            bucket_ms: w,
            coverage_pct: coverage,
            state,
            logs: logs.len(),
            logs_read: chosen.len(),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signal(factor: f64, offset: f64, unit: &str, length: u32, names: &[(i64, &str)]) -> dbc::Signal {
        dbc::Signal {
            name: "S".into(),
            series: "S".into(),
            message: "M".into(),
            message_id: 0x257,
            bus: "VehicleBus".into(),
            start: 0,
            length,
            little: true,
            signed: false,
            factor,
            offset,
            min: offset,
            max: offset + factor * ((1u64 << length) - 1) as f64,
            unit: unit.into(),
            mux: dbc::Mux::None,
            values: (!names.is_empty()).then(|| names.iter().map(|(k, v)| (*k, (*v).to_string())).collect()),
            comment: None,
        }
    }

    #[test]
    fn a_number_that_names_only_its_sentinel_is_a_series() {
        // a speed in kph, 12 bits at 0.08 from -40: only 4095 is named (SNA)
        let speed = signal(0.08, -40.0, "kph", 12, &[(4095, "SNA")]);
        assert!(!enumerated(&speed));
        let sna = 4095.0 * 0.08 - 40.0;
        assert_eq!(raw_of(&speed, sna), 4095);
        assert!(sentinel(&speed, sna) && !sentinel(&speed, 50.0));
        // a gear: a plain number with names is an enumeration, and so is one whose names cover it
        assert!(enumerated(&signal(1.0, 0.0, "", 3, &[(1, "P"), (2, "R")])));
        let all: Vec<(i64, &str)> = (0..4).map(|i| (i, "x")).collect();
        assert!(enumerated(&signal(0.5, 0.0, "A", 2, &all)));
        // no names: a series
        assert!(!enumerated(&signal(1.0, 0.0, "", 1, &[])));
    }

    fn named(first: u64, w: u64, n: usize, max_points: usize) -> NamedAcc {
        NamedAcc::new(first, w, n, max_points)
    }

    fn feed(acc: &mut NamedAcc, frames: &[(u64, f64)]) {
        for &(t, v) in frames {
            let i = acc.bucket(t);
            acc.push(t, i, v);
        }
    }

    #[test]
    fn changes_are_the_first_value_and_each_difference() {
        let mut a = named(0, 1000, 100, 50);
        feed(&mut a, &[(10, 1.0), (20, 1.0), (30, 2.0), (40, 2.0), (50, 1.0)]);
        let (c, last, thinned) = a.finish();
        assert_eq!(c, vec![(10, Some(1.0)), (30, Some(2.0)), (50, Some(1.0)), (51, None)]);
        assert_eq!(last[0], Some(1.0));
        assert!(!thinned);
    }

    #[test]
    fn a_gap_over_two_minutes_ends_the_data_and_the_same_value_after_it_is_a_change() {
        let mut a = named(0, 1000, 1000, 50);
        feed(&mut a, &[(0, 3.0), (120_000, 3.0), (240_001, 3.0), (240_002, 4.0)]);
        let (c, _, _) = a.finish();
        assert_eq!(
            c,
            vec![(0, Some(3.0)), (120_001, None), (240_001, Some(3.0)), (240_002, Some(4.0)), (240_003, None)]
        );
        // exactly 120 s is not a gap
        let mut b = named(0, 1000, 1000, 50);
        feed(&mut b, &[(0, 3.0), (120_000, 3.0)]);
        assert_eq!(b.finish().0, vec![(0, Some(3.0)), (120_001, None)]);
        // no frame: nothing, not even an end
        assert!(named(0, 1, 1, 2).finish().0.is_empty());
    }

    #[test]
    fn many_changes_are_thinned_to_one_per_bucket_with_the_value_at_its_end() {
        // 10 buckets of 100 ms, max 4 points: values alternate every 10 ms
        let mut a = named(0, 100, 10, 4);
        let frames: Vec<(u64, f64)> = (0..100).map(|i| (i * 10, (i % 2) as f64)).collect();
        feed(&mut a, &frames);
        let (c, _, thinned) = a.finish();
        assert!(thinned);
        assert!(c.len() <= 10);
        // bucket 0: first change at 0, value at its end (t=90) is 1
        assert_eq!(c[0], (0, Some(1.0)));
        assert!(c.windows(2).all(|p| p[0].1 != p[1].1 && p[0].0 < p[1].0));
        // a calm series is not thinned
        let mut b = named(0, 100, 10, 4);
        feed(&mut b, &[(0, 1.0), (500, 2.0)]);
        assert!(!b.finish().2);
    }

    #[test]
    fn incremental_thinning_bounds_memory_and_gives_the_same_answer() {
        let (n, max) = (20usize, 2usize);
        let frames: Vec<(u64, f64)> = (0..50_000u64).map(|i| (i, (i % 3) as f64)).collect();
        let mut a = named(0, 2500, n, max);
        let mut peak = 0;
        for &(t, v) in &frames {
            let i = a.bucket(t);
            a.push(t, i, v);
            peak = peak.max(a.changes.len());
        }
        assert!(peak <= 4 * max + 1001, "{peak}");
        let (c, _, thinned) = a.finish();
        assert!(thinned && c.len() <= n);
        // one pass of thinning over every change gives the same
        let mut b = named(0, 2500, n, usize::MAX / 8);
        feed(&mut b, &frames);
        b.max_points = max;
        let (all, _, _) = b.finish();
        let mut t = named(0, 2500, n, max);
        t.changes = all;
        t.thin(true);
        assert_eq!(c, t.changes);
    }

    #[test]
    fn numbers_keep_each_buckets_mean_smallest_and_largest() {
        let mut a = NumberAcc::new(3);
        for (i, v) in [(0, 2.0), (0, 6.0), (0, 4.0), (2, -1.0)] {
            a.push(i, v);
        }
        assert_eq!(a.mean(), vec![Some(4.0), None, Some(-1.0)]);
        assert_eq!(a.extreme(false), vec![Some(2.0), None, Some(-1.0)]);
        assert_eq!(a.extreme(true), vec![Some(6.0), None, Some(-1.0)]);
    }

    #[test]
    fn kinds_and_value_tables() {
        assert_eq!(kind_of(&signal(1.0, 0.0, "", 3, &[(1, "P"), (2, "R")])), "named");
        assert_eq!(kind_of(&signal(0.08, -40.0, "kph", 12, &[(4095, "SNA")])), "number");
        assert_eq!(kind_of(&signal(1.0, 0.0, "", 1, &[])), "number");
    }
}
