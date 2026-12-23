//! Estimated charges: where the battery rose while the car stood still and no input logged a charge (a log that never
//! came, an import with a gap), a charge is worked out from the drive or charge before the rise and the one after it.
//!
//! Worked out when read and never stored: a real charge that turns up later takes its place by being there, and every
//! history already kept has them. Its start and end are the window the charge lies in, not the charge's own. Its energy
//! is what the range (or %) gained takes; its kind, its energy from the grid and its cost are what the car's measured
//! charges at that place had, and unknown with fewer than three of them. It has no curve, power, speed or efficiency, and
//! nothing learns from it.
//!
//! **Which rises count** ([`candidates`], [`Estimates::new`]): the row before and the one after are of one source and its
//! inputs; the rise is one no warming battery or rounded % makes; the range rose with the %; the odometer or the position
//! says the car stood still; no car charges faster; no stored charge, shown or not, nor one in a held lot, covers it;
//! what the charges beside it took is off it; neither row is still going, and no log, import or rebuild is about to
//! bring what is missing.
//!
//! **A cost typed on one** ([`Typed`]) is the one thing stored, by its window. It shows on the estimate that still has
//! most of that window's rise; once a real charge takes the window's place it is that charge's ([`hand_over`]). Where
//! real charges took only a part, it stays unused: they have their own costs.

use super::charge_mend::{self, median};
use super::charges::{self, ChargeView};
use super::drives::each;
use super::odometer;
use super::parked::{self, Busy, COLD_C, Sampler};
use super::system::Shown;
use super::{QResult, QueryError, SourceFilter, r};
use crate::records::{self, CostEntry, NS};
use crate::stayed::SAME_M;
use crate::{Engine, Result, costs};
use db::Db;
use model::{Car, CarId, Charge, ChargeKind, Drive, ImportSite, Input, Inputs, PlaceId, Position, Source};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

/// The least the battery rose (points).
const RISE: f64 = 6.0;
/// The least it rose where some of it may be no charge: in the cold (a battery that warms up gives back what it held
/// locked), with no temperature known, or where the two rows' % may be from two inputs.
const RISE_UNSURE: f64 = 12.0;
/// It is cold with less than this outside (°C), or a battery under [`COLD_C`].
const COLD_OUTSIDE_C: f64 = 0.0;
/// How far from a row's end its outside temperature is looked for in the samples.
const TEMP_NEAR_MS: u64 = 3_600_000;
/// How far the km gained per point may be off the range per point the car shows: more is a % of another kind.
const PER_POINT_OFF: f64 = 0.25;
/// The most the odometer moved while the car stood still (km): a rounded reading.
const STOOD_KM: f64 = 1.0;
/// A position's own odometer this close (km) to its row's says the fix is from there, not from before a garage.
const FRESH_KM: f64 = 0.3;
/// What a charge beside the window may have taken over what its own rise takes (kWh, and of its energy) before the rest
/// counts as the window's.
const BESIDE_KWH: f64 = 1.0;
const BESIDE_SHARE: f64 = 0.08;
/// The kWh a point takes are learnt from charges that gained this many points.
const LEARN_PCT: f64 = 20.0;
/// How many of the charges at the place, the nearest in time, say what one costs.
const NEAREST: usize = 5;
/// The kWh billed for a charge beside the window are the window's too from this many times its own energy on.
const BILLED_OVER: f64 = 1.3;
/// A real charge with this much of the window's rise takes the window's place, and an estimate with less of it no longer
/// shows the cost typed for the whole.
const TAKES_PLACE: f64 = 0.8;

const NOTE: &str = "Estimated from how far the battery rose while the car stood still: no input logged this charge.";

/// The id of the estimate whose window starts at `start_ms`: made as a logged row's, marked by a bit neither those nor
/// an import's ids have.
fn id_of(car: CarId, start_ms: u64) -> u64 {
    (1 << 61) | timeline::charge_id(car, start_ms)
}

/// Whether an id is an estimate's.
pub fn is_id(id: u64) -> bool {
    id >> 61 == 1
}

/// An estimated charge.
#[derive(Debug, Clone)]
pub(crate) struct NotLogged {
    /// The charge as a row, never stored: its start and end are the window's, `energy_used_kwh` is the energy from the
    /// grid as the charges at its place have it.
    pub charge: Charge,
    /// Typed on it, else worked out (`estimated`).
    pub cost: Option<CostEntry>,
    /// The records of the costs typed on it: the one shown, and any it hides.
    kept: Vec<Typed>,
}

impl NotLogged {
    /// The energy a cost per kWh is over.
    pub fn kwh(&self, grid: bool) -> Option<f64> {
        self.charge.energy_used_kwh.filter(|_| grid).or(self.charge.energy_added_kwh)
    }

    /// The energy from the grid: as billed, where that was typed with its cost.
    pub fn grid(&self) -> Option<f64> {
        let billed = self.cost.as_ref().and_then(|k| k.billed).map(|b| b.kwh);
        billed.or(self.charge.energy_used_kwh)
    }

    /// Whether its cost was typed on it.
    pub fn typed(&self) -> bool {
        self.cost.as_ref().is_some_and(|k| k.source == "manual")
    }

    /// The estimate as the lists and its page show it.
    pub fn view(&self, e: &Engine, c: &Car, x: &charges::Ctx) -> QResult<ChargeView> {
        let ch = &self.charge;
        let mut v = charges::view_with(c, ch, x, self.cost.as_ref());
        v.flags.not_logged = true;
        v.charging_ms = None;
        v.kind = ch.kind.map(super::now::kind_word);
        (v.kind_inferred, v.kind_note) = (false, None);
        v.energy_added_kwh = r(ch.energy_added_kwh, 3);
        v.energy_note = Some(NOTE.into());
        v.energy_grid_kwh = r(self.grid(), 3);
        let billed = self.cost.as_ref().is_some_and(|k| k.billed.is_some());
        v.energy_grid_source = self.grid().map(|_| if billed { "typed" } else { "estimated" });
        (v.losses_kwh, v.efficiency_pct, v.efficiency_basis, v.efficiency_note) = (None, None, None, None);
        (v.range_per_hour_km, v.power_avg_kw, v.power_avg_note) = (None, None, None);
        charges::name_unnamed(e, c, ch, x, &mut v)?;
        Ok(v)
    }
}

/// A row beside a window, as far as [`Busy`] does not tell.
struct Side {
    inputs: Inputs,
    outside_c: Option<f64>,
    battery_c: Option<f64>,
    /// Where the car was when the row began, and the address there.
    from: Option<Position>,
    from_address: Option<String>,
    /// The odometer the row says it began and ended at.
    km: (Option<f64>, Option<f64>),
}

fn side_of_drive(d: &Drive) -> (Busy, Side) {
    let side = Side {
        inputs: d.inputs,
        outside_c: d.outside_temp_avg_c.filter(|c| c.is_finite()),
        battery_c: None,
        from: d.start.clone(),
        from_address: d.start_address.clone(),
        km: (d.start_odometer_km, d.end_odometer_km),
    };
    (parked::of_drive(d, None), side)
}

fn side_of_charge(ch: &Charge) -> (Busy, Side) {
    // (a position from before the charge is no reading of it)
    let own = ch.position.as_ref().filter(|p| p.t_ms >= ch.start_ms).and_then(|p| p.odometer_km);
    let side = Side {
        inputs: ch.inputs,
        outside_c: ch.outside_temp_avg_c.filter(|c| c.is_finite()),
        battery_c: ch.battery_temp_avg_c.filter(|c| c.is_finite()),
        from: ch.position.clone(),
        from_address: ch.address.clone(),
        km: (own, own),
    };
    (parked::of_charge(ch, None), side)
}

/// Whether a position was read where its row says the car was.
fn fresh(p: Option<&Position>, row_km: Option<f64>) -> bool {
    p.and_then(|p| p.odometer_km).zip(row_km).is_some_and(|(a, b)| (a - b).abs() <= FRESH_KM)
}

/// The % the battery stood at when the window began and when it ended; one that is not known is worked out from the
/// range gained and the range a % is.
fn socs(p: &Busy, n: &Busy) -> Option<(f64, f64)> {
    let per = |km: Option<f64>, soc: Option<f64>| km.zip(soc).filter(|(km, soc)| *km > 0.0 && *soc > 0.0);
    let gained = || {
        let (km, soc) = per(n.range0, n.soc0).or_else(|| per(p.range1, p.soc1))?;
        Some((n.range0? - p.range1?) * soc / km)
    };
    let (a, b) = match (p.soc1, n.soc0) {
        (Some(a), Some(b)) => (a, b),
        (Some(a), None) => (a, a + gained()?),
        (None, Some(b)) => (b - gained()?, b),
        (None, None) => return None,
    };
    (a.is_finite() && b.is_finite()).then_some((a, b))
}

/// Whether the car's inputs that gave two live rows say the % alike: the same ones, or SMO among both (then `true`: the
/// % may still be another's).
fn inputs_match(a: Inputs, b: Inputs) -> Option<bool> {
    let smo = |i: Inputs| i.is_empty() || i.contains(Input::Smo);
    if a == b { Some(false) } else { (smo(a) && smo(b)).then_some(true) }
}

/// Whether it was warm by the samples beside the window's two ends; `false` where they do not tell.
fn warm_by_samples(e: &Engine, car: CarId, source: Source, ends: [u64; 2]) -> QResult<bool> {
    let mut near = Sampler::new(e, car, source, &["outside_temp_c"])?;
    let mut read = Vec::new();
    for t in ends {
        let row = near.at(t, t.saturating_sub(TEMP_NEAR_MS), t.saturating_add(TEMP_NEAR_MS))?;
        read.extend(row.first().copied().flatten());
    }
    Ok(!read.is_empty() && read.iter().all(|c| *c >= COLD_OUTSIDE_C))
}

/// How much two spans share (ms).
fn shared(a: (u64, u64), b: (u64, u64)) -> u64 {
    a.1.min(b.1).saturating_sub(a.0.max(b.0))
}

/// Whether the charge `ch` (its start and end) covers the window `w`: more than half of either lies in the other.
fn covers(ch: (u64, u64), w: (u64, u64)) -> bool {
    let both = shared(ch, w).saturating_mul(2);
    both > w.1 - w.0 || both > ch.1.saturating_sub(ch.0).max(1)
}

/// A window that counts by the car's rows alone, kept while those stay the same.
struct Found {
    /// The estimate without its cost.
    charge: Charge,
    /// The measured charges at its place nearest in time, the nearest first.
    like: Vec<u64>,
    /// The drives and the charges beside it.
    drives: Vec<u64>,
    charges: Vec<u64>,
    /// From the start of the row before it to the end of the one after.
    around: (u64, u64),
    /// The car's odometer at the window.
    odometer_km: Option<f64>,
}

impl Found {
    fn window(&self) -> (u64, u64) {
        (self.charge.start_ms, self.charge.end_ms)
    }
}

/// The windows that count as far as the car's rows tell, oldest first.
fn candidates(e: &Engine, car: CarId, source: Option<SourceFilter>, shown: &Shown) -> QResult<Vec<Found>> {
    let mut rows = Vec::new();
    let mut drives = odometer::Drives::default();
    each::<Drive>(e, car, 0, u64::MAX, source, shown, false, |d| {
        drives.push(&d);
        rows.push(side_of_drive(&d));
        Ok(true)
    })?;
    let mut all: Vec<Charge> = Vec::new();
    each::<Charge>(e, car, 0, u64::MAX, source, shown, false, |ch| {
        rows.push(side_of_charge(&ch));
        all.push(ch);
        Ok(true)
    })?;
    rows.sort_by_key(|(b, _)| (b.start, b.end));
    let (busy, sides): (Vec<Busy>, Vec<Side>) = rows.into_iter().unzip();
    // the rises, each from the row that reaches furthest so far to the next one
    let mut rises: Vec<(usize, usize, (f64, f64))> = Vec::new();
    let mut before = 0;
    for next in 1..busy.len() {
        let (p, n) = (&busy[before], &busy[next]);
        if n.start > p.end
            && p.source == n.source
            && let Some((a, b)) = socs(p, n)
            && b - a >= RISE
        {
            rises.push((before, next, (a, b)));
        }
        if n.end >= p.end {
            before = next;
        }
    }
    if rises.is_empty() {
        return Ok(Vec::new());
    }
    let odo = drives.series();
    let moved = parked::moved_km(&odo, &busy, None, None);
    let per_km = charge_mend::per_km(e, car)?;
    let per_point = per_point(&all);
    let took = |km: Option<f64>, points: Option<f64>| {
        let by_range = km.zip(per_km).map(|(km, k)| km * k);
        by_range.or_else(|| points.zip(per_point).map(|(up, k)| up * k))
    };
    let places = e.places();
    let mut out = Vec::new();
    for (i, j, (from, to)) in rises {
        let ((p, n), (ps, ns)) = ((&busy[i], &busy[j]), (&sides[i], &sides[j]));
        let (rise, w) = (to - from, (p.end, n.start));
        let Some(mixed) = inputs_match(ps.inputs, ns.inputs) else { continue };
        let gained = n.range0.zip(p.range1).map(|(b, a)| b - a);
        // (a % of the whole pack and one of what is usable differ, and no range is gained between them)
        if let Some((km, range)) = gained.zip(n.range0)
            && !(km > 0.0 && ((km / rise) / (range / to) - 1.0).abs() <= PER_POINT_OFF)
        {
            continue;
        }
        let (a, b) = (p.at.as_ref(), ns.from.as_ref());
        let apart = a.zip(b).map(|(a, b)| places::distance_m(a.lat, a.lon, b.lat, b.lon) > SAME_M);
        let read_there = (fresh(a, ps.km.1), fresh(b, ns.km.0));
        let stood = match moved[j - 1] {
            Some(km) => km <= STOOD_KM && !(read_there == (true, true) && apart == Some(true)),
            None => apart == Some(false),
        };
        if !stood {
            continue;
        }
        if rise < RISE_UNSURE {
            let outside = [ps.outside_c, ns.outside_c];
            let battery = [ps.battery_c, ns.battery_c];
            let cold =
                outside.iter().flatten().any(|c| *c < COLD_OUTSIDE_C) || battery.iter().flatten().any(|c| *c < COLD_C);
            let known = outside.iter().chain(&battery).any(Option::is_some);
            if mixed || cold || !known && !warm_by_samples(e, car, p.source, [w.0, w.1])? {
                continue;
            }
        }
        // what it took, less what the charges beside it hold of it already
        let mut energy = took(gained, Some(rise));
        let beside: Vec<u64> = [p, n].iter().filter_map(|b| b.charge).collect();
        if let Some(whole) = energy {
            let mut left = whole;
            for ch in all.iter().filter(|ch| beside.contains(&ch.id)) {
                let km = ch.end_range_km.zip(ch.start_range_km).map(|(b, a)| b - a);
                let points = ch.end_soc.zip(ch.start_soc).map(|(b, a)| b - a);
                let added = charges::energy_added_of(&charge_mend::mended(e, car, ch)?.0).0;
                if let Some((added, own)) = added.zip(took(km, points)) {
                    left -= (added - own.max(0.0) - BESIDE_KWH.max(added * BESIDE_SHARE)).max(0.0);
                }
            }
            if left < whole / 2.0 {
                continue;
            }
            energy = Some(left);
        }
        let least = energy.unwrap_or(rise * charge_mend::PER_PCT.start());
        if least / ((w.1 - w.0) as f64 / 3_600_000.0) > charges::POWER_PHYSICAL_KW {
            continue;
        }
        let mut covered = false;
        super::reports::overlapping::<Charge>(e, car, w.0, w.1, None, false, |ch| {
            covered = covers((ch.start_ms, ch.end_ms), w);
            Ok(!covered)
        })?;
        if covered {
            continue;
        }
        let (position, address) = match (a, b) {
            (Some(_), Some(at)) if !read_there.0 => (Some(at), &ns.from_address),
            (Some(at), _) => (Some(at), &p.address),
            (None, at) => (at, &ns.from_address),
        };
        let place = position.and_then(|at| places.place_at(at.lat, at.lon)).map(|x| x.id);
        let like = like_at(&all, &places, position, place, w.0);
        let of = |ch: &&Charge| charge_mend::measured_efficiency(e, car, ch).map(|x| x.map(|x| x.1));
        let efficiencies: Vec<Option<f64>> = like.iter().map(of).collect::<QResult<_>>()?;
        let efficiency = median(efficiencies.into_iter().flatten().collect());
        let charge = Charge {
            id: id_of(car, w.0),
            car,
            start_ms: w.0,
            end_ms: w.1,
            position: position.cloned(),
            place,
            address: address.clone(),
            kind: kind_like(&like, &places),
            charger_phases_max: None,
            charger_voltage_max_v: None,
            energy_added_kwh: r(energy, 3),
            energy_used_kwh: r(energy.zip(efficiency).map(|(kwh, x)| kwh / x), 3),
            energy_spans: None,
            start_soc: Some(from),
            end_soc: Some(to),
            start_range_km: p.range1,
            end_range_km: n.range0,
            power_max_kw: None,
            outside_temp_avg_c: None,
            battery_temp_avg_c: None,
            cost: None,
            source: p.source,
            inputs: ps.inputs.union(ns.inputs),
            rules_version: 0,
        };
        out.push(Found {
            charge,
            like: like.iter().take(NEAREST).map(|ch| ch.id).collect(),
            drives: [p, n].iter().filter_map(|b| b.drive).collect(),
            charges: beside,
            around: (p.start, n.end),
            odometer_km: odo.at(w.0),
        });
    }
    Ok(out)
}

/// The kWh a point of the battery takes: the middle of the measured charges that gained enough of them.
fn per_point(all: &[Charge]) -> Option<f64> {
    let of = |ch: &Charge| {
        let up = ch.end_soc? - ch.start_soc?;
        (up >= LEARN_PCT).then_some(charges::energy_added_of(ch).0? / up)
    };
    let measured = all.iter().filter(|ch| charge_mend::measured(ch));
    median(measured.filter_map(of).filter(|k| charge_mend::PER_PCT.contains(k)).collect())
}

/// The car's measured charges at the saved place of a window, else within [`SAME_M`] of it, the nearest in time first;
/// none where there are too few to go by.
fn like_at<'a>(
    all: &'a [Charge],
    places: &crate::placing::Places,
    at: Option<&Position>,
    place: Option<PlaceId>,
    t: u64,
) -> Vec<&'a Charge> {
    let Some(at) = at else { return Vec::new() };
    let here = |ch: &&Charge| {
        ch.position.as_ref().is_some_and(|p| match place {
            Some(id) => places.place_at(p.lat, p.lon).is_some_and(|x| x.id == id),
            None => places::distance_m(p.lat, p.lon, at.lat, at.lon) <= SAME_M,
        })
    };
    let mut like: Vec<&Charge> = all.iter().filter(|ch| charge_mend::measured(ch)).filter(here).collect();
    if like.len() < charge_mend::LEARN_FROM {
        return Vec::new();
    }
    like.sort_by_key(|ch| ch.start_ms.abs_diff(t));
    like
}

/// The kind all of `like` had.
fn kind_like(like: &[&Charge], places: &crate::placing::Places) -> Option<ChargeKind> {
    let mut kinds = like.iter().map(|ch| charges::kind_of(ch, places).kind);
    let first = kinds.next()??;
    kinds.all(|k| k == Some(first)).then_some(first)
}

/// What may still bring the charge a window lacks.
struct Arriving {
    /// The logs that came and are not worked on yet, or wait for a sidecar.
    logs: Vec<(u64, u64)>,
    /// The period being built again.
    rebuild: Option<(u64, u64)>,
    /// TeslaFi's rows are being read again.
    teslafi: bool,
}

impl Arriving {
    fn new(e: &Engine, car: CarId) -> QResult<Arriving> {
        let mut logs = super::timeline::pending_spans(e, car)?;
        logs.extend(super::timeline::waiting_spans(e, car)?);
        let rebuild = records::rebuild_mark(e.db(), car)?.map(|m| (m.from_ms, m.to_ms));
        Ok(Arriving { logs, rebuild, teslafi: crate::importer::reading_again(e.db(), car)? })
    }

    /// Whether it may be in the window `w`, between two rows of `source` that cover `around`.
    fn over(&self, source: Source, w: (u64, u64), around: (u64, u64)) -> bool {
        self.logs.iter().any(|l| l.0 < w.1 && l.1 > w.0)
            || self.rebuild.is_some_and(|m| m.0 <= around.1 && m.1 >= around.0)
            || self.teslafi && source == Source::Teslafi
    }
}

/// Whether a held lot has a charge of this car over the window: one taken off the car, or of no known car whose
/// odometer was where this one's was.
fn held_over(held: &[crate::rehome::HeldCharges], car: CarId, f: &Found) -> bool {
    held.iter().any(|h| {
        let its = match h.from_car {
            Some(c) => c == car,
            None => h.odo_km.zip(f.odometer_km).is_some_and(|((a, b), km)| (a..=b).contains(&km)),
        };
        its && h.spans.iter().any(|&s| covers(s, f.window()))
    })
}

/// A car's estimates as `source` shows its rows, made once for an answer: a charge at a place many of them share is
/// priced once.
pub(crate) struct Estimates<'a> {
    e: &'a Engine,
    c: &'a Car,
    found: Arc<Vec<Found>>,
    /// Those that count now (their places in `found`), and the costs typed on each.
    standing: Vec<(usize, Vec<Typed>)>,
    /// What a charge cost per kWh added, and in what currency.
    rates: RefCell<HashMap<u64, Option<(f64, String)>>>,
}

impl<'a> Estimates<'a> {
    pub fn new(e: &'a Engine, c: &'a Car, source: Option<SourceFilter>, shown: &Shown) -> QResult<Estimates<'a>> {
        let car = c.id;
        let key = crate::memo::key(&(format!("{source:?}"), shown.key()));
        let found = e.memo(car, "not-logged", crate::memo::On::Rows, key, || candidates(e, car, source, shown))?;
        let mut out = Estimates { e, c, found, standing: Vec::new(), rates: RefCell::default() };
        if out.found.is_empty() {
            return Ok(out);
        }
        let live = (super::drives::ctx(e, c)?.live, charges::ctx(e, c)?.live);
        let held = crate::rehome::held_charge_spans(e)?;
        let arriving = Arriving::new(e, car)?;
        let counts = |f: &Found| {
            let going =
                live.0.is_some_and(|id| f.drives.contains(&id)) || live.1.is_some_and(|id| f.charges.contains(&id));
            !going && !held_over(&held, car, f) && !arriving.over(f.charge.source, f.window(), f.around)
        };
        out.standing = (0..out.found.len()).filter(|&i| counts(&out.found[i])).map(|i| (i, Vec::new())).collect();
        if out.standing.is_empty() {
            return Ok(out);
        }
        for t in all_typed(e.db(), car)? {
            let shares = |i: usize| {
                let f = &out.found[i];
                let its = f.charge.source == t.source && t.mostly_in(&f.charge);
                if its { shared(f.window(), (t.from_ms, t.to_ms)) } else { 0 }
            };
            let most = out.standing.iter().enumerate().map(|(k, s)| (shares(s.0), k)).max();
            if let Some((_, k)) = most.filter(|m| m.0 > 0) {
                out.standing[k].1.push(t);
            }
        }
        Ok(out)
    }

    /// Those whose window starts in `[a, b)`, oldest first.
    pub fn between(&self, a: u64, b: u64) -> QResult<Vec<NotLogged>> {
        let here = self.standing.iter().filter(|s| (a..b).contains(&self.found[s.0].charge.start_ms));
        here.map(|(i, kept)| self.worked(&self.found[*i], kept)).collect()
    }

    pub fn find(&self, id: u64) -> QResult<Option<NotLogged>> {
        let it = self.standing.iter().find(|s| self.found[s.0].charge.id == id);
        it.map(|(i, kept)| self.worked(&self.found[*i], kept)).transpose()
    }

    /// Every one's window and id, oldest first.
    pub fn windows(&self) -> impl Iterator<Item = (u64, u64, u64)> {
        let all = self.standing.iter().map(|s| &self.found[s.0].charge);
        all.map(|ch| (ch.start_ms, ch.end_ms, ch.id))
    }

    /// The first that meets `[a, b)`.
    pub fn meeting(&self, a: u64, b: u64) -> Option<u64> {
        self.windows().find(|w| w.0 < b && w.1 > a).map(|w| w.2)
    }

    fn worked(&self, f: &Found, kept: &[Typed]) -> QResult<NotLogged> {
        let mut n = NotLogged { charge: f.charge.clone(), cost: None, kept: kept.to_vec() };
        // (of several, the one typed for the most of it, then the newest)
        let typed = kept.iter().max_by(|a, b| a.rise().total_cmp(&b.rise()).then(a.cost.at_ms.cmp(&b.cost.at_ms)));
        let billed = self.billed_beside(f)?;
        if billed {
            n.charge.energy_used_kwh = None;
        }
        n.cost = match typed {
            Some(t) => Some(costs::typed_now(t.cost.clone(), &n.charge, |grid| n.kwh(grid))),
            None if billed => None,
            None => self.cost_like(f)?,
        };
        Ok(n)
    }

    /// Whether a charge beside the window was billed for what the window took too: a Supercharger session of it reaches
    /// into the window, or the kWh billed for it are far more than went in.
    fn billed_beside(&self, f: &Found) -> QResult<bool> {
        for &id in &f.charges {
            let sessions = self.e.invoice_sessions_of(self.c.id, id)?;
            if sessions.iter().any(|s| shared((s.start_ms, s.end_ms), f.window()) > crate::invoices::TIME_SLACK_MS) {
                return Ok(true);
            }
            let Some(ch) = self.row(id)? else { continue };
            let billed = charges::cost_of(self.e, self.c, &ch)?.and_then(|k| k.billed).map(|b| b.kwh);
            if billed.zip(charges::energy_into_pack(self.e, &ch)).is_some_and(|(b, own)| b > own * BILLED_OVER) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The cost at the middle of what the nearest charges at the place cost per kWh added; none where they are in two
    /// currencies.
    fn cost_like(&self, f: &Found) -> QResult<Option<CostEntry>> {
        let Some(kwh) = f.charge.energy_added_kwh else { return Ok(None) };
        let mut rates = Vec::new();
        for &id in &f.like {
            rates.extend(self.rate_of(id)?);
        }
        let Some(currency) = rates.first().map(|x| x.1.clone()) else { return Ok(None) };
        if rates.iter().any(|x| x.1 != currency) {
            return Ok(None);
        }
        let rate = median(rates.into_iter().map(|x| x.0).collect());
        Ok(rate.map(|rate| CostEntry {
            amount: costs::round2(rate * kwh),
            currency,
            source: "estimated".into(),
            mode: None,
            entered: None,
            energy_basis: Some("pack".into()),
            place: None,
            parts: Vec::new(),
            session_fee: None,
            gap_ms: 0,
            at_ms: 0,
            cycle: None,
            of: None,
            billed: None,
            stood: None,
        }))
    }

    fn rate_of(&self, id: u64) -> QResult<Option<(f64, String)>> {
        if let Some(known) = self.rates.borrow().get(&id) {
            return Ok(known.clone());
        }
        let rate = match self.row(id)? {
            Some(ch) => {
                let added = charges::energy_into_pack(self.e, &ch).filter(|k| *k > 0.0);
                charges::cost_of(self.e, self.c, &ch)?.zip(added).map(|(k, kwh)| (k.amount / kwh, k.currency))
            }
            None => None,
        };
        self.rates.borrow_mut().insert(id, rate.clone());
        Ok(rate)
    }

    fn row(&self, id: u64) -> QResult<Option<Charge>> {
        Ok(self.e.db().get::<Charge>(self.c.id, id)?.map(|ch| self.e.row_read(ch)))
    }
}

/// The estimate with this id, as the lists show it by default, else as one of the `source=` lists does.
pub(crate) fn by_id(e: &Engine, c: &Car, id: u64) -> QResult<NotLogged> {
    use SourceFilter::{Import, Smo, TeslaApi, TeslafiApi, TeslamateLocal};
    let none = QueryError::NotFound("no_such_charge");
    if !is_id(id) {
        return Err(none);
    }
    let sites = [Import(None), Import(Some(ImportSite::Teslamate)), Import(Some(ImportSite::Teslafi))];
    let asked = [Smo, TeslaApi, TeslafiApi, TeslamateLocal].into_iter().chain(sites);
    for source in std::iter::once(None).chain(asked.map(Some)) {
        let shown = Shown::new(e, c.id, source)?;
        if let Some(n) = Estimates::new(e, c, source, &shown)?.find(id)? {
            return Ok(n);
        }
    }
    Err(none)
}

/// A cost typed on an estimate, kept by its window: the estimate itself is not stored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Typed {
    pub from_ms: u64,
    pub to_ms: u64,
    pub source: Source,
    /// The % the battery rose from and to.
    pub soc: (f64, f64),
    pub cost: CostEntry,
}

impl Typed {
    fn rise(&self) -> f64 {
        self.soc.1 - self.soc.0
    }

    /// Whether a charge or an estimate has most of the window's rise.
    fn mostly_in(&self, ch: &Charge) -> bool {
        let Some((a, b)) = ch.start_soc.zip(ch.end_soc) else { return false };
        let both = b.min(self.soc.1) - a.max(self.soc.0);
        shared((ch.start_ms, ch.end_ms), (self.from_ms, self.to_ms)) > 0 && both >= self.rise() * TAKES_PLACE
    }

    /// Whether a real charge is the one that was missing: it has most of the window's rise, and little beside it.
    fn taken_by(&self, ch: &Charge) -> bool {
        let up = ch.end_soc.zip(ch.start_soc).map(|(b, a)| b - a);
        self.mostly_in(ch) && up.is_some_and(|up| self.rise() >= up * TAKES_PLACE)
    }
}

/// Changes of a car's typed costs are made one at a time: the record is read, changed and written whole.
static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn key(car: CarId) -> String {
    format!("car/{car}/not-logged-costs")
}

fn all_typed(db: &Db, car: CarId) -> Result<Vec<Typed>> {
    Ok(records::get(db, NS, &key(car))?.unwrap_or_default())
}

/// Changes a car's typed costs in one write (nothing is written when `f` leaves them as they are).
fn change(db: &Db, car: CarId, f: impl FnOnce(&mut Vec<Typed>)) -> Result<()> {
    let _one = crate::lock(&WRITING);
    let before = all_typed(db, car)?;
    let mut now = before.clone();
    f(&mut now);
    if now == before {
        return Ok(());
    }
    if now.is_empty() {
        db.kv().delete(NS, &key(car))?;
        return Ok(());
    }
    now.sort_by_key(|t| (t.from_ms, t.to_ms));
    records::put(db, NS, &key(car), &now)
}

/// The costs typed on estimates of `source` whose window lies in one of `spans` (inclusive).
pub(crate) fn typed_in(db: &Db, car: CarId, source: Source, spans: &[(u64, u64)]) -> Result<Vec<Typed>> {
    let mut all = all_typed(db, car)?;
    all.retain(|t| t.source == source && spans.iter().any(|&(a, z)| a <= t.from_ms && t.to_ms <= z));
    Ok(all)
}

pub(crate) fn take_typed(db: &Db, car: CarId, typed: &[Typed]) -> Result<()> {
    if typed.is_empty() {
        return Ok(());
    }
    change(db, car, |v| v.retain(|t| !typed.contains(t)))
}

pub(crate) fn add_typed(db: &Db, car: CarId, typed: &[Typed]) -> Result<()> {
    if typed.is_empty() {
        return Ok(());
    }
    change(db, car, |v| {
        for t in typed {
            if !v.contains(t) {
                v.push(t.clone());
            }
        }
    })
}

/// Puts the costs of windows whose rows were dated again at their new times: the same again when done twice.
pub(crate) fn redate_typed(db: &Db, car: CarId, typed: &[Typed], f: impl Fn(u64) -> u64) -> Result<()> {
    let dated: Vec<Typed> = typed
        .iter()
        .map(|t| Typed { from_ms: f(t.from_ms), to_ms: f(t.to_ms).max(f(t.from_ms)), ..t.clone() })
        .collect();
    change(db, car, |v| {
        v.retain(|t| !typed.contains(t) && !dated.contains(t));
        v.extend(dated);
    })
}

/// Keeps a cost typed on an estimate, in place of one typed on it before; one typed on another estimate stays.
pub(crate) fn put_typed(db: &Db, car: CarId, n: &NotLogged, cost: CostEntry) -> Result<()> {
    let ch = &n.charge;
    let soc = (ch.start_soc.unwrap_or(0.0), ch.end_soc.unwrap_or(0.0));
    change(db, car, |v| {
        // (one of the same window may have been typed since the estimate was read)
        let same = |t: &Typed| (t.from_ms, t.to_ms, t.source) == (ch.start_ms, ch.end_ms, ch.source);
        v.retain(|t| !n.kept.contains(t) && !same(t));
        v.push(Typed { from_ms: ch.start_ms, to_ms: ch.end_ms, source: ch.source, soc, cost });
    })
}

/// Takes the cost typed on an estimate off; one typed on another estimate stays.
pub(crate) fn clear_typed(db: &Db, car: CarId, n: &NotLogged) -> Result<()> {
    take_typed(db, car, &n.kept)
}

/// The owner took the typed cost of a real charge off: one typed on the estimate it took the place of goes too, never
/// to come back on it.
pub(crate) fn forget_typed(db: &Db, car: CarId, ch: &Charge) -> Result<()> {
    change(db, car, |v| v.retain(|t| !t.taken_by(ch)))
}

/// The windows with a typed cost that meet `[a, b)`: what was written there may be the charge that was missing.
pub(crate) fn typed_windows(db: &Db, car: CarId, a: u64, b: u64) -> Result<Vec<(u64, u64)>> {
    let all = all_typed(db, car)?.into_iter().map(|t| (t.from_ms, t.to_ms));
    Ok(all.filter(|w| w.0 < b && w.1 > a).collect())
}

/// Whether the car has a cost typed on an estimate.
pub(crate) fn any_typed(db: &Db, car: CarId) -> Result<bool> {
    Ok(!all_typed(db, car)?.is_empty())
}

/// Gives each cost typed on an estimate to the real charge that took the window's place, where one shown charge did and
/// has no typed cost of its own: unchanged, once, and the record goes. Any other stays, and a real charge keeps its own
/// cost. Answers the times of the charges that got one. The caller holds the car.
pub(crate) fn hand_over(e: &Engine, car: CarId) -> QResult<Vec<(u64, u64)>> {
    let db = e.db();
    let (mut given, mut unused) = (Vec::new(), 0);
    let (arriving, shown) = (Arriving::new(e, car)?, Shown::new(e, car, None)?);
    for t in all_typed(db, car)? {
        let w = (t.from_ms, t.to_ms);
        if arriving.over(t.source, w, w) {
            continue;
        }
        let mut here: Vec<Charge> = Vec::new();
        super::reports::overlapping::<Charge>(e, car, w.0, w.1, None, false, |ch| {
            if shared((ch.start_ms, ch.end_ms), w) > 0 && shown.keep(ch.source, ch.inputs, ch.start_ms) {
                here.push(e.row_read(ch));
            }
            Ok(true)
        })?;
        if here.is_empty() {
            continue;
        }
        let taken: Vec<&Charge> = here.iter().filter(|ch| t.taken_by(ch)).collect();
        let &[ch] = &taken[..] else {
            unused += 1;
            continue;
        };
        if !super::places::ended(e, ch, crate::now_ms()) {
            continue;
        }
        let kept = records::cost(db, car, ch.id, ch.start_ms)?;
        // (its own already: a server stopped between the two writes)
        if kept.as_ref() != Some(&t.cost) {
            if kept.as_ref().is_some_and(|k| k.source == "manual") {
                unused += 1;
                continue;
            }
            if kept.is_some() {
                costs::put_replaced(e, car, ch.id, kept.as_ref())?;
            }
            records::put_cost(db, car, ch.id, ch.start_ms, Some(t.cost.clone()))?;
        }
        take_typed(db, car, std::slice::from_ref(&t))?;
        given.push((ch.start_ms, ch.end_ms.max(ch.start_ms + 1)));
    }
    if unused > 0 {
        tracing::info!("car {car}: {unused} cost(s) typed on estimated charges stay unused: real charges are there");
    }
    Ok(given)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_estimates_id_is_no_rows() {
        let start = 1_767_225_600_000;
        let id = id_of(7, start);
        assert!(is_id(id));
        assert!(!is_id(timeline::charge_id(7, start)));
        assert!(!is_id(crate::importer::imported_id_of(Source::Teslafi, 7, 1_767_225_600)));
        assert!(!is_id(crate::importer::imported_id_of(Source::Teslamate, 7, 12)));
    }

    #[test]
    fn a_charge_covers_a_window_by_half_of_either() {
        let w = (100, 200);
        assert!(covers((90, 151), w), "over half of the window");
        assert!(!covers((40, 150), w), "half of it, and under half of its own time");
        assert!(covers((110, 120), w), "a short one inside");
        assert!(!covers((0, 101), w), "one that runs a little over");
        assert!(!covers((200, 300), w));
    }

    #[test]
    fn inputs_are_alike_with_smo_in_both() {
        let (smo, api) = (Inputs::from(Input::Smo), Inputs::from(Input::TeslaApi));
        assert_eq!(inputs_match(smo, smo), Some(false));
        assert_eq!(inputs_match(Inputs::NONE, smo), Some(true));
        assert_eq!(inputs_match(smo.union(api), smo), Some(true));
        assert_eq!(inputs_match(api, smo), None);
        assert_eq!(inputs_match(api, api), Some(false));
    }
}
