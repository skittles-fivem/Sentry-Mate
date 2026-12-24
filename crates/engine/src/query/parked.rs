//! `/cars/{car}/parked`: stays parked off a charger (vampire drain), newest first, clipped to the period.
//!
//! A spell runs from the end of a drive or charge to the start of the next one, wherever that lies (after the
//! period too). Only a spell that no drive or charge follows at all is still going (`end_ms` null, it ends now), and
//! none starts after a drive or charge still going. Its energy is the pack's own lifetime discharge counter across
//! it where the car sends one (`counter`), else the pack's energy remaining (`bms_energy`), else the rated range lost
//! at the car's consumption (`range`, imported history). The values at a spell's ends come from the drive or charge
//! either side, or at a clipped edge from the sample nearest to it; only the days that hold those samples are read
//! (each once), and the page's spells alone are read whole (for their temperatures and awake power). What is read
//! is kept in memory with a stamp of the days it came from ([`Kept`]), so a day is read again only once its data
//! changed. `/statistics` takes the spells without reading any whole ([`spells`]), and shares each out over the periods
//! it lies in ([`shared_out`]). The summary counts the time of the spells whose energy is known. Their energy is
//! measured from end to end, so unknown time between the two counts; the silent time after the car's newest data does
//! not, as nothing was measured in it. The last spell of a car an import alone knows ends with the imported history, and
//! a sold car's with the day it was sold ([`super::timeline::history_end`]). A spell over which the odometer moved
//! ([`moved`]) holds driving with no log: what it lost is not known, so it has no energy, range lost or power, and the
//! summary leaves it out as it does every spell whose energy is not known. One over which the battery rose ([`rose`])
//! took energy in that nothing logged: what the car had at its two ends tells nothing of what it lost, only the discharge
//! counter does.

use super::odometer::{self, Odometer};
use super::system::Shown;
use super::workers::Ended;
use super::{Paging, Period, PlaceBrief, QResult, Scoped, car_of, paginate, place_ref, r, scoped};
use crate::Engine;
use crate::placing::{Places, PriceSource};
use model::{Car, CarId, Charge, Drive, Sample, Source};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

const DAY: u64 = 86_400_000;
/// How many days with samples the nearest reading to an edge is looked for in, each way.
const NEAR_DAYS: usize = 3;
/// Days of sample columns a [`Sampler`] keeps.
const KEEP_DAYS: usize = 4;
/// How far outside a row the sample nearest to its edge may be (the drive or charge beside it).
pub(crate) const EDGE_MS: u64 = DAY;
/// A battery colder than this at its coldest makes the spell `cold` (the pack locks part of its energy).
pub const COLD_C: f64 = 2.0;
/// The odometer moved more than this over a spell: the car drove with no log of it. Less is rounding, or a move about
/// the driveway.
const MOVED_KM: f64 = 2.0;
/// The battery % (points), or with no % known the rated range (km), rose this much over a stay: it took energy in with
/// no log of it. Less is rounding or a battery that warmed up.
const ROSE_PCT: f64 = 6.0;
const ROSE_KM: f64 = 25.0;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Spell {
    pub id: String,
    pub car: super::CarRef,
    pub start_ms: u64,
    /// Null while the spell goes on.
    pub end_ms: Option<u64>,
    pub duration_ms: u64,
    /// How long the power and the range per hour were measured over, where that is not the whole length: a spell still
    /// going, up to the car's newest data.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub measured_ms: Option<u64>,
    pub clipped: bool,
    pub asleep_ms: u64,
    pub awake_ms: u64,
    pub awake_vehicle_bus_only_ms: u64,
    pub unknown_ms: u64,
    pub soc_start_pct: Option<f64>,
    pub soc_end_pct: Option<f64>,
    pub range_start_km: Option<f64>,
    pub range_end_km: Option<f64>,
    pub range_lost_km: Option<f64>,
    pub range_lost_per_hour_km: Option<f64>,
    pub energy_kwh: Option<f64>,
    /// `counter`, `bms_energy` or `range`.
    pub energy_method: &'static str,
    /// The car drove during it with no log of it (the odometer moved): how much it lost while parked is not known.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub moved_unlogged: bool,
    pub avg_power_w: Option<f64>,
    pub awake_avg_power_w: Option<f64>,
    pub battery_min_c: Option<f64>,
    pub outside_avg_c: Option<f64>,
    pub cold: Option<bool>,
    pub place: Option<PlaceBrief>,
    pub address: Option<String>,
    pub awake_reasons: Vec<&'static str>,
    #[serde(flatten)]
    pub from: super::Sources,
}

/// What the known energy lost while parked costs at home, an estimate.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Cost {
    pub amount: f64,
    pub currency: String,
    /// `home price per kWh`.
    pub basis: &'static str,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Summary {
    pub spells: usize,
    pub energy_kwh: Option<f64>,
    /// How long the energy was measured over; null, as the energy, with spells none of whose energy is known.
    pub hours: Option<f64>,
    pub kwh_per_day: Option<f64>,
    pub cost: Option<Cost>,
    /// Why there is no cost: `energy_unknown`, `no_home_place`, `no_home_price` or `several_currencies`; null with one.
    pub cost_missing: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Parked {
    pub items: Vec<Spell>,
    pub summary: Summary,
    pub next: Option<String>,
}

/// A drive or charge: what ends one spell and starts the next.
#[derive(Debug, Clone)]
pub(crate) struct Busy {
    pub start: u64,
    pub end: u64,
    pub soc0: Option<f64>,
    pub soc1: Option<f64>,
    pub range0: Option<f64>,
    pub range1: Option<f64>,
    pub at: Option<model::Position>,
    pub address: Option<String>,
    /// The charge's id (none for a drive): a Supercharger's invoice may name where it was.
    pub charge: Option<u64>,
    /// The drive's id (none for a charge): its odometer is the one of the car's clean series.
    pub drive: Option<u64>,
    /// The odometer a charge was read at.
    pub odometer_km: Option<f64>,
    pub source: Source,
    /// Still going (the car's current drive or charge).
    pub live: bool,
}

fn of_drive(d: &Drive, live: Option<u64>) -> Busy {
    Busy {
        start: d.start_ms,
        end: d.end_ms,
        soc0: d.start_soc,
        soc1: d.end_soc,
        range0: d.start_range_km,
        range1: d.end_range_km,
        at: d.end.clone(),
        address: d.end_address.clone(),
        charge: None,
        drive: Some(d.id),
        odometer_km: None,
        source: d.source,
        live: live == Some(d.id),
    }
}

fn of_charge(ch: &Charge, live: Option<u64>) -> Busy {
    Busy {
        start: ch.start_ms,
        end: ch.end_ms,
        soc0: ch.start_soc,
        soc1: ch.end_soc,
        range0: ch.start_range_km,
        range1: ch.end_range_km,
        at: ch.position.clone(),
        address: ch.address.clone(),
        charge: Some(ch.id),
        drive: None,
        odometer_km: ch.position.as_ref().and_then(|p| p.odometer_km),
        source: ch.source,
        live: live == Some(ch.id),
    }
}

/// For each of `busy`, whether the car drove with no log of it between that drive or charge and the one after it (`next`
/// after the last): the odometer moved more than [`MOVED_KM`] between two readings of it. A charge with no odometer
/// that can be true lies somewhere in between, so all the stays between the two readings count as moved. After the
/// last one of all, `now` is the odometer of the car's newest values and when it was read. Where a drive says nothing of
/// its odometer, nothing is known to have moved.
fn moved(odo: &Odometer, busy: &[Busy], next: Option<&Busy>, now: Option<(u64, f64)>) -> Vec<bool> {
    let mut out = vec![false; busy.len()];
    let all: Vec<&Busy> = busy.iter().chain(next).collect();
    let (Some(first), Some(end)) = (all.first(), all.last()) else { return out };
    // the last reading: after which of `all` the car stood at it, and its km (a charge first: the drive before it)
    let mut last: Option<(usize, f64)> = odo.drives_beside(first.start).0.map(|km| (0, km));
    for (j, b) in all.iter().enumerate() {
        let (came, left) = match b.drive {
            Some(id) => odo.ends_of(b.start, id),
            None => {
                let km = b.odometer_km.and_then(|km| odo.fitting(b.start, km));
                // (one a little under the reading before it is that one, rounded)
                let km = km.map(|km| last.map_or(km, |l| l.1.max(km)));
                (km, km)
            }
        };
        if let (Some((i, km)), Some(to)) = (last, came)
            && to - km > MOVED_KM
        {
            out[i..j].fill(true);
        }
        last = match left {
            Some(km) => Some((j, km)),
            None if b.drive.is_none() => last,
            None => None,
        };
    }
    // (a charge last: the drive after it)
    let after = odo.drives_beside(end.start.saturating_add(1)).1;
    let after = after.or_else(|| now.filter(|_| next.is_none()).and_then(|(t, km)| odo.fitting(t, km)));
    if let (Some((i, km)), Some(to)) = (last, after)
        && to - km > MOVED_KM
    {
        out[i..].fill(true);
    }
    out
}

/// Whether the battery rose over a stretch parked off a charger, by its battery % and rated range (km) at both ends (as
/// [`ROSE_PCT`] and [`ROSE_KM`] say): what it lost is then not known from those, nor from its energy remaining. A % that
/// rose while the range did not is one of another kind.
pub(crate) fn rose(soc: (Option<f64>, Option<f64>), range: (Option<f64>, Option<f64>)) -> bool {
    let up = |(a, b): (Option<f64>, Option<f64>)| b.zip(a).map(|(b, a)| b - a);
    match (up(soc), up(range)) {
        (Some(points), km) => points >= ROSE_PCT && km.is_none_or(|km| km > 0.0),
        (None, Some(km)) => km >= ROSE_KM,
        (None, None) => false,
    }
}

/// The stays (from, to) in `[a, b)` the car drove in with no log of it, as [`spells`] marks them `moved_unlogged`; one
/// still going has no end (`u64::MAX`).
pub(crate) fn moved_stays(e: &Engine, c: &Car, a: u64, b: u64) -> QResult<Vec<(u64, u64)>> {
    let (busy, next) = busy_around(e, c, a, b.min(crate::now_ms()))?;
    if busy.is_empty() {
        return Ok(Vec::new());
    }
    let now = e.db().entry(c.id)?.and_then(super::possible::now_of).map(|n| n.sample);
    let read = now.and_then(|s| Some((s.t_ms, s.odometer_km?)));
    let odo = odometer::of(e, c.id, None)?;
    let marks = moved(&odo, &busy, next.as_ref(), read);
    let ends = busy.iter().skip(1).chain(next.as_ref()).map(|n| n.start).chain(std::iter::once(u64::MAX));
    Ok(busy.iter().zip(ends).zip(marks).filter(|(_, m)| *m).map(|((p, to), _)| (p.end, to)).collect())
}

/// The first shown row of `car` in `[a, b)`, newest or oldest.
pub(crate) fn first_of<T: db::Item>(
    e: &Engine,
    car: CarId,
    a: u64,
    b: u64,
    shown: &Shown,
    newest: bool,
) -> QResult<Option<T>> {
    let mut out = None;
    super::drives::each::<T>(e, car, a, b, None, shown, newest, |row| {
        out = Some(row);
        Ok(false)
    })?;
    Ok(out)
}

/// The start of the newest drive or charge that started before `a` (its spell may reach into the period).
pub(crate) fn busy_start_before(e: &Engine, car: CarId, shown: &Shown, a: u64) -> QResult<Option<u64>> {
    let d = first_of::<Drive>(e, car, 0, a, shown, true)?.map(|d| d.start_ms);
    let c = first_of::<Charge>(e, car, 0, a, shown, true)?.map(|c| c.start_ms);
    Ok(d.max(c))
}

/// The first drive or charge that starts at or after `b` (it ends the spell the period's last one starts).
pub(crate) fn next_busy(e: &Engine, car: CarId, shown: &Shown, b: u64) -> QResult<Option<Result<Drive, Charge>>> {
    if b == u64::MAX {
        return Ok(None);
    }
    let d = first_of::<Drive>(e, car, b, u64::MAX, shown, false)?;
    let c = first_of::<Charge>(e, car, b, u64::MAX, shown, false)?;
    Ok(match (d, c) {
        (Some(d), Some(c)) if c.start_ms < d.start_ms => Some(Err(c)),
        (Some(d), _) => Some(Ok(d)),
        (None, Some(c)) => Some(Err(c)),
        (None, None) => None,
    })
}

/// The drives and charges a period's spells lie between, oldest first: those starting in it, the last one before
/// it, and the first one after it (`next`).
fn busy_around(e: &Engine, c: &Car, a: u64, b: u64) -> QResult<(Vec<Busy>, Option<Busy>)> {
    let car = c.id;
    let shown = Shown::new(e, car, None)?;
    let live_drive = super::drives::ctx(e, c)?.live;
    let live_charge = super::charges::ctx(e, c)?.live;
    let from = busy_start_before(e, car, &shown, a)?.unwrap_or(a).min(a);
    let per = Period::new(Some(from), Some(b));
    let mut busy: Vec<Busy> = super::drives::rows(e, car, &per, None)?
        .iter()
        .map(|d| of_drive(d, live_drive))
        .chain(super::charges::rows(e, car, &per, None)?.iter().map(|ch| of_charge(ch, live_charge)))
        .collect();
    busy.sort_by_key(|x| x.start);
    let next = next_busy(e, car, &shown, b)?.map(|n| match n {
        Ok(d) => of_drive(&d, live_drive),
        Err(ch) => of_charge(&ch, live_charge),
    });
    Ok((busy, next))
}

/// Some fields of the car's samples in `[a, b)`, a day at a time and only the days that have samples; `f` gets each
/// sample's time and values. A damaged day has none.
fn each(
    e: &Engine,
    car: CarId,
    source: Source,
    a: u64,
    b: u64,
    names: &[&str],
    mut f: impl FnMut(u64, &[Option<f64>]),
) -> QResult<()> {
    let mut row = vec![None; names.len()];
    for d in e.db().days_past_damage::<Sample>(car, source)? {
        let (x, y) = (d.start_ms.max(a), d.start_ms.saturating_add(DAY).min(b));
        if y <= x {
            continue;
        }
        let cols = e.fields_read_past_damage(car, source, x, y, names)?;
        for (i, &t) in cols.t_ms.iter().enumerate() {
            for (k, (_, col)) in cols.values.iter().enumerate() {
                row[k] = col.get(i).copied().flatten().filter(|v| v.is_finite());
            }
            f(t, &row);
        }
    }
    Ok(())
}

/// One value per field asked for (null: none).
pub(crate) type Row = Vec<Option<f64>>;

/// A day of some sample fields as columns.
struct Cols {
    t: Vec<u64>,
    v: Vec<Vec<Option<f64>>>,
}

/// The values of some sample fields nearest to given times: each day of columns is read once (the last few are
/// kept), and only days that have samples are looked at.
pub(crate) struct Sampler<'a> {
    e: &'a Engine,
    car: CarId,
    source: Source,
    names: &'static [&'static str],
    days: Vec<u64>,
    cache: Vec<(u64, Cols)>,
    /// A day looked at is damaged: it counts as one with no samples, so what was found may be there again, or nearer,
    /// once it is mended.
    met_damage: bool,
}

impl<'a> Sampler<'a> {
    pub(crate) fn new(e: &'a Engine, car: CarId, source: Source, names: &'static [&'static str]) -> QResult<Self> {
        // (a day only a damaged month's pack has is one without samples too)
        let mut days: Vec<u64> =
            e.db().days_past_damage::<Sample>(car, source)?.into_iter().map(|d| d.start_ms).collect();
        days.sort_unstable();
        Ok(Sampler { e, car, source, names, days, cache: Vec::new(), met_damage: false })
    }

    fn cols(&mut self, day: u64) -> QResult<usize> {
        if let Some(i) = self.cache.iter().position(|(d, _)| *d == day) {
            return Ok(i);
        }
        // the battery % is the car's own figure: one that is Sentry Mate's estimate (its basis says so) is none here,
        // so a spell's ends show the car's figure nearest to them, or none
        let soc = self.names.iter().position(|n| *n == "soc");
        let mut read: Vec<&str> = self.names.to_vec();
        if soc.is_some() {
            read.push("soc_basis");
        }
        let met = self.e.db().damage_met(self.car);
        let f = match self.e.fields_read(self.car, self.source, day, day.saturating_add(DAY), &read) {
            Err(err) if err.is_damage() => db::Fields::default(),
            f => f?,
        };
        // (also in a day beside it, which it was judged without)
        self.met_damage |= self.e.db().damage_met(self.car) != met;
        let mut v: Vec<Vec<Option<f64>>> = f
            .values
            .into_iter()
            .map(|(_, col)| col.into_iter().map(|x| x.filter(|v| v.is_finite())).collect())
            .collect();
        if let Some(k) = soc
            && v.len() > self.names.len()
        {
            let basis = v.remove(self.names.len());
            for (x, b) in v[k].iter_mut().zip(basis) {
                if b.and_then(db::soc_basis_of).is_some_and(model::SocBasis::is_estimate) {
                    *x = None;
                }
            }
        }
        let cols = Cols { v, t: f.t_ms };
        if self.cache.len() >= KEEP_DAYS {
            self.cache.remove(0);
        }
        self.cache.push((day, cols));
        Ok(self.cache.len() - 1)
    }

    /// Each field's value at the sample nearest to `t` (before or after it) within `[lo, hi]`, looked for in the
    /// [`NEAR_DAYS`] days with samples either way.
    pub(crate) fn at(&mut self, t: u64, lo: u64, hi: u64) -> QResult<Row> {
        let k = self.names.len();
        let mut before: Vec<Option<(u64, f64)>> = vec![None; k];
        let mut after: Vec<Option<(u64, f64)>> = vec![None; k];
        // the days that may hold a sample at or before t (newest first), and at or after it (oldest first)
        let n = self.days.partition_point(|&d| d <= t);
        let back: Vec<u64> = self.days[..n].iter().rev().take(NEAR_DAYS).copied().collect();
        let i = self.days.partition_point(|&d| d.saturating_add(DAY) <= t);
        let on: Vec<u64> = self.days[i..].iter().take(NEAR_DAYS).copied().collect();
        for d in back {
            if d.saturating_add(DAY) <= lo || before.iter().all(Option::is_some) {
                break;
            }
            let ci = self.cols(d)?;
            let c = &self.cache[ci].1;
            for idx in (0..c.t.len()).rev() {
                let ts = c.t[idx];
                if ts > t {
                    continue;
                }
                if ts < lo {
                    break;
                }
                for (f, slot) in before.iter_mut().enumerate() {
                    if slot.is_none()
                        && let Some(v) = c.v.get(f).and_then(|col| col.get(idx)).copied().flatten()
                    {
                        *slot = Some((ts, v));
                    }
                }
            }
        }
        for d in on {
            if d > hi || after.iter().all(Option::is_some) {
                break;
            }
            let ci = self.cols(d)?;
            let c = &self.cache[ci].1;
            for idx in 0..c.t.len() {
                let ts = c.t[idx];
                if ts < t {
                    continue;
                }
                if ts > hi {
                    break;
                }
                for (f, slot) in after.iter_mut().enumerate() {
                    if slot.is_none()
                        && let Some(v) = c.v.get(f).and_then(|col| col.get(idx)).copied().flatten()
                    {
                        *slot = Some((ts, v));
                    }
                }
            }
        }
        Ok(before
            .into_iter()
            .zip(after)
            .map(|(x, y)| match (x, y) {
                (Some((tx, vx)), Some((ty, vy))) => Some(if t - tx <= ty - t { vx } else { vy }),
                (Some((_, v)), None) | (None, Some((_, v))) => Some(v),
                (None, None) => None,
            })
            .collect())
    }
}

/// The fields a spell's energy and ends are read from: the pack's discharge counter, its energy remaining, the
/// battery level and the rated range.
pub(crate) const END_FIELDS: [&str; 4] = ["total_discharge_kwh", "energy_remaining_kwh", "soc", "range_km"];

/// A spell's energy over `[x, y)` (kWh lost, positive) and how it was measured: the discharge counter, else the
/// pack's energy remaining, at the samples nearest to the ends (`first` and `last`, as [`END_FIELDS`]); else the range
/// lost at the car's rated consumption.
pub(crate) fn energy_of(
    first: Option<&Row>,
    last: Option<&Row>,
    range0: Option<f64>,
    range1: Option<f64>,
    rated_wh_km: Option<f64>,
) -> (Option<f64>, &'static str) {
    if let (Some(f), Some(l)) = (first, last) {
        let at = |row: &Row, i: usize| row.get(i).copied().flatten();
        if let Some(k) = at(f, 0).zip(at(l, 0)).map(|(d0, d1)| d1 - d0).filter(|k| *k >= 0.0) {
            return (Some(k), "counter");
        }
        if let Some(k) = at(f, 1).zip(at(l, 1)).map(|(e0, e1)| e0 - e1) {
            return (Some(k), "bms_energy");
        }
    }
    let lost = range0.zip(range1).map(|(r0, r1)| r0 - r1);
    (lost.zip(rated_wh_km).map(|(km, wh)| km * wh / 1000.0), "range")
}

/// [`energy_of`] at the car's rated consumption, which is worked out only once a stretch needs it (one only the range
/// tells the loss of): an imported or typed factor, else the one of the car's own charges.
pub(crate) struct Rated<'a> {
    e: &'a Engine,
    car: &'a Car,
    wh_km: Option<Option<f64>>,
}

impl<'a> Rated<'a> {
    pub(crate) fn new(e: &'a Engine, car: &'a Car) -> Rated<'a> {
        Rated { e, car, wh_km: None }
    }

    pub(crate) fn energy(
        &mut self,
        first: Option<&Row>,
        last: Option<&Row>,
        range0: Option<f64>,
        range1: Option<f64>,
    ) -> QResult<(Option<f64>, &'static str)> {
        let found = energy_of(first, last, range0, range1, None);
        if found.0.is_some() || range0.is_none() || range1.is_none() {
            return Ok(found);
        }
        let wh_km = match self.wh_km {
            Some(w) => w,
            None => *self.wh_km.insert(super::battery::rated_for_drives(self.e, self.car)?.0),
        };
        Ok(energy_of(None, None, range0, range1, wh_km))
    }
}

/// What a kWh costs at home, for the energy lost while parked (the car takes it back there).
struct HomePrices<'a> {
    places: &'a Places,
    /// The home this car was at most often in the period first: another household's may be saved too.
    homes: Vec<&'a model::Place>,
    car_tz: &'a str,
}

impl<'a> HomePrices<'a> {
    fn new(places: &'a Places, car_tz: &'a str, busy: &[Busy]) -> HomePrices<'a> {
        let mut homes: Vec<(&model::Place, usize)> = places.homes().into_iter().map(|p| (p, 0)).collect();
        if homes.len() > 1 {
            for at in busy.iter().filter_map(|b| b.at.as_ref()) {
                let here = places.place_at(at.lat, at.lon).map(|p| p.id);
                if let Some(h) = homes.iter_mut().find(|h| here == Some(h.0.id)) {
                    h.1 += 1;
                }
            }
            homes.sort_by_key(|h| std::cmp::Reverse(h.1));
        }
        HomePrices { places, homes: homes.into_iter().map(|h| h.0).collect(), car_tz }
    }

    /// The price per kWh in force at `t` at the home `at` (a spell parked at one), else at the first home that has one.
    fn at(&self, at: Option<&model::Place>, t: u64) -> Option<(String, f64)> {
        let own = self.homes.iter().filter(|p| at.is_some_and(|a| a.id == p.id));
        own.chain(self.homes.iter()).find_map(|p| {
            let tz = self.places.extra(p.id).and_then(|x| x.time_zone.as_deref()).unwrap_or(self.car_tz);
            let day = crate::tz::date_str(t, crate::tz::zone(tz));
            let price = self.places.price_on(p.id, &day).filter(|d| d.source == PriceSource::Typed)?;
            Some((price.price.currency.clone(), typical_kwh(&price.price)?))
        })
    }
}

/// A price's cost per kWh where nothing says when the energy is taken: its own price per kWh, else the mean of its
/// rates', else its first step's.
fn typical_kwh(p: &super::places::Price) -> Option<f64> {
    let rates: Vec<f64> = p.rates.iter().filter_map(|x| x.per_kwh).collect();
    let mean = (!rates.is_empty()).then(|| rates.iter().sum::<f64>() / rates.len() as f64);
    let step = || p.tiers.as_ref().and_then(|t| t.steps.first()).map(|s| s.per_kwh);
    p.per_kwh.or(mean).or_else(step)
}

/// Each spell's energy shared out over the stretches `next_edge` cuts it into (the next edge after a time): the start
/// of each stretch and its kWh. They add up to the spell's energy, by what was measured nearest to each edge (as the
/// spell's own ends are), else by time.
pub(crate) fn shared_out(
    e: &Engine,
    car: CarId,
    spells: &[Spell],
    next_edge: impl Fn(u64) -> Option<u64>,
) -> QResult<Vec<(u64, f64)>> {
    // each spell's energy, end and the starts of its stretches
    let mut cut: Vec<(&Spell, f64, u64, Vec<u64>)> = Vec::with_capacity(spells.len());
    for s in spells {
        let Some(kwh) = s.energy_kwh else { continue };
        let end = s.start_ms + s.duration_ms;
        let mut starts = vec![s.start_ms];
        let mut t = s.start_ms;
        while let Some(x) = next_edge(t).filter(|x| *x > t && *x < end) {
            starts.push(x);
            t = x;
        }
        cut.push((s, kwh, end, starts));
    }
    // (only a live spell's samples tell it: an import's has its energy from the range at its two ends)
    let asks: Vec<(u64, u64, u64)> = cut
        .iter()
        .filter(|(s, _, _, starts)| starts.len() > 1 && s.energy_method != "range")
        .flat_map(|(s, _, end, starts)| starts.iter().chain([end]).map(move |&t| (t, s.start_ms, *end)))
        .collect();
    let near = nearest(e, car, &asks)?;
    let mut out = Vec::with_capacity(cut.len());
    for (s, kwh, end, starts) in cut {
        if starts.len() == 1 {
            out.push((s.start_ms, kwh));
            continue;
        }
        let field = if s.energy_method == "counter" { 0 } else { 1 };
        let read = |t: u64| near.get(&(t, s.start_ms, end)).and_then(|row| row.get(field).copied().flatten());
        let ends = starts.iter().skip(1).chain([&end]);
        let measured: Option<Vec<f64>> =
            starts.iter().zip(ends.clone()).map(|(&x, &y)| Some((read(y)? - read(x)?).abs())).collect();
        let parts = measured
            .filter(|v| v.iter().sum::<f64>() > 0.0)
            .unwrap_or_else(|| starts.iter().zip(ends).map(|(&x, &y)| y.saturating_sub(x) as f64).collect());
        let whole: f64 = parts.iter().sum();
        if whole > 0.0 {
            out.extend(starts.iter().zip(&parts).map(|(&x, part)| (x, kwh * part / whole)));
        }
    }
    Ok(out)
}

/// `/cars/{car}/parked`: `min_hours` leaves out shorter spells (as clipped).
pub fn parked(
    e: &Engine,
    car: CarId,
    period: &Period,
    min_hours: Option<f64>,
    paging: &Paging,
) -> QResult<Scoped<Parked>> {
    let c = car_of(e, car)?;
    let (a, b) = period.bounds()?;
    let (items, summary) = spells(e, &c, a, b, min_hours)?;
    let sig = format!("parked|{car}|{}|{min_hours:?}", period.sig());
    let page = paginate(items, |s| (s.start_ms as f64, s.id.clone()), true, &sig, paging, false)?;
    let mut out = page.items;
    // the page's spells read whole: battery and outside temperatures, the pack's power while awake
    read_all_whole(e, car, &mut out)?;
    Ok(scoped(&c, Parked { items: out, summary, next: page.next }))
}

/// The spells of `[a, b)` (clipped to now), oldest first, and their summary: everything [`parked`] answers but what
/// only the page's spells get by being read whole ([`read_all_whole`]).
pub(crate) fn spells(e: &Engine, c: &Car, a: u64, b: u64, min_hours: Option<f64>) -> QResult<(Vec<Spell>, Summary)> {
    let car = c.id;
    let now = crate::now_ms();
    let b = b.min(now);
    let (busy, next) = busy_around(e, c, a, b)?;
    let states = super::timeline::states_once(e, car, a, b, &Shown::new(e, car, None)?)?;
    // where the last spell ends: now, or where the history of a car that an import alone knows, or a sold one's, ends
    let history_end = super::timeline::history_end(e, car)?;
    let last_end = history_end.map_or(now, |t| t.min(now));
    let now_soc = e.db().entry(car)?.and_then(super::possible::now_of).map(|n| n.sample);
    let now_ends = (now_soc.as_ref().and_then(Sample::car_soc), now_soc.as_ref().and_then(|s| s.range_km));
    let now_reasons = super::now::parked_reasons_now(e, car)?;
    let places = e.places();
    let towns = super::towns::Towns::new(e);
    let mut rated = Rated::new(e, c);
    let home = HomePrices::new(&places, &c.time_zone, &busy);
    // the spells' bounds first: (the drive or charge before it, its start and end, clipped)
    let mut found: Vec<(usize, u64, u64, u64, u64)> = Vec::new();
    for i in 0..busy.len() {
        let p = &busy[i];
        let n = busy.get(i + 1).or(next.as_ref());
        let (s0, s1) = match n {
            Some(n) => (p.end, n.start),
            // no spell starts after a drive or charge still going
            None if p.live => continue,
            None => (p.end, last_end),
        };
        if s1 <= s0 || s1 <= a || s0 >= b {
            continue;
        }
        let (x, y) = (s0.max(a), s1.min(b));
        if min_hours.is_some_and(|h| ((y - x) as f64) < h * 3_600_000.0) {
            continue;
        }
        found.push((i, s0, s1, x, y));
    }
    // the spells the car drove in with no log of it (the odometer is worked out only where there is a spell)
    let moved = if found.is_empty() {
        Vec::new()
    } else {
        let read = now_soc.as_ref().and_then(|s| Some((s.t_ms, s.odometer_km?)));
        let odo = odometer::of(e, car, None)?;
        moved(&odo, &busy, next.as_ref(), read)
    };
    // the samples nearest to the live spells' ends, all looked up at once: (time, from, to)
    let hi_of = |i: usize| busy.get(i + 1).or(next.as_ref()).map_or(last_end, |n| n.end);
    let asks: Vec<(u64, u64, u64)> = found
        .iter()
        .filter(|f| busy[f.0].source == Source::Live)
        .flat_map(|&(i, _, _, x, y)| [(x, busy[i].start, y), (y, x, hi_of(i))])
        .collect();
    let near = nearest(e, car, &asks)?;
    // the last spell has no data after this
    let heard = match found.last() {
        Some(f) if busy.get(f.0 + 1).or(next.as_ref()).is_none() => {
            super::timeline::known_until(e, car)?.max(Some(busy[f.0].end))
        }
        _ => None,
    };
    let mut items = Vec::new();
    // what the summary counts: the measured time of the spells whose energy is known
    let (mut known_ms, mut known_kwh, mut known) = (0u64, 0.0, false);
    // what their energy costs at home, by currency, and whether some of it has no price
    let (mut costs, mut unpriced): (Vec<(String, f64)>, bool) = (Vec::new(), false);
    for &(i, s0, s1, x, y) in &found {
        let p = &busy[i];
        let n = busy.get(i + 1).or(next.as_ref());
        let dur = y - x;
        // going: nothing follows it, and the period does not end before it does
        let going = n.is_none() && y == s1 && history_end.is_none();
        let sp = super::timeline::split(super::timeline::meeting(&states, x, y), x, y);
        let source = p.source;
        // the ends: the drive or charge either side, the car's values now for the spell still going, else (at a
        // clipped edge) the sample nearest to it
        let can = source == Source::Live;
        let hi = hi_of(i);
        let first = if can { near.get(&(x, p.start, y)).cloned() } else { None };
        let last = if can { near.get(&(y, x, hi)).cloned() } else { None };
        let edge = |row: &Option<Row>, k: usize| row.as_ref().and_then(|v| v.get(k).copied().flatten());
        let (soc0, range0) = if x == s0 { (p.soc1, p.range1) } else { (edge(&first, 2), edge(&first, 3)) };
        let (soc1, range1) = match n {
            Some(n) if y == s1 => (n.soc0, n.range0),
            None if going => now_ends,
            _ => (edge(&last, 2), edge(&last, 3)),
        };
        let (energy, method) = rated.energy(first.as_ref(), last.as_ref(), range0, range1)?;
        // (driving with no log of it is no energy lost while parked)
        let moved_unlogged = moved[i];
        // (nor does a battery that rose tell what it lost, in whichever part of the stay; the counter still does)
        let whole = match n {
            Some(n) => (n.soc0, n.range0),
            None if history_end.is_none() => now_ends,
            None => (None, None),
        };
        let rose = rose((p.soc1, whole.0), (p.range1, whole.1)) || rose((soc0, soc1), (range0, range1));
        let energy = energy.filter(|_| !moved_unlogged && (!rose || method == "counter"));
        let lost = range0.zip(range1).map(|(r0, r1)| r0 - r1).filter(|_| !moved_unlogged && !rose);
        // the time its figures were measured over: up to the drive or charge after it, else to the car's newest data
        let measured = match (n, heard) {
            (None, Some(t)) => y.min(t).saturating_sub(x),
            _ => dur,
        };
        let hours = measured as f64 / 3_600_000.0;
        let place = p.at.as_ref().and_then(|pos| places.place_at(pos.lat, pos.lon));
        if let Some(k) = energy {
            known_ms += measured;
            known_kwh += k;
            known = true;
            match home.at(place, x) {
                Some((currency, per_kwh)) => match costs.iter_mut().find(|c| c.0 == currency) {
                    Some(c) => c.1 += k * per_kwh,
                    None => costs.push((currency, k * per_kwh)),
                },
                None => unpriced = true,
            }
        }
        // at no saved place with no address of its own: named as the charge list names it (a Supercharger's invoice,
        // else the town), worked out when read and never stored
        let address = match (&p.address, place, &p.at) {
            (Some(s), _, _) => Some(s.clone()),
            (None, None, Some(pos)) => {
                let site = p.charge.map(|id| e.invoice_site_of(car, id)).transpose()?.flatten();
                site.or_else(|| towns.line_at(pos.lat, pos.lon))
            }
            _ => None,
        };
        items.push(Spell {
            id: format!("parked:{s0}"),
            car: super::CarRef(car),
            start_ms: x,
            end_ms: (!going).then_some(y),
            duration_ms: dur,
            measured_ms: (measured < dur).then_some(measured),
            clipped: x > s0 || y < s1,
            asleep_ms: sp.asleep,
            awake_ms: sp.awake,
            awake_vehicle_bus_only_ms: sp.awake_vehicle_bus_only,
            unknown_ms: sp.unknown,
            soc_start_pct: r(soc0, 1),
            soc_end_pct: r(soc1, 1),
            range_start_km: r(range0, 1),
            range_end_km: r(range1, 1),
            range_lost_km: r(lost, 1),
            range_lost_per_hour_km: r(lost.filter(|_| measured > 60_000).map(|l| l / hours), 2),
            energy_kwh: r(energy, 3),
            energy_method: method,
            moved_unlogged,
            avg_power_w: r(energy.filter(|_| measured > 60_000).map(|k| k * 1000.0 / hours), 0),
            awake_avg_power_w: None,
            battery_min_c: None,
            outside_avg_c: None,
            cold: None,
            place: place.map(|pl| PlaceBrief { id: place_ref(pl.id), name: pl.name.clone() }),
            address,
            // a spell holds no charge, and the stored samples keep no modes or doors: the car's newest values give the
            // reasons of the spell still going alone
            awake_reasons: if going { now_reasons.clone() } else { Vec::new() },
            from: super::Sources::family(source),
        });
    }
    let hours = known_ms as f64 / 3_600_000.0;
    // (one sum: energy without a price, or prices in two currencies, give none)
    let cost_missing = match (known, unpriced, costs.len()) {
        (false, _, _) => Some("energy_unknown"),
        (true, false, 1) => None,
        (true, false, n) if n > 1 => Some("several_currencies"),
        _ if home.homes.is_empty() => Some("no_home_place"),
        _ => Some("no_home_price"),
    };
    let cost = match costs.pop() {
        Some((currency, amount)) if cost_missing.is_none() => {
            r(Some(amount), 2).map(|amount| Cost { amount, currency, basis: "home price per kWh" })
        }
        _ => None,
    };
    let summary = Summary {
        spells: items.len(),
        // (spells none of whose energy is known: not known, rather than 0 kWh)
        energy_kwh: r((known || items.is_empty()).then_some(known_kwh), 3),
        hours: r((known || items.is_empty()).then_some(hours), 1),
        kwh_per_day: r((known_ms > 3_600_000).then_some(known_kwh / hours * 24.0), 3),
        cost,
        cost_missing,
    };
    Ok((items, summary))
}

/// What was read of a car's live samples lately, each kept with a stamp of the days it was read from ([`stamp`]), so
/// that new data on other days leaves it be.
#[derive(Default)]
struct Kept {
    /// The fields of [`END_FIELDS`] nearest to a time ([`Sampler::at`]): (time, from, to, stamp) → the row.
    near: Mutex<HashMap<(u64, u64, u64, u64), Row>>,
    /// A spell read whole ([`read_whole`]): (start, end, stamp) → its figures.
    whole: Mutex<HashMap<(u64, u64, u64), Whole>>,
}

/// Rows kept per car at most, of each kind; past it they are all read again.
const KEPT_MAX: usize = 50_000;

fn kept(e: &Engine, car: CarId) -> QResult<Arc<Kept>> {
    e.memo(car, "parked-reads", crate::memo::On::Imported, 0, || Ok::<_, super::QueryError>(Kept::default()))
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The live sample days (start, stamp of its files), oldest first, without those only a damaged month's pack has (once
/// it is mended they are in the stamps again).
fn live_days(e: &Engine, car: CarId) -> QResult<Vec<(u64, u64)>> {
    let mut days = e.db().day_stamps_past_damage::<Sample>(car, Source::Live)?;
    days.sort_unstable();
    Ok(days)
}

/// A stamp of the days whose samples reach into `(lo, hi]`, or are what those there are judged by
/// ([`crate::guarding::AROUND_MS`]): their starts and files' stamps.
fn stamp(days: &[(u64, u64)], lo: u64, hi: u64) -> u64 {
    use std::hash::{Hash, Hasher};
    let around = crate::guarding::AROUND_MS;
    let (lo, hi) = (lo.saturating_sub(around), hi.saturating_add(around));
    let i = days.partition_point(|d| d.0.saturating_add(DAY) <= lo);
    let j = days.partition_point(|d| d.0 <= hi);
    let mut h = std::collections::hash_map::DefaultHasher::new();
    days[i..j.max(i)].hash(&mut h);
    h.finish()
}

/// Runs `f` over `jobs` split into stretches in order, in the process's few places ([`super::workers`]; a stretch of
/// neighbours shares its days of samples), and gives what each stretch gave, in order.
pub(crate) fn spread<J: Sync, V: Send>(jobs: &[J], f: impl Fn(&[J]) -> QResult<Vec<V>> + Sync) -> QResult<Vec<V>> {
    /// Jobs of a stretch at least (fewer are not worth a thread: under twice as many are one stretch, worked out
    /// here), and at most (about a day's samples each: whoever waits for a place waits for a stretch to end).
    const MIN: usize = 4;
    const MAX: usize = 16;
    if jobs.is_empty() {
        return f(jobs);
    }
    let per = if jobs.len() < 2 * MIN { jobs.len() } else { super::workers::run_len(jobs.len(), MIN, MAX) };
    let parts: Vec<&[J]> = jobs.chunks(per).collect();
    let got = match super::workers::run(parts.len(), |_: &mut Option<()>, i| f(parts[i])) {
        Ok(v) => v,
        Err(Ended::Cancelled) => return Err(super::decoding::stopped()),
        Err(Ended::Panicked(_)) => {
            return Err(super::QueryError::Engine(crate::Error::Damaged("reading samples failed".into())));
        }
    };
    let mut out = Vec::with_capacity(jobs.len());
    for v in got {
        out.extend(v?);
    }
    Ok(out)
}

/// [`Sampler::at`] for each of `asks` (time, from, to), kept across answers while the days it reads stay the same.
fn nearest(e: &Engine, car: CarId, asks: &[(u64, u64, u64)]) -> QResult<HashMap<(u64, u64, u64), Row>> {
    let mut out = HashMap::with_capacity(asks.len());
    if asks.is_empty() {
        return Ok(out);
    }
    let days = live_days(e, car)?;
    let kept = kept(e, car)?;
    let mut todo = Vec::new();
    {
        let m = lock(&kept.near);
        for &(t, lo, hi) in asks {
            let key = (t, lo, hi, stamp(&days, lo, hi));
            match m.get(&key) {
                Some(row) => {
                    out.insert((t, lo, hi), row.clone());
                }
                None => todo.push(key),
            }
        }
    }
    if todo.is_empty() {
        return Ok(out);
    }
    let found = spread(&todo, |part| {
        let mut s = Sampler::new(e, car, Source::Live, &END_FIELDS)?;
        let mut one = |k: &(u64, u64, u64, u64)| {
            super::decoding::go_on()?;
            let row = s.at(k.0, k.1, k.2)?;
            Ok((*k, row, s.met_damage))
        };
        part.iter().map(&mut one).collect()
    })?;
    let mut m = lock(&kept.near);
    if m.len() >= KEPT_MAX {
        m.clear();
    }
    for (k, row, met_damage) in found {
        out.insert((k.0, k.1, k.2), row.clone());
        if !met_damage {
            m.insert(k, row);
        }
    }
    Ok(out)
}

/// A spell's figures from reading it whole: the battery's coldest, the mean outside temperature and the pack's mean
/// power (samples come only while the car is awake).
type Whole = (Option<f64>, Option<f64>, Option<f64>);

/// The page's live spells read whole ([`read_whole`]), kept while the days they cover stay the same; one read past a
/// damaged day is not kept.
fn read_all_whole(e: &Engine, car: CarId, spells: &mut [Spell]) -> QResult<()> {
    let live: Vec<usize> = (0..spells.len()).filter(|&i| !spells[i].from.is_imported()).collect();
    if live.is_empty() {
        return Ok(());
    }
    let days = live_days(e, car)?;
    let kept = kept(e, car)?;
    let span = |s: &Spell| (s.start_ms, s.start_ms.saturating_add(s.duration_ms));
    let key = |s: &Spell| {
        let (a, b) = span(s);
        (a, b, stamp(&days, a, b.saturating_sub(1)))
    };
    let mut got: HashMap<(u64, u64, u64), Whole> = HashMap::with_capacity(live.len());
    let mut todo = Vec::new();
    {
        let m = lock(&kept.whole);
        for &i in &live {
            let k = key(&spells[i]);
            match m.get(&k) {
                Some(w) => {
                    got.insert(k, *w);
                }
                None => todo.push(k),
            }
        }
    }
    let one = |k: &(u64, u64, u64)| {
        super::decoding::go_on()?;
        let met = e.db().damage_met(car);
        let whole = read_whole(e, car, k.0, k.1)?;
        Ok((*k, whole, e.db().damage_met(car) == met))
    };
    let found = spread(&todo, |part| part.iter().map(one).collect())?;
    for (k, w, whole) in found {
        got.insert(k, w);
        if !whole {
            continue;
        }
        let mut m = lock(&kept.whole);
        if m.len() >= KEPT_MAX {
            m.clear();
        }
        m.insert(k, w);
    }
    for &i in &live {
        let s = &mut spells[i];
        let (bmin, outside, kw) = got.get(&key(s)).copied().unwrap_or_default();
        s.battery_min_c = r(bmin, 1);
        s.outside_avg_c = r(outside, 1);
        s.cold = bmin.map(|t| t < COLD_C);
        // (the samples of a car that also drove are not all of its stay)
        s.awake_avg_power_w = r(kw.filter(|_| !s.moved_unlogged).map(|k| k * 1000.0), 0);
    }
    Ok(())
}

/// A live spell `[start, end)` read whole: its battery and outside temperatures, the pack's power while awake.
fn read_whole(e: &Engine, car: CarId, start: u64, end: u64) -> QResult<Whole> {
    let (mut bmin, mut out_sum, mut out_n, mut kw_sum, mut kw_n) = (None::<f64>, 0.0, 0u64, 0.0, 0u64);
    each(e, car, Source::Live, start, end, &["battery_temp_c", "outside_temp_c", "battery_power_kw"], |_, v| {
        if let Some(t) = v[0] {
            bmin = Some(bmin.map_or(t, |m: f64| m.min(t)));
        }
        if let Some(t) = v[1] {
            out_sum += t;
            out_n += 1;
        }
        if let Some(k) = v[2] {
            kw_sum += k;
            kw_n += 1;
        }
    })?;
    Ok((bmin, (out_n > 0).then_some(out_sum / out_n as f64), (kw_n > 0).then_some(kw_sum / kw_n as f64)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The stretches of a long list are short, run no more at once than there are places, and come back in order; a
    /// cancelled query's are not begun.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_long_list_is_spread_over_the_places_in_short_stretches() {
        use super::super::{decoding, workers};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let p = workers::own_places(3);
        let jobs: Vec<usize> = (0..1000).collect();
        let (now, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let long = AtomicUsize::new(0);
        let twice = |part: &[usize]| {
            most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            long.fetch_max(part.len(), Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(1));
            now.fetch_sub(1, Ordering::SeqCst);
            Ok(part.iter().map(|j| j * 2).collect())
        };
        let got = workers::in_places(p, || spread(&jobs, twice)).unwrap();
        assert_eq!(got, jobs.iter().map(|j| j * 2).collect::<Vec<_>>());
        assert!(most.load(Ordering::SeqCst) <= 3, "{most:?} at once");
        assert!(long.load(Ordering::SeqCst) <= 16, "{long:?} in one stretch");
        let begun = p.pieces_begun();
        let gone = Arc::new(AtomicBool::new(true));
        assert!(workers::in_places(p, || decoding::with_cancel(gone, || spread(&jobs, twice))).is_err());
        assert_eq!(p.pieces_begun(), begun);
    }

    /// A spell's stamp follows its own days, and the one beside them only where the spell comes near it.
    #[test]
    fn a_spells_stamp_follows_the_days_its_samples_are_judged_by() {
        let days = |first: u64, last: u64| [(DAY, first), (2 * DAY, 7), (3 * DAY, last)];
        let near = 5 * 60_000;
        let (from, to) = (2 * DAY + near, 3 * DAY - near);
        assert_eq!(stamp(&days(1, 1), from, to), stamp(&days(1, 1), from, to));
        assert_ne!(stamp(&days(1, 1), from, to), stamp(&days(2, 1), from, to));
        assert_ne!(stamp(&days(1, 1), from, to), stamp(&days(1, 2), from, to));
        let hour = 3_600_000;
        let (from, to) = (2 * DAY + hour, 3 * DAY - hour);
        assert_eq!(stamp(&days(1, 1), from, to), stamp(&days(2, 2), from, to));
    }

    #[test]
    fn a_battery_that_rose_is_told_by_its_percent_else_its_range() {
        let none = (None, None);
        assert!(rose((Some(60.0), Some(80.0)), (Some(240.0), Some(320.0))));
        assert!(rose((Some(60.0), Some(66.0)), none));
        assert!(!rose((Some(60.0), Some(65.0)), (Some(240.0), Some(260.0))), "a battery that warmed up");
        assert!(!rose((Some(60.0), Some(80.0)), (Some(240.0), Some(238.0))), "a % of another kind");
        assert!(rose(none, (Some(240.0), Some(320.0))));
        assert!(rose((Some(60.0), None), (Some(240.0), Some(320.0))));
        assert!(!rose(none, (Some(240.0), Some(250.0))) && !rose(none, (Some(240.0), Some(230.0))));
        assert!(!rose(none, none));
    }

    #[test]
    fn energy_from_the_counter_then_the_pack_then_the_range() {
        let row = |d: Option<f64>, e: Option<f64>| -> Row { vec![d, e, None, None] };
        let (k, m) =
            energy_of(Some(&row(Some(10.0), Some(50.0))), Some(&row(Some(10.5), Some(49.0))), None, None, None);
        assert_eq!((k, m), (Some(0.5), "counter"));
        let (k, m) = energy_of(Some(&row(None, Some(50.0))), Some(&row(None, Some(49.0))), None, None, None);
        assert_eq!((k, m), (Some(1.0), "bms_energy"));
        let (k, m) = energy_of(None, None, Some(300.0), Some(290.0), Some(150.0));
        assert_eq!((k, m), (Some(1.5), "range"));
        assert_eq!(energy_of(None, None, Some(300.0), None, Some(150.0)), (None, "range"));
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_spells_ends_take_the_cars_own_figure_nearest_to_them_never_the_estimate() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
        let car = db
            .create_car(Car {
                id: 0,
                name: "Parked".into(),
                vehicle_keys: Vec::new(),
                preferred_key: None,
                vin: None,
                profile_setting: None,
                time_zone: "UTC".into(),
                time_zone_typed: Some(true),
                efficiency_wh_km: None,
                created_ms: 0,
                inputs: Default::default(),
            })
            .unwrap()
            .id;
        let e = Engine::new(db.clone(), ingest::Store::new(data.join("can"), v), crate::Options::default());
        let day = 1_780_000_000_000 / DAY * DAY;
        let h = 3_600_000;
        let p = |t: u64, soc: f64, basis: model::SocBasis| Sample {
            t_ms: t,
            soc: Some(soc),
            soc_basis: Some(basis),
            energy_remaining_kwh: Some(soc * 0.75),
            ..Sample::default()
        };
        // the screen's 70 an hour before the spell's end, Sentry Mate's estimate of 42 at it and after it
        let pts = [
            p(day + h, 70.0, model::SocBasis::Screen),
            p(day + 2 * h, 42.0, model::SocBasis::BmsEnergy),
            p(day + 3 * h, 42.0, model::SocBasis::RatedRange),
        ];
        e.db().write_points(car, Source::Live, day, day + DAY, &pts).unwrap();
        let mut s = Sampler::new(&e, car, Source::Live, &END_FIELDS).unwrap();
        let row = s.at(day + 2 * h, day, day + 4 * h).unwrap();
        // the energy still the estimate's sample's (for the energy lost); the % the car's own figure
        assert_eq!((row[1], row[2]), (Some(42.0 * 0.75), Some(70.0)));
        // with only the estimate near it: none
        let row = s.at(day + 3 * h, day + 2 * h, day + 4 * h).unwrap();
        assert_eq!(row[2], None);
    }
}
