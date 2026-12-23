//! `/cars/{car}/timeline`, `/states`, `/activity`, `/gaps`.

use super::{List, Paging, Period, QResult, QueryError, Scoped, car_of, paginate, parse_place, r, scoped};
use crate::Engine;
use crate::pipeline::all_rows;
use db::{StateRow, UpdateRow};
use model::{Car, CarId, Charge, Drive, Inputs, Source, State, StateSpan};
use serde::Serialize;

/// Unknown for this long between drives and charges is a gap row of its own.
pub const GAP_MS: u64 = 600_000;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Point {
    pub place: Option<super::PlaceBrief>,
    pub address: Option<String>,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub label: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ParkedMs {
    pub asleep: u64,
    pub awake: u64,
    pub awake_vehicle_bus_only: u64,
    pub unknown: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Row {
    /// `<kind>:<start_ms>`.
    pub id: String,
    /// `drive`, `charge`, `parked`, `gap`, `update`, `update_offered`, `update_gone`, `health_test`.
    pub kind: &'static str,
    pub start_ms: u64,
    pub end_ms: Option<u64>,
    pub start: Option<Point>,
    pub end: Option<Point>,
    pub odometer_km: Option<f64>,
    pub distance_km: Option<f64>,
    /// Null only for a charge no input logged: its row is the window it lies in ([`super::not_logged`]).
    pub duration_ms: Option<u64>,
    pub soc_end_pct: Option<f64>,
    pub soc_delta_pct: Option<f64>,
    pub range_end_km: Option<f64>,
    pub range_delta_km: Option<f64>,
    pub energy_delta_kwh: Option<f64>,
    pub energy_basis: Option<&'static str>,
    pub outside_avg_c: Option<f64>,
    pub cost: Option<super::charges::Cost>,
    #[serde(rename = "ref")]
    pub reference: Option<serde_json::Value>,
    pub parked_ms: Option<ParkedMs>,
    pub awake_reasons: Vec<&'static str>,
    /// `no_log`, `not_recorded`, `failed_check`, `unreadable`, `other_vin`, `dropped_frames`.
    pub gap_reason: Option<&'static str>,
    #[serde(flatten)]
    pub from: super::Sources,
    /// The fields an import filled where the car's own inputs had nothing ([`super::gapfill`]): field -> the imports
    /// that gave it. Empty on every row but a drive or charge that was filled.
    pub value_sources: super::gapfill::ValueSources,
    /// A drive's or charge's flags (`in_progress`, ...), a test's segments, or an update's `between_ms` where only two
    /// readings are known (the last of the old version, the first of the new one); null on the other rows.
    pub flags: Option<serde_json::Value>,
    pub version: Option<String>,
    pub version_source: Option<&'static str>,
    /// An update row found from the modules' firmware fingerprints: `fingerprint`, with the modules it changed
    /// (`bms`, `vcfront` ...); left out on every other row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detected_by: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changed_modules: Option<Vec<String>>,
    /// What is known of a parked row's two ends (its battery %, range and their changes are worked out from them for
    /// the rows of a page, [`fill_energy`]); nothing on the other rows.
    #[serde(skip)]
    pub(crate) ends: Ends,
}

/// One end of a parked row: the battery % and the rated range there.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct ParkedEnd {
    soc: Option<f64>,
    range_km: Option<f64>,
    /// It lies inside the stay (a gap in the data or a health test cut the row there), not at a drive or charge: only
    /// the row's own samples say what the car had there.
    cut: bool,
}

impl ParkedEnd {
    const CUT: ParkedEnd = ParkedEnd { soc: None, range_km: None, cut: true };
}

/// A parked row's start and end.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Ends {
    start: ParkedEnd,
    end: ParkedEnd,
}

fn point(w: &super::Where) -> Point {
    Point { place: w.place.clone(), address: w.address.short.clone(), lat: w.lat, lon: w.lon, label: w.label.clone() }
}

/// Whether a span is the car awake on its vehicle bus alone (the chassis asleep: charging, keeping the pack warm). Only
/// the car's own log names the buses: an API's or an import's awake time is awake.
fn vehicle_bus_only(s: &StateSpan) -> bool {
    let on = |bus: &str| s.buses.iter().any(|b| b == bus);
    s.state == State::Online && s.source == Source::Live && on("can0") && !on("can1")
}

/// Splits a car's time by state over `[a, b)`: asleep, awake, awake on the vehicle bus only, unknown.
pub(crate) fn split(spans: &[StateSpan], a: u64, b: u64) -> ParkedMs {
    let mut p = ParkedMs::default();
    let mut covered = 0;
    for s in spans {
        let (x, y) = (s.start_ms.max(a), s.end_ms.min(b));
        if y <= x {
            continue;
        }
        covered += y - x;
        match s.state {
            State::Asleep => p.asleep += y - x,
            State::Unknown => p.unknown += y - x,
            State::Online if vehicle_bus_only(s) => p.awake_vehicle_bus_only += y - x,
            State::Online => p.awake += y - x,
        }
    }
    p.unknown += b.saturating_sub(a).saturating_sub(covered);
    p
}

/// The spans of `spans` (in time order and apart, as [`states_once`] gives them) that meet `[a, b)`.
pub(crate) fn meeting(spans: &[StateSpan], a: u64, b: u64) -> &[StateSpan] {
    let i = spans.partition_point(|s| s.end_ms <= a);
    let j = spans.partition_point(|s| s.start_ms < b);
    &spans[i..j.max(i)]
}

/// The source that knows the most of `[a, b)` (`spans` as [`meeting`] takes them); none when no span says anything.
fn best_known(spans: &[StateSpan], a: u64, b: u64) -> Option<Source> {
    let mut by: Vec<(Source, u64)> = Vec::new();
    for s in meeting(spans, a, b).iter().filter(|s| s.state != State::Unknown) {
        let ms = s.end_ms.min(b).saturating_sub(s.start_ms.max(a));
        match by.iter_mut().find(|x| x.0 == s.source) {
            Some(x) => x.1 += ms,
            None => by.push((s.source, ms)),
        }
    }
    by.into_iter().max_by_key(|x| x.1).map(|x| x.0)
}

/// `/timeline` filters.
#[derive(Debug, Clone, Default)]
pub struct TimelineQuery {
    pub period: Period,
    /// `drive,charge,parked,gap,update` (absent: all).
    pub kinds: Option<String>,
    pub place: Option<String>,
    pub q: Option<String>,
}

const KINDS: [&str; 8] = ["drive", "charge", "parked", "gap", "update", "health_test", "update_offered", "update_gone"];

/// Words a row is found by, besides its codes.
fn words(r: &Row) -> String {
    let mut s = String::from(match r.kind {
        "drive" => "drive driving",
        "charge" => "charge charging",
        "parked" => "parked",
        "gap" => "gap in the data",
        "health_test" => "battery health test service mode",
        "update_offered" => "software update offered",
        "update_gone" => "software update gone without installing",
        _ => "software update",
    });
    if let Some(g) = r.gap_reason {
        s.push(' ');
        s.push_str(g);
        s.push(' ');
        s.push_str(match g {
            "no_log" => "no log arrived for this time",
            "not_recorded" => "the bridge was not recording",
            "failed_check" => "a log failed its check",
            "unreadable" => "a log could not be read",
            "other_vin" => "a log names another car",
            "arriving" => "logs arrived that are not worked on yet",
            _ => "frames were dropped",
        });
    }
    for p in [&r.start, &r.end].into_iter().flatten() {
        if let Some(l) = &p.label {
            s.push(' ');
            s.push_str(l);
        }
    }
    if let Some(v) = &r.version {
        s.push(' ');
        s.push_str(v);
    }
    s.to_lowercase()
}

/// A drive's or charge's start, end, row and source.
type Piece = (u64, u64, Row, Source);

/// Rows of the stretch `[x, y)` between `before` and `after` (`after` none: the stretch still going, `y` now): parked,
/// cut at unknown spans of [`GAP_MS`] or more into gap rows. `unknowns` are the stretch's unknown spans (with their
/// reason when it is known already). `now_reasons` are what keeps the car awake now, for the parked row still going.
/// `before` (of `source`) and `after` say what the battery had at the stretch's two ends alone: a row cut by a gap has
/// its values at the cut from its own samples ([`fill_energy`]). `states` are the car's, each moment once
/// ([`states_once`]).
#[allow(clippy::too_many_arguments)]
fn stretch_rows(
    x: u64,
    y: u64,
    before: &Row,
    source: Source,
    after: Option<&Row>,
    unknowns: &[(u64, u64, Option<&'static str>)],
    states: &[StateSpan],
    why: &mut dyn FnMut(u64, u64) -> &'static str,
    now_soc: (Option<f64>, Option<f64>),
    now_reasons: &[&'static str],
    out: &mut Vec<Row>,
) {
    let open = after.is_none();
    let at = before.end.clone().or(before.start.clone());
    let first = ParkedEnd { soc: before.soc_end_pct, range_km: before.range_end_km, cut: false };
    let (soc1, range1) = match after {
        Some(n) => (
            r(n.soc_end_pct.zip(n.soc_delta_pct).map(|(e, d)| e - d), 1),
            r(n.range_end_km.zip(n.range_delta_km).map(|(e, d)| e - d), 1),
        ),
        None => (r(now_soc.0, 1), r(now_soc.1, 1)),
    };
    let last = ParkedEnd { soc: soc1, range_km: range1, cut: false };
    // where the stretch's last values were read: its end, or (still going, and silent up to now) where the data stopped
    let mut read_to = y;
    if open {
        for &(ga, gb, _) in unknowns.iter().rev() {
            if gb >= read_to {
                read_to = read_to.min(ga);
            }
        }
    }
    let parked = |from: u64, to: u64, out: &mut Vec<Row>| {
        if to <= from {
            return;
        }
        out.push(Row {
            id: format!("parked:{from}"),
            kind: "parked",
            start_ms: from,
            end_ms: (!(open && to == y)).then_some(to),
            start: at.clone(),
            end: None,
            odometer_km: before.odometer_km,
            distance_km: None,
            duration_ms: Some(to - from),
            // the battery %, the range and the energy are filled in for the rows of a page only ([`fill_energy`])
            soc_end_pct: None,
            soc_delta_pct: None,
            range_end_km: None,
            range_delta_km: None,
            energy_delta_kwh: None,
            energy_basis: None,
            outside_avg_c: None,
            cost: None,
            reference: None,
            parked_ms: Some(split(meeting(states, from, to), from, to)),
            // a stretch holds no charge, and the stored samples keep no modes or doors: the car's newest values give
            // the reasons of the row still going alone
            awake_reasons: if open && to == y { now_reasons.to_vec() } else { Vec::new() },
            gap_reason: None,
            from: super::Sources::family(best_known(states, from, to).unwrap_or(source)),
            value_sources: Default::default(),
            flags: None,
            version: None,
            version_source: None,
            detected_by: None,
            changed_modules: None,
            ends: Ends {
                start: if from == x { first } else { ParkedEnd::CUT },
                end: if to == y || to == read_to { last } else { ParkedEnd::CUT },
            },
        });
    };
    let mut cur = x;
    for &(ga, gb, known) in unknowns {
        let (ga, gb) = (ga.max(cur), gb.min(y));
        if gb <= ga || gb - ga < GAP_MS {
            continue;
        }
        parked(cur, ga, out);
        out.push(Row {
            id: format!("gap:{ga}"),
            kind: "gap",
            start_ms: ga,
            end_ms: (!(open && gb == y)).then_some(gb),
            start: at.clone(),
            end: after.and_then(|a| a.start.clone()),
            odometer_km: None,
            distance_km: None,
            duration_ms: Some(gb - ga),
            soc_end_pct: None,
            soc_delta_pct: None,
            range_end_km: None,
            range_delta_km: None,
            energy_delta_kwh: None,
            energy_basis: None,
            outside_avg_c: None,
            cost: None,
            reference: None,
            parked_ms: Some(ParkedMs { unknown: gb - ga, ..ParkedMs::default() }),
            awake_reasons: Vec::new(),
            gap_reason: Some(known.unwrap_or_else(|| why(ga, gb))),
            // (a hole is one of the car's own log; after its newest data it is the history's before it)
            from: super::Sources::family(known.map_or(Source::Live, |_| source)),
            value_sources: Default::default(),
            flags: None,
            version: None,
            version_source: None,
            detected_by: None,
            changed_modules: None,
            ends: Ends::default(),
        });
        cur = gb;
    }
    parked(cur, y, out);
}

/// The time gone through for [`each_state_once`].
struct Once<'a, F> {
    shown: &'a super::system::Shown,
    /// Only what ends after it is given.
    from: u64,
    /// Up to where the time was gone through.
    at: u64,
    /// The rows going on there.
    going: Vec<StateSpan>,
    /// The span being put together.
    cur: Option<StateSpan>,
    f: F,
}

impl<F: FnMut(StateSpan) -> QResult<bool>> Once<'_, F> {
    /// Goes on to `t`; whether `f` wants more.
    fn run_to(&mut self, t: u64) -> QResult<bool> {
        let shown = self.shown;
        while self.at < t {
            let at = self.at;
            self.going.retain(|s| s.end_ms > at);
            let Some(end) = self.going.iter().map(|s| s.end_ms).min() else { break };
            // (a lone drive or charge is its import's time, whatever state the other import says goes on over it)
            let end = end.min(t).min(shown.lone_edge_after(at));
            self.at = end;
            // where the owner chose the import, its states alone count
            let live_counts = shown.keep(Source::Live, Inputs::NONE, at);
            let best = self.going.iter().filter(|s| live_counts || s.source != Source::Live).max_by_key(|s| {
                (s.state != State::Unknown, shown.keep(s.source, s.inputs, at), s.source == Source::Live)
            });
            let Some(piece) = best.map(|s| StateSpan { start_ms: at, end_ms: end, ..s.clone() }) else { continue };
            if piece.end_ms > self.from && !self.give(piece)? {
                return Ok(false);
            }
        }
        self.at = self.at.max(t);
        Ok(true)
    }

    fn give(&mut self, s: StateSpan) -> QResult<bool> {
        if let Some(l) = self.cur.as_mut()
            && l.end_ms == s.start_ms
            && l.state == s.state
            && l.buses == s.buses
            && l.source == s.source
            && l.inputs == s.inputs
        {
            l.end_ms = s.end_ms;
            return Ok(true);
        }
        match self.cur.replace(s) {
            Some(done) => (self.f)(done),
            None => Ok(true),
        }
    }
}

/// Calls `f` with the car's states from the one that holds `from` on, oldest first and apart: each moment once,
/// whatever its own inputs and the imports say of it. A source that knows the state goes before one that says unknown
/// (an import's sleep stands where the car's own log has a hole), then the side the overlap choice shows (`shown`),
/// then the car's own; where the owner chose the import, its states alone count. As [`super::reports::unknown_spans`]
/// tells the unknown time. Joined where the same state and buses touch; the rows stream past a page at a time, and `f` answers
/// whether to go on.
pub(crate) fn each_state_once(
    e: &Engine,
    car: CarId,
    from: u64,
    shown: &super::system::Shown,
    f: impl FnMut(StateSpan) -> QResult<bool>,
) -> QResult<()> {
    let mut walk = Once { shown, from, at: 0, going: Vec::new(), cur: None, f };
    let mut more = true;
    super::reports::overlapping::<StateRow>(e, car, from, u64::MAX, None, false, |row| {
        more = walk.run_to(row.span.start_ms)?;
        walk.going.push(row.span);
        Ok(more)
    })?;
    if more
        && walk.run_to(u64::MAX)?
        && let Some(done) = walk.cur.take()
    {
        (walk.f)(done)?;
    }
    Ok(())
}

/// The car's states that meet `[a, b)`, oldest first, each moment once ([`each_state_once`]); each keeps its own start
/// and end.
pub(crate) fn states_once(
    e: &Engine,
    car: CarId,
    a: u64,
    b: u64,
    shown: &super::system::Shown,
) -> QResult<Vec<StateSpan>> {
    let mut out = Vec::new();
    if a < b {
        each_state_once(e, car, a, shown, |s| {
            let inside = s.start_ms < b;
            if inside {
                out.push(s);
            }
            Ok(inside)
        })?;
    }
    Ok(out)
}

/// When the history of a car that an import alone knows ends (it reports no more); none for a car with rows of its own
/// inputs.
pub(crate) fn imported_history_end(e: &Engine, car: CarId) -> QResult<Option<u64>> {
    let q = db::Query { source: Some(Source::Live), ..db::Query::default().limit(1) };
    let db = e.db();
    if !db.list::<StateRow>(car, &q)?.items.is_empty()
        || !db.list::<Drive>(car, &q)?.items.is_empty()
        || !db.list::<Charge>(car, &q)?.items.is_empty()
    {
        return Ok(None);
    }
    Ok(db.entry(car)?.and_then(|x| x.summary.last_activity_ms))
}

/// Where the car's last stop and parked spell end, though no drive follows: where the history of a car that an import
/// alone knows ends ([`imported_history_end`]), else, for a car marked sold, at the end of the day it was sold (its
/// newest data where no day was typed); never before its newest drive or charge ended, nor after now. None for any other
/// car, which may be standing there still.
pub(crate) fn history_end(e: &Engine, car: CarId) -> QResult<Option<u64>> {
    if let Some(t) = imported_history_end(e, car)? {
        return Ok(Some(t));
    }
    let Some(sold) = super::fleet::sold_until(e, car) else { return Ok(None) };
    let end = match sold {
        Some(t) => Some(t),
        None => known_until(e, car)?,
    };
    let newest = db::Query::default().limit(1);
    let drive = e.db().list::<Drive>(car, &newest)?.items.first().map(|d| d.end_ms);
    let charge = e.db().list::<Charge>(car, &newest)?.items.first().map(|c| c.end_ms);
    Ok(end.max(drive).max(charge).map(|t| t.min(crate::now_ms())))
}

/// Where the car's data ends (what follows it up to now is unknown): its newest state's end, of its own inputs or of an
/// import that goes on after them, or its newest drive's or charge's where that is later. None when nothing says.
fn data_end(e: &Engine, car: CarId) -> QResult<Option<u64>> {
    let db = e.db();
    let mut end = imported_history_end(e, car)?;
    if end.is_none() {
        let live = newest_spans(e, car, 1)?.first().map(|s| s.end_ms);
        let q = db::Query { source: Some(Source::Teslamate), ..db::Query::default().limit(1) };
        let imported = db.list::<StateRow>(car, &q)?.items.first().map(|s| s.span.end_ms);
        end = live.max(imported);
    }
    if end.is_none() {
        return Ok(None);
    }
    let newest = db::Query::default().limit(1);
    let drive = db.list::<Drive>(car, &newest)?.items.first().map(|d| d.end_ms);
    let charge = db.list::<Charge>(car, &newest)?.items.first().map(|c| c.end_ms);
    Ok(end.max(drive).max(charge))
}

/// Since when nothing is known of a car whose newest data is [`GAP_MS`] old or more: where that data ends, whatever
/// the car did then (asleep and silent for days is not known asleep). Every page counts the time from there on as
/// unknown ([`super::reports::still_unknown`]).
pub(crate) fn silent_since(e: &Engine, car: CarId) -> QResult<Option<u64>> {
    let now = crate::now_ms();
    Ok(data_end(e, car)?.filter(|&t| now.saturating_sub(t) >= GAP_MS))
}

/// Up to when the car's data says what it was doing: the end of its newest state that is not unknown, of any source.
pub(crate) fn known_until(e: &Engine, car: CarId) -> QResult<Option<u64>> {
    let mut out = None;
    for source in [Source::Live, Source::Teslamate] {
        let mut q = db::Query { source: Some(source), ..db::Query::default().limit(16) };
        'pages: loop {
            let page = e.db().list::<StateRow>(car, &q)?;
            for s in &page.items {
                if s.span.state != State::Unknown {
                    out = out.max(Some(s.span.end_ms));
                    break 'pages;
                }
            }
            match page.next {
                Some(c) => q.after = Some(c),
                None => break,
            }
        }
    }
    Ok(out)
}

/// The state the car's own inputs said last, since when (its touching spans, whatever their buses and inputs: a new log
/// or a bus that falls quiet starts no new state) and up to when.
fn newest_state(e: &Engine, car: CarId) -> QResult<Option<(State, u64, u64)>> {
    let mut q = db::Query { source: Some(Source::Live), ..db::Query::default().limit(64) };
    let mut out: Option<(State, u64, u64)> = None;
    loop {
        let page = e.db().list::<StateRow>(car, &q)?;
        for row in page.items {
            let s = row.span;
            match out.as_mut() {
                Some((state, start, _)) if *state == s.state && s.end_ms >= *start => *start = s.start_ms.min(*start),
                Some(_) => return Ok(out),
                None => out = Some((s.state, s.start_ms, s.end_ms)),
            }
        }
        match page.next {
            Some(c) => q.after = Some(c),
            None => return Ok(out),
        }
    }
}

/// The car's newest `k` state spans (CAN), newest first, joined where the same state and buses touch: read back from the
/// newest row until `k` spans are whole.
pub(crate) fn newest_spans(e: &Engine, car: CarId, k: usize) -> QResult<Vec<StateSpan>> {
    let mut q = db::Query { source: Some(Source::Live), ..db::Query::default().limit(64) };
    let mut out: Vec<StateSpan> = Vec::new();
    let mut cur: Option<StateSpan> = None;
    loop {
        let page = e.db().list::<StateRow>(car, &q)?;
        for row in page.items {
            let s = row.span;
            match cur.as_mut() {
                Some(l) if s.end_ms == l.start_ms && l.state == s.state && l.buses == s.buses => {
                    l.start_ms = l.start_ms.min(s.start_ms);
                }
                _ => {
                    if let Some(done) = cur.replace(s) {
                        out.push(done);
                        if out.len() >= k {
                            return Ok(out);
                        }
                    }
                }
            }
        }
        match page.next {
            Some(c) => q.after = Some(c),
            None => break,
        }
    }
    out.extend(cur);
    Ok(out)
}

/// The start of the car's oldest row of any kind (state, drive, charge, update), if it has any.
fn oldest_ms(e: &Engine, car: CarId) -> QResult<Option<u64>> {
    let q = db::Query::default().oldest_first().limit(1);
    let db = e.db();
    let t = [
        db.list::<StateRow>(car, &q)?.items.first().map(|s| s.span.start_ms),
        db.list::<Drive>(car, &q)?.items.first().map(|d| d.start_ms),
        db.list::<Charge>(car, &q)?.items.first().map(|c| c.start_ms),
        db.list::<UpdateRow>(car, &q)?.items.first().map(|u| u.update.start_ms),
    ];
    Ok(t.into_iter().flatten().min())
}

/// Every timeline row of a car whose start is in `[a, b)`, oldest first. Each row is whole whatever the period: a
/// stretch between drives and charges runs from the one before (however long before) to the next one (after `b`
/// too), and the stretch after the last one runs to now (its last row still going), unless that one is still going.
pub(crate) fn all_rows_of(e: &Engine, car: CarId, a: u64, b: u64) -> QResult<Vec<Row>> {
    let c = car_of(e, car)?;
    if a >= b {
        return Ok(Vec::new());
    }
    let db = e.db();
    let now = crate::now_ms();
    let dx = super::drives::ctx_rated(e, &c)?;
    let cx = super::charges::ctx(e, &c)?;
    let shown = super::system::Shown::new(e, car, None)?;
    // from the drive or charge before the period: the stretch after it may reach in
    let from = super::parked::busy_start_before(e, car, &shown, a)?.unwrap_or(a).min(a);
    let per = Period::new(Some(from), Some(b));
    // the drives as the drives list shows them: with what the chosen import fills ([`super::gapfill`])
    let gaps = super::gapfill::Gaps::new(e, car, None)?;
    let drive_row = |d: &Drive| -> QResult<Row> {
        let (v, _) = super::drives::view_filled(&c, d, &dx, &gaps)?;
        Ok(Row {
            id: format!("drive:{}", d.start_ms),
            kind: "drive",
            start_ms: d.start_ms,
            end_ms: v.end_ms,
            start: Some(point(&v.start)),
            end: v.end_ms.map(|_| point(&v.end)),
            odometer_km: v.end_odometer_km,
            distance_km: v.distance_km,
            duration_ms: Some(v.duration_ms),
            soc_end_pct: v.end_soc_pct,
            soc_delta_pct: r(v.end_soc_pct.zip(v.start_soc_pct).map(|(x, y)| x - y), 1),
            range_end_km: v.end_range_km,
            range_delta_km: r(v.end_range_km.zip(v.start_range_km).map(|(x, y)| x - y), 1),
            energy_delta_kwh: v.energy_kwh.map(|k| -k),
            energy_basis: Some(v.energy_basis),
            outside_avg_c: v.outside_avg_c,
            cost: None,
            reference: Some(serde_json::json!({ "drive": v.id })),
            parked_ms: None,
            awake_reasons: Vec::new(),
            gap_reason: None,
            from: v.from.clone(),
            value_sources: v.value_sources.clone(),
            flags: serde_json::to_value(&v.flags).ok(),
            version: None,
            version_source: None,
            detected_by: None,
            changed_modules: None,
            ends: Ends::default(),
        })
    };
    // the charges as the charges list shows them, filled too
    let row_of = |ch: &Charge, v: &super::charges::ChargeView| {
        let measured = super::charge_mend::has_can(ch) && !v.flags.not_logged;
        let place = v.place.as_ref().map(|p| super::PlaceBrief { id: p.id.clone(), name: p.name.clone() });
        Row {
            id: format!("charge:{}", ch.start_ms),
            kind: "charge",
            start_ms: ch.start_ms,
            end_ms: v.end_ms,
            start: Some(Point {
                label: place.as_ref().map(|p| p.name.clone()).or(v.address.short.clone()),
                place,
                address: v.address.short.clone(),
                lat: v.position.as_ref().map(|p| p.lat),
                lon: v.position.as_ref().map(|p| p.lon),
            }),
            end: None,
            odometer_km: v.odometer_km,
            distance_km: None,
            duration_ms: v.charging_ms,
            soc_end_pct: v.end_soc_pct,
            soc_delta_pct: r(v.end_soc_pct.zip(v.start_soc_pct).map(|(x, y)| x - y), 1),
            range_end_km: v.end_range_km,
            range_delta_km: v.range_added_km,
            energy_delta_kwh: v.energy_added_kwh,
            energy_basis: Some(if measured { "measured" } else { "estimated" }),
            outside_avg_c: v.outside_avg_c,
            cost: v.cost.clone(),
            reference: Some(serde_json::json!({ "charge": v.id })),
            parked_ms: None,
            awake_reasons: if v.flags.not_logged { Vec::new() } else { vec!["charging"] },
            gap_reason: None,
            from: v.from.clone(),
            value_sources: v.value_sources.clone(),
            flags: serde_json::to_value(&v.flags).ok(),
            version: None,
            version_source: None,
            detected_by: None,
            changed_modules: None,
            ends: Ends::default(),
        }
    };
    let charge_row =
        |ch: &Charge| -> QResult<Row> { Ok(row_of(ch, &super::charges::view_filled(e, &c, ch, &cx, &gaps)?)) };
    let mut pieces: Vec<Piece> = Vec::new();
    for d in super::drives::rows(e, car, &per, None)? {
        pieces.push((d.start_ms, d.end_ms, drive_row(&d)?, d.source));
    }
    for ch in super::charges::rows(e, car, &per, None)? {
        pieces.push((ch.start_ms, ch.end_ms, charge_row(&ch)?, ch.source));
    }
    // the first one after the period ends the stretch the period's last one starts
    let next = match super::parked::next_busy(e, car, &shown, b)? {
        Some(Ok(d)) => Some((d.start_ms, d.end_ms, drive_row(&d)?, d.source)),
        Some(Err(ch)) => Some((ch.start_ms, ch.end_ms, charge_row(&ch)?, ch.source)),
        None => None,
    };
    pieces.sort_by_key(|p| p.0);
    let has_next = next.is_some();
    pieces.extend(next);
    // the stretches between them; after the last, to now (unless it is still going)
    let mut between: Vec<(u64, u64, usize, Option<usize>)> = Vec::new();
    let mut prev: Option<(usize, u64)> = None;
    for (i, p) in pieces.iter().enumerate() {
        if let Some((j, end)) = prev
            && p.0 > end
        {
            between.push((end, p.0, j, Some(i)));
        }
        if prev.is_none_or(|(_, end)| p.1 >= end) {
            prev = Some((i, p.1));
        }
    }
    // the newest data: what follows it up to now is unknown
    let data_end = data_end(e, car)?;
    if !has_next && let Some((j, end)) = prev {
        if pieces[j].2.end_ms.is_some() {
            if end < now {
                between.push((end, now, j, None));
            }
        } else if let Some(t) = data_end.map(|t| t.max(end)).filter(|&t| now.saturating_sub(t) >= GAP_MS) {
            // the drive or charge still going as far as the car's last data says, and the car silent since: a gap
            // from its last data to now
            between.push((t, now, j, None));
        }
    }
    between.retain(|&(x, y, _, _)| y > a && x < b);
    let mut out = Vec::new();
    if let (Some(lo), Some(hi)) = (between.iter().map(|s| s.0).min(), between.iter().map(|s| s.1).max()) {
        // the stretches' states, each moment once, and the unknown time in them: where the car's own log has a hole no
        // import knows (an import's own unknown time stays inside its parked row), and what follows the newest data
        let states = states_once(e, car, lo, hi, &shown)?;
        let mut unknowns: Vec<(u64, u64, Option<&'static str>)> = states
            .iter()
            .filter(|s| s.state == State::Unknown && s.source == Source::Live)
            .map(|s| (s.start_ms, s.end_ms, None))
            .collect();
        if let Some(t) = data_end.filter(|&t| t < now) {
            // no log has come since the newest data, but for the logs that arrived and are not worked on yet: those
            // are on their way into the history, not missing
            let pending = pending_spans(e, car).unwrap_or_default();
            unknowns.extend(tail_unknowns(t, now, &pending));
        }
        let now_soc = db.entry(car)?.and_then(super::possible::now_of).map(|n| (n.sample.car_soc(), n.sample.range_km));
        let now_reasons =
            if between.iter().any(|b| b.3.is_none()) { super::now::parked_reasons_now(e, car)? } else { Vec::new() };
        // why the unknown spans are unknown, read once the first one is met
        let mut why_cache: Option<QResult<Vec<Why>>> = None;
        let mut why = |ga: u64, gb: u64| {
            let w = why_cache.get_or_insert_with(|| why_unknown(e, car, lo, hi));
            match w {
                Ok(w) => classify(w, ga, gb).0,
                Err(_) => "no_log",
            }
        };
        for &(x, y, j, k) in &between {
            let inside: Vec<(u64, u64, Option<&'static str>)> =
                unknowns.iter().copied().filter(|&(p, q, _)| q > x && p < y).collect();
            stretch_rows(
                x,
                y,
                &pieces[j].2,
                pieces[j].3,
                k.map(|k| &pieces[k].2),
                &inside,
                &states,
                &mut why,
                now_soc.unwrap_or_default(),
                &now_reasons,
                &mut out,
            );
        }
    }
    out.extend(pieces.into_iter().map(|p| p.2));
    // the updates as the updates list shows them (one install, one row) and named as it names them: the same rows,
    // versions, sources and times ([`super::software::Naming`]). One known only between two readings is the moment of
    // the first one of the new version, with both in its flags: how long it took is not known.
    let naming = super::software::Naming::new(e, car)?;
    for u in naming.shown(None)? {
        let up = &u.update;
        let at = super::software::changed_ms(up);
        if !(a..b).contains(&at) {
            continue;
        }
        let between = super::software::between_readings(up) && up.start_ms < at;
        let ev = naming.event(u.id);
        let named = naming.named(&u)?;
        out.push(Row {
            id: format!("update:{at}"),
            kind: "update",
            start_ms: at,
            end_ms: up.end_ms,
            start: None,
            end: None,
            odometer_km: None,
            distance_km: None,
            duration_ms: Some(up.end_ms.unwrap_or(at).saturating_sub(at)),
            soc_end_pct: None,
            soc_delta_pct: None,
            range_end_km: None,
            range_delta_km: None,
            energy_delta_kwh: None,
            energy_basis: None,
            outside_avg_c: None,
            cost: None,
            reference: Some(serde_json::json!({ "update": u.id.to_string() })),
            parked_ms: None,
            awake_reasons: Vec::new(),
            gap_reason: None,
            from: super::Sources::of(up.source, up.inputs),
            value_sources: Default::default(),
            flags: match naming.dated(u.id) {
                Some(d) => Some(serde_json::json!({ "dated_by": d.by })),
                None => between.then(|| serde_json::json!({ "between_ms": [up.start_ms, at] })),
            },
            version: named.version,
            version_source: named.source,
            detected_by: ev.map(|_| "fingerprint"),
            changed_modules: ev.map(super::firmware::modules_of),
            ends: Ends::default(),
        });
    }
    health_test_rows(e, car, now, &mut out)?;
    // the charges no input logged: rows of their own beside the parked time and the gaps they lie in
    for n in super::not_logged::Estimates::new(e, &c, None, &shown)?.between(a, b)? {
        out.push(row_of(&n.charge, &n.view(e, &c, &cx)?));
    }
    super::offers::timeline_rows(e, car, &mut out)?;
    out.retain(|row| row.start_ms >= a && row.start_ms < b);
    out.sort_by_key(|row| row.start_ms);
    Ok(out)
}

/// Takes the time `[start, end)` out of the parked rows: a row wholly inside it is dropped, one that runs into it ends
/// where it starts, one that runs out of it starts where it ends, and one that spans it is both (the part after it a
/// row of its own, `parked:{end}`). A row still open ends at `open_end` for the counting. An end the cut made has none
/// of the stay's values ([`ParkedEnd::cut`]).
fn cut_parked(out: &mut Vec<Row>, start: u64, end: u64, open_end: u64) {
    let mut after = Vec::new();
    out.retain_mut(|row| {
        if row.kind != "parked" {
            return true;
        }
        let row_end = row.end_ms.unwrap_or(open_end);
        if row_end <= start || row.start_ms >= end {
            return true;
        }
        if row.start_ms >= start && row_end <= end {
            return false;
        }
        let old = row_end - row.start_ms;
        let trim = |row: &mut Row, from: u64, to: u64| {
            let new = to.saturating_sub(from);
            row.duration_ms = Some(new);
            if let Some(p) = row.parked_ms.as_mut() {
                let scale = |x: u64| (x as f64 * new as f64 / old.max(1) as f64).round() as u64;
                *p = ParkedMs {
                    asleep: scale(p.asleep),
                    awake: scale(p.awake),
                    awake_vehicle_bus_only: scale(p.awake_vehicle_bus_only),
                    unknown: scale(p.unknown),
                };
            }
        };
        if row.start_ms < start && row_end > end {
            let mut tail = row.clone();
            tail.id = format!("parked:{end}");
            tail.start_ms = end;
            tail.ends.start = ParkedEnd::CUT;
            trim(&mut tail, end, row_end);
            after.push(tail);
        }
        if row.start_ms < start {
            trim(row, row.start_ms, start);
            row.end_ms = Some(start);
            row.ends.end = ParkedEnd::CUT;
        } else {
            trim(row, end, row_end);
            row.id = format!("parked:{end}");
            row.start_ms = end;
            row.ends.start = ParkedEnd::CUT;
        }
        true
    });
    out.extend(after);
}

/// The battery health tests among the rows: one `health_test` row each, from its start to its end (to its newest
/// second while it goes on), with its discharge and charge as segments in its flags. The charge stays a charge, its
/// flags naming the test; the parked time inside the test is the test's: a parked row wholly inside it is left out,
/// one that runs into it ends where the test starts, one that runs out of it starts where the test ends, one that
/// spans it is both.
fn health_test_rows(e: &Engine, car: CarId, now: u64, out: &mut Vec<Row>) -> QResult<()> {
    use model::{HealthOutcome, HealthTest};
    let tests: Vec<(HealthTest, Option<f64>)> = super::health_test::stored(e, car)?;
    for (t, service) in tests {
        let id = super::health_test::id_word(t.id);
        let open = t.outcome == HealthOutcome::Ongoing;
        let end = t.end_ms.unwrap_or(t.last_ms).max(t.start_ms);
        let dis_end = t.discharge_end_ms.unwrap_or(end);
        let seg = |kind: &str, a: u64, b: u64, kwh: Option<f64>| serde_json::json!({ "kind": kind, "start_ms": a, "end_ms": b, "energy_kwh": r(kwh, 2) });
        let mut segments = vec![seg("discharge", t.start_ms, dis_end, t.discharged_kwh)];
        if let Some(c) = t.charge_start_ms {
            segments.push(seg("charge", c, end, t.charged_kwh));
        }
        // the parked time inside the test is the test's
        cut_parked(out, t.start_ms, end, now.max(end));
        // the charge in it stays a charge, and says it is the test's
        let charge_from = t.charge_start_ms.unwrap_or(t.start_ms);
        for row in out.iter_mut().filter(|row| row.kind == "charge") {
            let row_end = row.end_ms.unwrap_or(now.max(end));
            if row.start_ms < end
                && row_end > charge_from
                && let Some(f) = row.flags.as_mut().and_then(|f| f.as_object_mut())
            {
                f.insert("health_test".into(), serde_json::Value::String(id.clone()));
            }
        }
        let flags = serde_json::json!({
            "in_progress": open,
            "phase": t.phase,
            "outcome": t.outcome,
            "abort_reason": t.abort_reason,
            "soc_start_pct": r(t.soc_start, 1),
            "soc_floor_pct": r(t.soc_floor, 1),
            "discharged_kwh": r(t.discharged_kwh, 2),
            "charged_kwh": r(t.charged_kwh, 2),
            "nfp_before_kwh": r(t.nfp_before_kwh, 2),
            "nfp_after_kwh": r(t.nfp_after_kwh, 2),
            "service_health_pct": service,
            "segments": segments,
        });
        out.push(Row {
            id: format!("health_test:{}", t.start_ms),
            kind: "health_test",
            start_ms: t.start_ms,
            end_ms: t.end_ms,
            start: None,
            end: None,
            odometer_km: r(t.odometer_km, 1),
            distance_km: None,
            duration_ms: Some(end - t.start_ms),
            soc_end_pct: r(t.soc_end, 1),
            soc_delta_pct: r(t.soc_end.zip(t.soc_start).map(|(x, y)| x - y), 1),
            range_end_km: None,
            range_delta_km: None,
            energy_delta_kwh: r(
                (t.discharged_kwh.is_some() || t.charged_kwh.is_some())
                    .then(|| t.charged_kwh.unwrap_or(0.0) - t.discharged_kwh.unwrap_or(0.0)),
                2,
            ),
            energy_basis: Some("measured"),
            outside_avg_c: None,
            cost: None,
            reference: Some(serde_json::json!({ "health_test": id })),
            parked_ms: None,
            awake_reasons: vec!["charging"],
            gap_reason: None,
            from: super::Sources::family(model::Source::Live),
            value_sources: Default::default(),
            flags: Some(flags),
            version: None,
            version_source: None,
            detected_by: Some(t.detected_by.word()),
            changed_modules: None,
            ends: Ends::default(),
        });
    }
    Ok(())
}

/// Each parked row's battery % and range at its end and how far they moved, and the energy the pack lost over it
/// (negative, `energy_basis` `measured` from its own counter or energy remaining, `estimated` from the range lost), as
/// `/parked` measures a spell. At an end a gap or a health test cut, the values are those of the row's own sample
/// nearest to it: never one from across the cut, whose loss is not this row's. With no sample in the row they are
/// not known there.
/// A stay the car drove in with no log of it has no energy lost, as on `/parked`; one a gap cut has the loss of its own
/// side of the gap. Nor has any part of one a charge no input logged lies in: what the battery gained hides it.
fn fill_energy(e: &Engine, c: &Car, rows: &mut [Row]) -> QResult<()> {
    let (car, now) = (c.id, crate::now_ms());
    let whole = |r: &Row| r.kind == "parked" && !r.ends.start.cut && !r.ends.end.cut;
    let span = rows.iter().filter(|r| whole(r)).fold(None, |s: Option<(u64, u64)>, r| {
        let (x, y) = (r.start_ms, r.end_ms.unwrap_or(now));
        Some(s.map_or((x, y), |(a, b)| (a.min(x), b.max(y))))
    });
    let moved = match span {
        Some((a, b)) => super::parked::moved_stays(e, c, a, b)?,
        None => Vec::new(),
    };
    let charged = super::not_logged::Estimates::new(e, c, None, &super::system::Shown::new(e, car, None)?)?;
    let mut rated = super::parked::Rated::new(e, c);
    let mut sampler: Option<super::parked::Sampler<'_>> = None;
    for row in rows.iter_mut().filter(|r| r.kind == "parked") {
        let (x, y) = (row.start_ms, row.end_ms.unwrap_or(now));
        let s = match sampler.as_mut() {
            Some(s) => s,
            None => sampler.insert(super::parked::Sampler::new(e, car, Source::Live, &super::parked::END_FIELDS)?),
        };
        let Ends { mut start, mut end } = row.ends;
        let first = s.at(x, if start.cut { x } else { x.saturating_sub(super::parked::EDGE_MS) }, y)?;
        let last = s.at(y, x, if end.cut { y } else { y.saturating_add(super::parked::EDGE_MS) })?;
        for (at, read) in [(&mut start, &first), (&mut end, &last)] {
            if at.cut {
                // (in [`super::parked::END_FIELDS`]: the battery % third, the rated range fourth)
                at.soc = r(read.get(2).copied().flatten(), 1);
                at.range_km = r(read.get(3).copied().flatten(), 1);
            }
        }
        row.soc_end_pct = end.soc;
        row.soc_delta_pct = r(end.soc.zip(start.soc).map(|(b, a)| b - a), 1);
        row.range_end_km = end.range_km;
        row.range_delta_km = r(end.range_km.zip(start.range_km).map(|(b, a)| b - a), 1);
        let (k, method) = rated.energy(Some(&first), Some(&last), start.range_km, end.range_km)?;
        // (driving with no log of it is no energy lost while parked)
        let drove = !start.cut && !end.cut && moved.iter().any(|&(a, b)| a < y && x < b);
        let k = k.filter(|_| !drove && charged.meeting(x, y).is_none());
        row.energy_delta_kwh = r(k.map(|k| -k), 3);
        row.energy_basis = k.map(|_| if method == "range" { "estimated" } else { "measured" });
    }
    Ok(())
}

/// Splits `kinds=drive,charge` (spaces and empty parts are let be).
fn parse_kinds(k: Option<&str>) -> QResult<Vec<&'static str>> {
    let parts: Vec<&str> = k.unwrap_or("").split(',').map(str::trim).filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return Ok(KINDS.to_vec());
    }
    let mut out = Vec::new();
    for p in parts {
        let Some(k) = KINDS.iter().find(|k| **k == p) else {
            return Err(QueryError::bad("kinds", &format!("{p}: one of {}", KINDS.join(", "))));
        };
        if !out.contains(k) {
            out.push(*k);
        }
    }
    Ok(out)
}

/// How long a stretch of time the timeline reads at first for a page; it doubles while the page is not full.
const WINDOW_MS: u64 = 3 * 86_400_000;

/// `/cars/{car}/timeline`, newest first. A page reads the history back from its cursor a window at a time (each
/// window's rows whole, as [`all_rows_of`] makes them), and stops once the page is full: never the whole period.
pub fn timeline(e: &Engine, car: CarId, q: &TimelineQuery, paging: &Paging) -> QResult<Scoped<List<Row>>> {
    let c = car_of(e, car)?;
    let (a, b) = q.period.bounds()?;
    let kinds = parse_kinds(q.kinds.as_deref())?;
    let place = match q.place.as_deref().filter(|p| !p.is_empty()) {
        Some(p) => Some(
            parse_place(p)
                .filter(|&id| e.places().get(id).is_some())
                .ok_or_else(|| QueryError::bad("place", "no such place"))?,
        ),
        None => None,
    };
    let needle = q.q.as_deref().map(str::to_lowercase).filter(|s| !s.is_empty());
    // (`-2`: a cursor from when updates known between two readings went by the first one is refused)
    let sig = format!("timeline-2|{car}|{}|{:?}|{:?}|{:?}", q.period.sig(), q.kinds, q.place, q.q);
    let limit = paging.limit()?;
    let after = super::read_after(paging, &sig)?;
    let key = |r: &Row| (r.start_ms as f64, r.id.clone());
    let keep = |r: &Row| {
        kinds.contains(&r.kind)
            && place.is_none_or(|id| {
                [&r.start, &r.end]
                    .into_iter()
                    .flatten()
                    .any(|p| p.place.as_ref().and_then(|x| parse_place(&x.id)) == Some(id))
            })
            && needle.as_ref().is_none_or(|n| words(r).contains(n.as_str()))
    };
    let mut rows: Vec<Row> = Vec::new();
    if let Some(lo) = oldest_ms(e, car)?.map(|t| t.max(a)) {
        // nothing starts after now
        let top = b.min(crate::now_ms().saturating_add(1));
        let mut hi = after.as_ref().map_or(top, |(k, _)| (*k as u64).saturating_add(1).min(top));
        let mut w = WINDOW_MS;
        while hi > lo && rows.len() <= limit {
            let wa = hi.saturating_sub(w).max(lo);
            let mut got: Vec<Row> = all_rows_of(e, car, wa, hi)?
                .into_iter()
                .filter(|r| keep(r))
                .filter(|r| {
                    after.as_ref().is_none_or(|at| super::cmp_key(&key(r), at, true) == std::cmp::Ordering::Greater)
                })
                .collect();
            got.sort_by(|x, y| super::cmp_key(&key(x), &key(y), true));
            rows.extend(got);
            hi = wa;
            w = w.saturating_mul(2);
        }
    }
    let more = rows.len() > limit;
    rows.truncate(limit);
    let next = match rows.last() {
        Some(last) if more => Some(super::make_after(&key(last), &sig)?),
        _ => None,
    };
    fill_energy(e, &c, &mut rows)?;
    Ok(scoped(&c, List { items: rows, next, total: None }))
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StateItem {
    pub id: String,
    /// `online`, `asleep`, `unknown`.
    pub state: &'static str,
    pub start_ms: u64,
    pub end_ms: Option<u64>,
    pub buses: Vec<&'static str>,
    #[serde(flatten)]
    pub from: super::Sources,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Current {
    pub state: &'static str,
    pub since_ms: Option<u64>,
    pub at_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Shares {
    pub parked: Option<f64>,
    pub asleep: Option<f64>,
    pub awake: Option<f64>,
    pub unknown: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct States {
    pub items: Vec<StateItem>,
    pub next: Option<String>,
    pub current: Current,
    pub last_change_ms: Option<u64>,
    pub share_pct: Shares,
}

pub(crate) fn state_word(s: State) -> &'static str {
    match s {
        State::Online => "online",
        State::Asleep => "asleep",
        State::Unknown => "unknown",
    }
}

fn bus_words(b: &[String]) -> Vec<&'static str> {
    let mut v = Vec::new();
    if b.iter().any(|x| x == "can0") {
        v.push("vehicle");
    }
    if b.iter().any(|x| x == "can1") {
        v.push("chassis");
    }
    v
}

/// The state spans of a car, joined where the same state and buses touch (the timeline splits them at idle cut
/// points).
pub(crate) fn joined(spans: Vec<StateSpan>) -> Vec<StateSpan> {
    let mut out: Vec<StateSpan> = Vec::new();
    for s in spans {
        match out.last_mut() {
            Some(l)
                if l.end_ms == s.start_ms
                    && l.state == s.state
                    && l.buses == s.buses
                    && l.source == s.source
                    && l.inputs == s.inputs =>
            {
                l.end_ms = s.end_ms;
            }
            _ => out.push(s),
        }
    }
    out
}

/// `/cars/{car}/states`, newest first. A span belongs to the period by its start and keeps its own start, end and
/// id (the stored rows are joined across the period's edges); the shares are of the period, clipped. Every source's
/// states, each moment once ([`each_state_once`]). `current` is the car's newest state whatever the period, since
/// when its touching spans say so whatever their buses; only the span that ends with it has `end_ms` null.
/// `last_change_ms` is since when the car drives, charges, is parked or asleep, as its Now says. The spans stream past
/// (a page and the sums are kept, never the period's rows).
pub fn states(e: &Engine, car: CarId, period: &Period, paging: &Paging) -> QResult<Scoped<States>> {
    let c = car_of(e, car)?;
    let (a, b) = period.bounds()?;
    let sig = format!("states|{car}|{}", period.sig());
    let limit = paging.limit()?;
    let after = super::read_after(paging, &sig)?;
    let now = e.db().entry(car)?.and_then(super::possible::now_of);
    let current = newest_state(e, car)?;
    let last_change_ms = super::now::state_now(e, car, now.as_ref())?.since_ms;
    let b_eff = b.min(crate::now_ms());
    let (mut known, mut driving, mut asleep, mut online) = (0u64, 0u64, 0u64, 0u64);
    let mut first: Option<u64> = None;
    let mut best = super::drives::Best::new(limit + 1, true, after);
    if a < b {
        let shown = super::system::Shown::new(e, car, None)?;
        each_state_once(e, car, a.saturating_sub(1), &shown, |s| {
            if s.start_ms >= b {
                return Ok(false);
            }
            let (x, y) = (s.start_ms.max(a), s.end_ms.min(b_eff));
            if y > x {
                first.get_or_insert(x);
                match s.state {
                    State::Asleep => {
                        asleep += y - x;
                        known += y - x;
                    }
                    State::Online => {
                        online += y - x;
                        known += y - x;
                    }
                    State::Unknown => {}
                }
            }
            if s.start_ms >= a {
                // (the row nothing of the car's own inputs comes after)
                let last = current.is_some_and(|(_, _, end)| s.end_ms >= end);
                let going = now.is_some() && s.source == Source::Live && last;
                let item = StateItem {
                    id: s.start_ms.to_string(),
                    state: state_word(s.state),
                    start_ms: s.start_ms,
                    end_ms: (!going).then_some(s.end_ms),
                    buses: bus_words(&s.buses),
                    from: super::Sources::of(s.source, s.inputs),
                };
                best.offer((s.start_ms as f64, item.id.clone()), item);
            }
            Ok(true)
        })?;
        // (a drive that began before the period and goes on into it too: its time in the period is driven, not parked)
        super::reports::overlapping::<Drive>(e, car, a, b_eff, None, false, |d| {
            if shown.keep(d.source, d.inputs, d.start_ms) {
                driving += d.end_ms.min(b_eff).saturating_sub(d.start_ms.max(a));
            }
            Ok(true)
        })?;
    }
    let (items, next) = super::drives::page_of(best, limit, &sig)?;
    let whole = b_eff.saturating_sub(first.unwrap_or(a).max(a));
    let pct = |x: u64, of: u64| r((of > 0).then(|| x as f64 / of as f64 * 100.0), 1);
    Ok(scoped(
        &c,
        States {
            items,
            next,
            current: Current {
                state: current.map_or("unknown", |s| state_word(s.0)),
                since_ms: current.map(|s| s.1),
                at_ms: now.map(|n| n.at_ms),
            },
            last_change_ms,
            share_pct: Shares {
                parked: pct(known.saturating_sub(driving), known),
                asleep: pct(asleep, whole),
                awake: pct(online, whole),
                unknown: pct(whole.saturating_sub(known), whole),
            },
        },
    ))
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Segment {
    /// `driving`, `charging`, `online`, `online_vehicle_bus_only`, `asleep`, `unknown`, `updating`.
    pub kind: &'static str,
    pub start_ms: u64,
    pub end_ms: u64,
    /// `{ drive: id }`, `{ charge: id }` or `{ update: id }`; null for the states between them.
    #[serde(rename = "ref")]
    pub reference: Option<serde_json::Value>,
    #[serde(flatten)]
    pub from: super::Sources,
}

/// The strip's segments of a period, and the period they cover (`to_ms` no later than now).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Activity {
    pub from_ms: u64,
    pub to_ms: u64,
    pub items: Vec<Segment>,
    /// Always null: the strip is one list.
    pub next: Option<String>,
}

/// `s` less the time of `taken` (in time order and apart): the pieces left of it.
fn less(s: Segment, taken: &[Segment], out: &mut Vec<Segment>) {
    let mut cur = s.start_ms;
    let i = taken.partition_point(|x| x.end_ms <= cur);
    for x in taken[i..].iter().take_while(|x| x.start_ms < s.end_ms) {
        if x.start_ms > cur {
            out.push(Segment { start_ms: cur, end_ms: x.start_ms, ..s.clone() });
        }
        cur = cur.max(x.end_ms);
    }
    if s.end_ms > cur {
        out.push(Segment { start_ms: cur, ..s });
    }
}

/// Adds `segs` to `taken` (in time order and apart) where nothing is yet: the earlier of two that overlap keeps their
/// time.
fn take_free(taken: &mut Vec<Segment>, mut segs: Vec<Segment>) {
    segs.sort_by_key(|s| s.start_ms);
    let mut free = Vec::with_capacity(segs.len());
    let mut end = 0;
    for mut s in segs {
        s.start_ms = s.start_ms.max(end);
        if s.end_ms > s.start_ms {
            end = s.end_ms;
            less(s, taken, &mut free);
        }
    }
    taken.append(&mut free);
    taken.sort_by_key(|s| s.start_ms);
}

/// The strip's segments of a period, clipped to it (default the last 24 hours) and to now, every one of them (what
/// a trip's time in each state is summed from), oldest first and apart: a moment is in one of them alone. A drive goes
/// before a charge, and both before an update, which takes no time the car slept: a fingerprint update's row runs from
/// the last reading of the old firmware to the first of the new one, not from the install's start to its end, so it
/// takes only time the car was awake. The states are each moment's once ([`states_once`]), and the time since the car's
/// data stopped is unknown ([`super::reports::still_unknown`]).
pub fn activity(e: &Engine, car: CarId, period: &Period) -> QResult<Scoped<Activity>> {
    let c = car_of(e, car)?;
    let now = crate::now_ms();
    let (a, b) = period.window(86_400_000, now)?;
    let b = b.min(now).max(a);
    let shown = super::system::Shown::new(e, car, None)?;
    let spans = states_once(e, car, a, b, &shown)?;
    let mut busy: Vec<Segment> = Vec::new();
    let mut drives: Vec<Segment> = Vec::new();
    for d in super::drives::rows(e, car, &Period::new(Some(a.saturating_sub(86_400_000)), Some(b)), None)? {
        if d.end_ms > a {
            drives.push(Segment {
                kind: "driving",
                start_ms: d.start_ms.max(a),
                end_ms: d.end_ms.min(b),
                reference: Some(serde_json::json!({ "drive": d.id.to_string() })),
                from: super::Sources::of(d.source, d.inputs),
            });
        }
    }
    take_free(&mut busy, drives);
    let mut charges: Vec<Segment> = Vec::new();
    for ch in super::charges::rows(e, car, &Period::new(Some(a.saturating_sub(7 * 86_400_000)), Some(b)), None)? {
        if ch.end_ms > a {
            charges.push(Segment {
                kind: "charging",
                start_ms: ch.start_ms.max(a),
                end_ms: ch.end_ms.min(b),
                reference: Some(serde_json::json!({ "charge": ch.id.to_string() })),
                from: super::Sources::of(ch.source, ch.inputs),
            });
        }
    }
    take_free(&mut busy, charges);
    // the spans as segments, in the period
    let mut states: Vec<Segment> = spans
        .iter()
        .map(|s| Segment {
            kind: match s.state {
                State::Asleep => "asleep",
                State::Unknown => "unknown",
                State::Online if vehicle_bus_only(s) => "online_vehicle_bus_only",
                State::Online => "online",
            },
            start_ms: s.start_ms.max(a),
            end_ms: s.end_ms.min(b),
            reference: None,
            from: super::Sources::of(s.source, s.inputs),
        })
        .filter(|s| s.end_ms > s.start_ms)
        .collect();
    if let Some(t) = super::reports::still_unknown(e, car)? {
        let start = states.last().map_or(t, |s| s.end_ms.max(t)).max(a);
        if start < b {
            states.push(Segment {
                kind: "unknown",
                start_ms: start,
                end_ms: b,
                reference: None,
                from: states.last().map_or_else(|| super::Sources::family(Source::Live), |s| s.from.clone()),
            });
        }
    }
    let naming = super::software::Naming::new(e, car)?;
    let mut updates: Vec<Segment> = Vec::new();
    // (the rows and times the updates list shows, begun no more than a day before the period)
    for u in naming.shown(None)? {
        if !(a.saturating_sub(86_400_000)..b).contains(&u.update.start_ms) || u.update.end_ms.is_some_and(|t| t < a) {
            continue;
        }
        // (one known only between two readings, its own or another source's that dates it, has no time it was
        // installing in: nothing is drawn of it)
        let dated = naming.dated(u.id);
        if super::software::between_readings(&u.update) || dated.is_some_and(|d| !d.install) {
            continue;
        }
        let (start, end) = (u.update.start_ms.max(a), u.update.end_ms.unwrap_or(b).min(b));
        let segment = |start_ms: u64, end_ms: u64| Segment {
            kind: "updating",
            start_ms,
            end_ms,
            reference: Some(serde_json::json!({ "update": u.id.to_string() })),
            from: super::Sources::of(u.update.source, u.update.inputs),
        };
        let first = states.partition_point(|s| s.end_ms <= start);
        let inside = states[first..].iter().take_while(|s| s.start_ms < end);
        if dated.is_none() && naming.event(u.id).is_some() {
            updates.extend(
                inside
                    .filter(|s| !matches!(s.kind, "asleep" | "unknown"))
                    .map(|s| segment(s.start_ms.max(start), s.end_ms.min(end))),
            );
        } else if end > start {
            let asleep: Vec<Segment> = inside.filter(|s| s.kind == "asleep").cloned().collect();
            less(segment(start, end), &asleep, &mut updates);
        }
    }
    take_free(&mut busy, updates);
    let mut out = Vec::with_capacity(states.len() + busy.len());
    for s in states {
        less(s, &busy, &mut out);
    }
    out.append(&mut busy);
    out.sort_by_key(|s| s.start_ms);
    Ok(scoped(&c, Activity { from_ms: a, to_ms: b, items: out, next: None }))
}

/// How many segments `/activity` answers at most (about one per pixel of a wide strip).
pub const STRIP_SEGMENTS: u64 = 1500;

/// `/cars/{car}/activity` for the strip: [`activity`] with segments shorter than the period's `1/max` folded into
/// the one before them (or after, at the start), so the answer stays near `max` segments however long the period. The
/// period counts from its first segment: the whole history asks from 1970, and nothing is drawn before the first data.
pub fn activity_strip(e: &Engine, car: CarId, period: &Period, max: u64) -> QResult<Scoped<Activity>> {
    let mut act = activity(e, car, period)?;
    let from = act.body.items.first().map_or(act.body.from_ms, |s| s.start_ms);
    let min = (act.body.to_ms.saturating_sub(from) / max.max(1)).max(1);
    act.body.items = fold(std::mem::take(&mut act.body.items), min);
    Ok(act)
}

/// Folds segments shorter than `min` into their neighbour, and joins touching segments of one kind with no ref.
fn fold(segs: Vec<Segment>, min: u64) -> Vec<Segment> {
    let mut out: Vec<Segment> = Vec::new();
    for mut s in segs {
        let len = s.end_ms.saturating_sub(s.start_ms);
        if let Some(l) = out.last_mut()
            && l.end_ms >= s.start_ms
        {
            let same = l.kind == s.kind && l.reference.is_none() && s.reference.is_none() && l.from == s.from;
            if len < min || same {
                l.end_ms = l.end_ms.max(s.end_ms);
                continue;
            }
            if l.end_ms.saturating_sub(l.start_ms) < min {
                // the one before is too short to show: this one takes its time
                s.start_ms = s.start_ms.min(l.start_ms);
                out.pop();
            }
        }
        out.push(s);
    }
    out
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GapRow {
    pub id: String,
    pub start_ms: u64,
    pub end_ms: Option<u64>,
    pub duration_ms: u64,
    pub odometer_jump_km: Option<f64>,
    pub from_place: Option<super::PlaceBrief>,
    pub to_place: Option<super::PlaceBrief>,
    /// `no_log`, `not_recorded`, `chain_gap`, `unknown`, `arriving` (logs that arrived and are not worked on yet).
    pub cause: &'static str,
    pub gap_reason: &'static str,
    #[serde(flatten)]
    pub from: super::Sources,
    pub inside: Option<serde_json::Value>,
}

/// A span the car's records say has no usable data, and why: the timeline's word (`failed_check`, `unreadable`,
/// `other_vin`, `dropped_frames`, `not_recorded`, `arriving`, `no_log`) and the gap's cause (`unknown`,
/// `not_recorded`, `chain_gap`, `arriving`, `no_log`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Why {
    pub from_ms: u64,
    pub to_ms: u64,
    pub reason: &'static str,
    pub cause: &'static str,
}

/// How close a reason must lie to an unknown span to be its reason (a pause ends where recording starts again; lost
/// frames sit beside the span they leave unknown).
const NEAR_MS: u64 = 2_000;

/// The timeline's word and the gap's cause for a log the records keep as a hole, from the reason the pipeline wrote
/// ([`crate::records::Outcome::Hole`]): `not_stored` is no log; a log that could not be decoded (`unreadable: ...`)
/// and one that names another car's VIN (`other_vin`) are said as that, not as a log that failed its check.
pub(crate) fn hole_why(reason: &str) -> (&'static str, &'static str) {
    match reason {
        "not_stored" => ("no_log", "no_log"),
        "other_vin" => ("other_vin", "unknown"),
        r if r.starts_with("unreadable") => ("unreadable", "unknown"),
        _ => ("failed_check", "unknown"),
    }
}

/// How far before the car's newest data the judge's records are looked through for logs that arrived and are not
/// worked on yet ([`pending_spans`]): a backlog told while the server runs is in the engine's own list of logs told.
const PENDING_LOOK_MS: u64 = 2 * 86_400_000;

/// How long before the look's start ([`PENDING_LOOK_MS`]) the records it reads were judged from: a log whose name
/// starts in the look was judged after it, but for a car clock that runs ahead of the server's by up to this.
const PENDING_JUDGED_BEFORE_MS: u64 = 86_400_000;

/// The time the car's logs that arrived and are not worked on yet cover, each log as the minute its name starts,
/// joined where they meet, oldest first: the logs of the car's keys told and not yet taken by the car's lane, and those
/// the judge holds (not waiting for a sidecar) from two days before the car's newest data on with no record yet
/// (a restart: the lane's list starts empty), read from the records judged since then
/// ([`ingest::judge::Judge::judged_since`]), never the keys' whole books. Of the car's own keys only: what the
/// timeline says "arriving" for.
pub(crate) fn pending_spans(e: &Engine, car: CarId) -> QResult<Vec<(u64, u64)>> {
    let c = car_of(e, car)?;
    let mut starts: Vec<u64> = logs_held(e, &c)?.booked.clone();
    {
        let told = crate::lock(&e.inner.told);
        for key in &c.vehicle_keys {
            if let Some(q) = told.get(key) {
                starts.extend(q.iter().filter_map(|n| crate::records::name_start_ms(n)));
            }
        }
    }
    starts.sort_unstable();
    starts.dedup();
    let mut out: Vec<(u64, u64)> = Vec::new();
    for s in starts {
        let end = s.saturating_add(60_000);
        match out.last_mut() {
            Some(l) if s <= l.1.saturating_add(NEAR_MS) => l.1 = l.1.max(end),
            _ => out.push((s, end)),
        }
    }
    Ok(out)
}

/// The minutes of the car's logs that wait for a sidecar, as [`pending_spans`] looks for the others.
pub(crate) fn waiting_spans(e: &Engine, car: CarId) -> QResult<Vec<(u64, u64)>> {
    let held = logs_held(e, &car_of(e, car)?)?;
    Ok(held.waiting.iter().map(|&s| (s, s.saturating_add(60_000))).collect())
}

/// When the logs the judge holds that the car has no record of start.
#[derive(Debug, Default)]
struct LogsHeld {
    /// Judged, and not worked on yet.
    booked: Vec<u64>,
    /// Waiting for a sidecar.
    waiting: Vec<u64>,
}

fn logs_held(e: &Engine, c: &Car) -> QResult<std::sync::Arc<LogsHeld>> {
    use crate::records;
    let (db, car) = (e.db(), c.id);
    let meta = records::meta(db, car)?;
    let at: Vec<(&String, Option<(u64, usize)>)> =
        c.vehicle_keys.iter().map(|k| (k, e.judge().changes_here(k))).collect();
    let since = meta.newest_ms.unwrap_or(0).saturating_sub(PENDING_LOOK_MS);
    // (kept while the keys' records and the car's records of its logs stay the same)
    let extra = crate::memo::key(&(&at, since, meta.last_done_ms, meta.decoded, meta.holes));
    e.memo(car, "pending-logs", crate::memo::On::Imported, extra, || -> QResult<LogsHeld> {
        let mut out = LogsHeld::default();
        let mut day: Option<(u32, std::sync::Arc<records::DayRec>)> = None;
        for key in &c.vehicle_keys {
            // (only the records judged from a little before the look on: a log is judged after its minute, so every
            // log whose name starts in the look is among them; answered from what the judge's own writes kept, never
            // a copy of the key's whole history, nor a hold of a key too big to mirror at every look)
            let judged = e.judge().judged_since_here(key, since.saturating_sub(PENDING_JUDGED_BEFORE_MS));
            for (name, r) in judged {
                let Some(start) = records::name_start_ms(&name).filter(|&s| s >= since) else { continue };
                if r.status == ingest::judge::Status::Waiting {
                    out.waiting.push(start);
                    continue;
                }
                let d = records::day_of(start);
                if day.as_ref().is_none_or(|(x, _)| *x != d) {
                    day = Some((d, records::day_shared(db, car, d)?));
                }
                if day.as_ref().is_some_and(|(_, rec)| !rec.logs.contains_key(&name)) {
                    out.booked.push(start);
                }
            }
        }
        Ok(out)
    })
}

/// The tail after the car's newest data (`[t, now)`) as unknown spans with their word: where logs arrived that are
/// not worked on yet ([`pending_spans`]) `arriving`, elsewhere `no_log` (no log came for that time).
fn tail_unknowns(t: u64, now: u64, pending: &[(u64, u64)]) -> Vec<(u64, u64, Option<&'static str>)> {
    let mut out = Vec::new();
    let mut at = t;
    for &(a, b) in pending {
        let (a, b) = (a.max(at), b.min(now));
        if b <= a {
            continue;
        }
        // (a log that starts within a minute of the last data covers from it on: the minute a log names is when it
        // opened, a little after the frames before it)
        let start = if a > at.saturating_add(60_000) {
            out.push((at, a, Some("no_log")));
            a
        } else {
            at
        };
        out.push((start, b, Some("arriving")));
        at = b;
    }
    if at < now {
        out.push((at, now, Some("no_log")));
    }
    out
}

/// The logs that arrived and are not worked on yet in `[a, b)`, as reasons ([`pending_spans`]): `arriving`.
pub(crate) fn pending_why(e: &Engine, car: CarId, a: u64, b: u64) -> QResult<Vec<Why>> {
    Ok(pending_spans(e, car)?
        .into_iter()
        .filter(|&(x, y)| y > a && x < b)
        .map(|(x, y)| Why { from_ms: x, to_ms: y, reason: "arriving", cause: "arriving" })
        .collect())
}

/// The reasons the records keep for `[a, b)`: logs left out (failed their check, named another VIN, could not be
/// read, or never stored), pauses in recording and lost frames of decoded logs, gaps in each key's chain, and logs
/// that arrived and are not worked on yet.
pub(crate) fn why_unknown(e: &Engine, car: CarId, a: u64, b: u64) -> QResult<Vec<Why>> {
    let meta = crate::records::meta(e.db(), car)?;
    let mut out = pending_why(e, car, a, b)?;
    for day in super::day_marks::over(e, car, &meta, a, b)? {
        out.extend(day.whys(a, b).cloned());
    }
    for (x, y) in chain_gaps(e, car)? {
        if y > a && x < b {
            out.push(Why { from_ms: x, to_ms: y, reason: "no_log", cause: "chain_gap" });
        }
    }
    Ok(out)
}

/// The spans of each key's missing chain links: from the minute of the log before the gap to the start of the log
/// after it.
/// Kept while the car's keys' records stay the same ([`ingest::Judge::changes`]).
pub(crate) fn chain_gaps(e: &Engine, car: CarId) -> QResult<Vec<(u64, u64)>> {
    let c = car_of(e, car)?;
    let at: Vec<(&String, Option<(u64, usize)>)> =
        c.vehicle_keys.iter().map(|k| (k, e.judge().changes_here(k))).collect();
    let kept = e.memo(car, "chain-gaps", crate::memo::On::Imported, crate::memo::key(&at), || chain_gaps_of(e, &c))?;
    Ok(kept.as_ref().clone())
}

fn chain_gaps_of(e: &Engine, c: &model::Car) -> QResult<Vec<(u64, u64)>> {
    let mut out = Vec::new();
    for key in &c.vehicle_keys {
        let chain = e.judge().chain_here(key);
        let gaps: Vec<(u64, u64)> = chain
            .report
            .issues
            .iter()
            .filter_map(|i| match i {
                trust::ChainIssue::Gap { from, to, .. } => Some((*from, *to)),
                _ => None,
            })
            .collect();
        if gaps.is_empty() {
            continue;
        }
        let book = e.judge().book_here(key);
        let at: std::collections::BTreeMap<u64, u64> = book
            .logs
            .iter()
            .filter_map(|(n, r)| Some((r.link.as_ref()?.index, crate::records::name_start_ms(n)?)))
            .collect();
        for (from, to) in gaps {
            let before = from.checked_sub(1).and_then(|i| at.get(&i)).map(|t| t + 60_000);
            let after = to.checked_add(1).and_then(|i| at.get(&i)).copied();
            if let (Some(x), Some(y)) = (before, after)
                && y > x
            {
                out.push((x, y));
            }
        }
    }
    out.sort_unstable();
    Ok(out)
}

/// Why `[x, y)` is unknown: the timeline's word and the gap's cause. A log that failed its check comes first, then
/// one that could not be read, one that named another VIN and one that lost frames, then a gap in the chain, then a
/// pause in recording, then a log that arrived and is not worked on yet (`arriving`); else no log came.
pub(crate) fn classify(why: &[Why], x: u64, y: u64) -> (&'static str, &'static str) {
    let near = |w: &&Why| w.from_ms < y.saturating_add(NEAR_MS) && w.to_ms.saturating_add(NEAR_MS) > x;
    let first = |reason: &str, cause: &str| why.iter().filter(near).find(|w| w.reason == reason && w.cause == cause);
    let order = [
        ("failed_check", "unknown"),
        ("unreadable", "unknown"),
        ("other_vin", "unknown"),
        ("dropped_frames", "unknown"),
        ("no_log", "chain_gap"),
        ("not_recorded", "not_recorded"),
        ("arriving", "arriving"),
    ];
    for (reason, cause) in order {
        if let Some(w) = first(reason, cause) {
            return (w.reason, w.cause);
        }
    }
    ("no_log", "no_log")
}

/// `/cars/{car}/gaps`: unknown spans of `GAP_MS` or more, newest first, with how far the odometer moved across.
pub fn gaps(e: &Engine, car: CarId, period: &Period, paging: &Paging) -> QResult<Scoped<List<GapRow>>> {
    let c = car_of(e, car)?;
    let (a, b) = period.bounds()?;
    let drives = super::drives::rows(e, car, &Period::all(), Some(super::SourceFilter::Live))?;
    let mut items = Vec::new();
    let why = why_unknown(e, car, a, b)?;
    let charges: Vec<Charge> = all_rows(e.db(), car, a.saturating_sub(7 * 86_400_000), b, Some(Source::Live))?;
    for s in joined(all_rows::<StateRow>(e.db(), car, a, b, Some(Source::Live))?.into_iter().map(|r| r.span).collect())
    {
        if s.state != State::Unknown || s.end_ms - s.start_ms < GAP_MS || s.start_ms < a {
            continue;
        }
        let (gap_reason, cause) = classify(&why, s.start_ms, s.end_ms);
        let inside = if cause == "chain_gap" {
            charges
                .iter()
                .find(|c| c.start_ms <= s.start_ms && s.end_ms <= c.end_ms)
                .map(|c| serde_json::json!({ "charge": c.id.to_string() }))
        } else {
            None
        };
        let before = drives.iter().rev().find(|d| d.end_ms <= s.start_ms);
        let after = drives.iter().find(|d| d.start_ms >= s.end_ms);
        let jump = before
            .and_then(|d| Some((d.end_ms, d.end_odometer_km?)))
            .zip(after.and_then(|d| Some((d.start_ms, d.start_odometer_km?))))
            .and_then(|(p, q)| super::possible::driven(p.1, q.1, q.0.saturating_sub(p.0)));
        let places = e.places();
        let brief = |p: Option<&model::Position>| {
            p.and_then(|p| places.place_at(p.lat, p.lon))
                .map(|pl| super::PlaceBrief { id: super::place_ref(pl.id), name: pl.name.clone() })
        };
        items.push(GapRow {
            id: format!("gap:{}", s.start_ms),
            start_ms: s.start_ms,
            end_ms: Some(s.end_ms),
            duration_ms: s.end_ms - s.start_ms,
            odometer_jump_km: r(jump.filter(|j| *j > 0.05), 3),
            from_place: brief(before.and_then(|d| d.end.as_ref())),
            to_place: brief(after.and_then(|d| d.start.as_ref())),
            cause,
            gap_reason,
            from: super::Sources::family(model::Source::Live),
            inside,
        });
    }
    let sig = format!("gaps|{car}|{}", period.sig());
    Ok(scoped(&c, paginate(items, |g| (g.start_ms as f64, g.id.clone()), true, &sig, paging, false)?))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn seg(kind: &'static str, a: u64, b: u64) -> Segment {
        Segment {
            kind,
            start_ms: a,
            end_ms: b,
            reference: None,
            from: crate::query::Sources::family(model::Source::Live),
        }
    }

    #[test]
    fn short_segments_fold_into_their_neighbours() {
        let segs = vec![
            seg("asleep", 0, 100),
            seg("online", 100, 102),
            seg("asleep", 102, 200),
            seg("unknown", 200, 201),
            seg("online", 201, 300),
        ];
        let out = fold(segs, 10);
        let got: Vec<(&str, u64, u64)> = out.iter().map(|s| (s.kind, s.start_ms, s.end_ms)).collect();
        assert_eq!(got, vec![("asleep", 0, 201), ("online", 201, 300)]);
        // a short first one is taken by the one after it
        let out = fold(vec![seg("online", 0, 2), seg("asleep", 2, 100)], 10);
        assert_eq!(out.iter().map(|s| (s.kind, s.start_ms)).collect::<Vec<_>>(), vec![("asleep", 0)]);
    }

    #[test]
    fn kinds_let_spaces_and_empty_parts_be() {
        assert_eq!(parse_kinds(Some("drive, charge")).unwrap(), vec!["drive", "charge"]);
        assert_eq!(parse_kinds(Some(",drive,,drive,")).unwrap(), vec!["drive"]);
        assert_eq!(parse_kinds(Some(" , ")).unwrap(), KINDS.to_vec());
        assert_eq!(parse_kinds(None).unwrap(), KINDS.to_vec());
        assert_eq!(parse_kinds(Some("drive, walk")).unwrap_err().code(), "bad_input");
    }

    fn parked(a: u64, b: Option<u64>) -> Row {
        let hours = (b.unwrap_or(a) - a) / 1000;
        Row {
            id: format!("parked:{a}"),
            kind: "parked",
            start_ms: a,
            end_ms: b,
            start: None,
            end: None,
            odometer_km: None,
            distance_km: None,
            duration_ms: Some(b.map_or(0, |b| b - a)),
            soc_end_pct: None,
            soc_delta_pct: None,
            range_end_km: None,
            range_delta_km: None,
            energy_delta_kwh: None,
            energy_basis: None,
            outside_avg_c: None,
            cost: None,
            reference: None,
            parked_ms: Some(ParkedMs { asleep: hours * 1000, ..ParkedMs::default() }),
            awake_reasons: Vec::new(),
            gap_reason: None,
            from: crate::query::Sources::family(model::Source::Live),
            value_sources: Default::default(),
            flags: None,
            version: None,
            version_source: None,
            detected_by: None,
            changed_modules: None,
            ends: Ends::default(),
        }
    }

    #[test]
    fn a_test_inside_a_parked_row_leaves_the_time_before_and_after_it() {
        const H: u64 = 3_600_000;
        let mut rows = vec![parked(8 * H, Some(20 * H))];
        let end = |soc: f64| ParkedEnd { soc: Some(soc), range_km: None, cut: false };
        rows[0].ends = Ends { start: end(80.0), end: end(70.0) };
        cut_parked(&mut rows, 10 * H, 11 * H, 30 * H);
        rows.sort_by_key(|r| r.start_ms);
        // the stay's values stay at its own two ends: what the car had at the cuts is for the rows' samples to say
        assert_eq!(rows[0].ends, Ends { start: end(80.0), end: ParkedEnd::CUT });
        assert_eq!(rows[1].ends, Ends { start: ParkedEnd::CUT, end: end(70.0) });
        let asleep = |r: &Row| r.parked_ms.as_ref().unwrap().asleep;
        let got: Vec<(&str, u64, Option<u64>, u64, u64)> =
            rows.iter().map(|r| (r.id.as_str(), r.start_ms, r.end_ms, r.duration_ms.unwrap(), asleep(r))).collect();
        let (a, b) = (format!("parked:{}", 8 * H), format!("parked:{}", 11 * H));
        assert_eq!(
            got,
            vec![(a.as_str(), 8 * H, Some(10 * H), 2 * H, 2 * H), (b.as_str(), 11 * H, Some(20 * H), 9 * H, 9 * H)]
        );
        // one still open keeps its end open in the part after
        let mut rows = vec![parked(8 * H, None)];
        cut_parked(&mut rows, 10 * H, 11 * H, 30 * H);
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].end_ms, rows[1].start_ms, rows[1].end_ms), (Some(10 * H), 11 * H, None));
        // wholly inside, and only touching: as before
        let mut rows = vec![parked(10 * H, Some(11 * H)), parked(2 * H, Some(10 * H)), parked(11 * H, Some(12 * H))];
        cut_parked(&mut rows, 10 * H, 11 * H, 30 * H);
        assert_eq!(rows.iter().map(|r| r.start_ms).collect::<Vec<_>>(), vec![2 * H, 11 * H]);
    }

    /// The time after the newest data: arriving where logs came that are not worked on yet, no log elsewhere; a log
    /// that opened within a minute of the last data covers from it.
    #[test]
    fn the_tail_is_arriving_where_logs_came_and_no_log_elsewhere() {
        const M: u64 = 60_000;
        let t = 100 * M;
        assert_eq!(tail_unknowns(t, t + 30 * M, &[]), vec![(t, t + 30 * M, Some("no_log"))]);
        let pending = [(t + 30_000, t + 12 * M), (t + 20 * M, t + 21 * M)];
        assert_eq!(
            tail_unknowns(t, t + 30 * M, &pending),
            vec![
                (t, t + 12 * M, Some("arriving")),
                (t + 12 * M, t + 20 * M, Some("no_log")),
                (t + 20 * M, t + 21 * M, Some("arriving")),
                (t + 21 * M, t + 30 * M, Some("no_log")),
            ]
        );
        // (logs before the newest data, or after now, say nothing of the tail)
        assert_eq!(
            tail_unknowns(t, t + 5 * M, &[(0, t), (t + 9 * M, t + 10 * M)]),
            vec![(t, t + 5 * M, Some("no_log"))]
        );
    }
}
