//! The Now's charge block, worked out while a car charges: the energy still to add and the time to full.
//!
//! The energy to add comes from the car's own figure (`BMS_energyToChargeComplete`) when it is sane, else from the
//! battery % against the charge limit and the pack's usable energy. The time comes from the car's own estimate
//! (CAN's `ChargeHoursRemaining`, or the Tesla API's `minutes_to_full_charge`) when there is one that makes sense,
//! else from this car's own charge curve learned from its stored charges of the same kind (the share of the plateau
//! power it keeps at each battery %, so the taper above about 80 % counts), else from the power now alone.

use super::{QResult, QueryError};
use crate::{Engine, memo::On};
use model::{CarId, Charge, ChargeId, ChargeKind, ChargePoint};
use std::sync::Arc;

/// The charges looked at to learn from, newest first.
const LISTED: usize = 30;
/// The charges whose curves are read (a curve is read from the points of a charge: not free).
const CURVES: usize = 8;
/// A learned curve is kept for this long (ms): it changes only when a charge ends.
const KEEP_MS: u64 = 600_000;
/// A charge with fewer percent steps seen is no curve.
const MIN_BINS: usize = 8;
/// At least this share of the percent steps still to go must be in the learned curve to use it.
const MIN_COVER: f64 = 0.5;
/// The learned share of the plateau power is never taken below this, so a mistaken reading does not run the time to
/// days.
const MIN_SHARE: f64 = 0.05;
/// Charging below this power (kW) is not a reading of the plateau.
const MIN_KW: f64 = 0.5;
/// The pack's usable energy by the charges is read from charges that added at least this many percent points.
const MIN_SPAN_PCT: f64 = 15.0;

/// The share of the plateau power the car keeps at each whole battery %, learned from its past charges.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Curve {
    /// Index: the whole battery %; `None`: no charge went through it.
    pub share: Vec<Option<f64>>,
    /// The charges it was learned from.
    pub charges: usize,
}

/// A latitude and a longitude.
type Spot = (f64, f64);

/// What the car's stored charges teach: a curve per kind and the pack's usable energy.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Learned {
    pub ac: Option<Curve>,
    pub dc: Option<Curve>,
    /// The usable energy of the pack by those charges (energy added over the % it moved), kWh.
    pub usable_kwh: Option<f64>,
    /// The plateau power (kW) of the newest AC charges and where each was, newest first ([`ahead`]).
    pub ac_kw: Vec<(Option<Spot>, f64)>,
}

impl Learned {
    pub fn curve(&self, kind: Option<ChargeKind>) -> Option<&Curve> {
        match kind? {
            ChargeKind::Ac => self.ac.as_ref(),
            ChargeKind::Dc => self.dc.as_ref(),
        }
    }
}

/// The power of a charge by whole battery %: the mean of the readings in each step.
fn bins(points: &[ChargePoint]) -> Vec<Option<f64>> {
    let mut sum = vec![0.0f64; 101];
    let mut n = vec![0u32; 101];
    for p in points {
        let (Some(soc), Some(kw)) = (p.soc, p.power_kw) else { continue };
        if !(0.0..100.0).contains(&soc) || kw.abs() < MIN_KW {
            continue;
        }
        let i = soc.floor() as usize;
        sum[i] += kw.abs();
        n[i] += 1;
    }
    (0..101).map(|i| (n[i] > 0).then(|| sum[i] / f64::from(n[i]))).collect()
}

/// The plateau power of a charge's steps: the median of the top third of their powers.
fn plateau(bins: &[Option<f64>]) -> Option<f64> {
    let mut known: Vec<f64> = bins.iter().flatten().copied().collect();
    known.sort_by(|a, b| b.total_cmp(a));
    known.truncate(known.len().div_ceil(3));
    known.get(known.len() / 2).copied().filter(|p| *p > MIN_KW)
}

/// One charge's curve as shares of its [`plateau`], `None` when it went through too few percent steps.
fn shares(points: &[ChargePoint]) -> Option<Vec<Option<f64>>> {
    let b = bins(points);
    if b.iter().flatten().count() < MIN_BINS {
        return None;
    }
    let plateau = plateau(&b)?;
    Some(b.iter().map(|p| p.map(|p| (p / plateau).min(1.0))).collect())
}

/// The curve of charges' shares: at each % the median of the charges that went through it, the gaps between
/// two known steps filled by a straight line (a step before the first or after the last stays unknown).
pub fn learn(charges: &[Vec<ChargePoint>]) -> Option<Curve> {
    let each: Vec<Vec<Option<f64>>> = charges.iter().filter_map(|c| shares(c)).collect();
    if each.is_empty() {
        return None;
    }
    let mut share: Vec<Option<f64>> = (0..101)
        .map(|i| {
            let mut v: Vec<f64> = each.iter().filter_map(|c| c[i]).collect();
            v.sort_by(f64::total_cmp);
            (!v.is_empty()).then(|| v[v.len() / 2])
        })
        .collect();
    // gaps filled between known neighbours
    let mut last: Option<usize> = None;
    for i in 0..share.len() {
        if share[i].is_none() {
            continue;
        }
        if let Some(l) = last.filter(|l| i - l > 1)
            && let (Some(a), Some(b)) = (share[l], share[i])
        {
            for (k, slot) in share.iter_mut().enumerate().take(i).skip(l + 1) {
                *slot = Some(a + (b - a) * (k - l) as f64 / (i - l) as f64);
            }
        }
        last = Some(i);
    }
    Some(Curve { share, charges: each.len() })
}

/// What a car's stored charges teach (`now_ms`: the charge under way, `current`, is left out).
fn learn_from(e: &Engine, car: CarId, current: Option<ChargeId>) -> QResult<Learned> {
    // (the charges the lists show: an import's copy of a live charge would count that charge twice)
    let shown = super::system::Shown::new(e, car, None)?;
    let mut past: Vec<Charge> = Vec::new();
    super::drives::each_by::<Charge>(e, car, 0, u64::MAX, None, &shown, true, LISTED, |c| {
        if Some(c.id) != current {
            past.push(c);
        }
        Ok(past.len() < LISTED)
    })?;
    let mut out = Learned::default();
    let mut usable: Vec<f64> = Vec::new();
    for c in &past {
        if let (Some(kwh), Some(a), Some(b)) = (c.energy_added_kwh, c.start_soc, c.end_soc)
            && b - a >= MIN_SPAN_PCT
            && kwh > 0.0
            && usable.len() < CURVES
        {
            usable.push(kwh * 100.0 / (b - a));
        }
    }
    usable.sort_by(f64::total_cmp);
    // (the energy added counts what the charger lost in the cable too, so the median is a little high: not a pack
    // size to quote, only the last resort when the pack's own is not known)
    out.usable_kwh = usable.get(usable.len() / 2).copied().filter(|_| !usable.is_empty());
    for kind in [ChargeKind::Ac, ChargeKind::Dc] {
        let mut curves = Vec::new();
        for c in past.iter().filter(|c| c.kind == Some(kind) && c.end_ms > c.start_ms).take(CURVES) {
            // (a damaged one teaches nothing, the others what they have)
            match crate::costs::curve_of(e, car, c).map_err(QueryError::from) {
                Err(err) if err.is_damage() => {}
                curve => {
                    let curve = curve?;
                    if kind == ChargeKind::Ac
                        && let Some(kw) = plateau(&bins(&curve))
                    {
                        out.ac_kw.push((c.position.as_ref().map(|p| (p.lat, p.lon)), kw));
                    }
                    curves.push(curve);
                }
            }
        }
        let learned = learn(&curves);
        match kind {
            ChargeKind::Ac => out.ac = learned,
            ChargeKind::Dc => out.dc = learned,
        }
    }
    Ok(out)
}

/// What the car's stored charges teach, kept for [`KEEP_MS`].
pub(crate) fn learned(e: &Engine, car: CarId, current: Option<ChargeId>, now_ms: u64) -> QResult<Arc<Learned>> {
    e.memo(car, "charge-learned", On::Imported, now_ms / KEEP_MS, || learn_from(e, car, current))
}

/// Where a figure comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Basis {
    /// The car's own (CAN or Tesla API).
    Car,
    /// This car's learned charge curve.
    Learned,
    /// The power now, held to the end.
    Power,
}

impl Basis {
    pub fn word(self) -> &'static str {
        match self {
            Basis::Car => "car",
            Basis::Learned => "learned",
            Basis::Power => "power",
        }
    }
}

/// Where the energy still to add comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToAddBasis {
    /// `BMS_energyToChargeComplete`.
    Can,
    /// The % still to go times the pack's usable energy.
    Limit,
}

impl ToAddBasis {
    pub fn word(self) -> &'static str {
        match self {
            ToAddBasis::Can => "can",
            ToAddBasis::Limit => "limit",
        }
    }
}

/// What the Now knows of a charge under way.
#[derive(Debug, Clone, Default)]
pub struct Charging<'a> {
    /// The battery %, as the car's screen shows it.
    pub soc: Option<f64>,
    /// The % the car stops at, and whether the battery health test charges to 100 % instead.
    pub limit_pct: Option<f64>,
    pub to_full: bool,
    /// The power into the pack now, kW.
    pub power_kw: Option<f64>,
    pub kind: Option<ChargeKind>,
    /// The pack's usable energy (full pack less buffer), kWh: the pack's own, else the charges'.
    pub usable_kwh: Option<f64>,
    /// `BMS_energyToChargeComplete`.
    pub can_to_go_kwh: Option<f64>,
    /// The car's own time to full, minutes: CAN's, else the Tesla API's.
    pub car_min: Option<f64>,
    pub curve: Option<&'a Curve>,
}

/// The figures of a charge under way.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Eta {
    pub target_pct: Option<f64>,
    pub to_add_kwh: Option<f64>,
    pub to_add_basis: Option<ToAddBasis>,
    pub minutes: Option<f64>,
    pub basis: Option<Basis>,
}

/// The car's figure of the energy to go is believed when it is in the pack's range, and where the % says how much
/// is to go it is within this share of the pack of that (the car's goes to its own limit: another % to reach, as
/// with a battery health test's charge to 100 %, is not the car's).
const SANE_SHARE: f64 = 0.06;

/// Charging at 99 % or more of the target needs nothing more.
const DONE_PCT: f64 = 0.5;

/// Less than this to go (kWh) is nothing to go.
const NOTHING_KWH: f64 = 0.2;

/// The % still to go asks for clearly more than nothing at this much (kWh).
const CLEARLY_KWH: f64 = 0.5;

impl Charging<'_> {
    /// The energy to add by the % still to go, kWh.
    fn by_limit(&self, target: f64) -> Option<f64> {
        let (soc, usable) = (self.soc?, self.usable_kwh?);
        Some((target - soc).max(0.0) / 100.0 * usable)
    }

    /// The time (minutes) to go from the battery % to `target` by the learned curve, with the plateau power read from
    /// the power now at this %; `None` when the curve does not cover enough of the way.
    fn by_curve(&self, target: f64, usable: f64) -> Option<f64> {
        let (curve, soc, kw) = (self.curve?, self.soc?, self.power_kw.filter(|p| *p >= MIN_KW)?);
        let first = soc.floor().clamp(0.0, 100.0) as usize;
        let last = (target.ceil().clamp(0.0, 100.0) as usize).max(first + 1).min(100);
        let at = |i: usize| curve.share.get(i).copied().flatten();
        let here = at(first)?.max(MIN_SHARE);
        let plateau = kw / here;
        let steps: Vec<usize> = (first..last).collect();
        let known = steps.iter().filter(|i| at(**i).is_some()).count();
        // (the charges must have gone as far as this one will: a curve that stopped at 60 % says nothing of 90 %)
        let reach = curve.share.iter().rposition(Option::is_some)?;
        if reach + 2 < last || (known as f64) < MIN_COVER * steps.len() as f64 {
            return None;
        }
        let mut hours = 0.0;
        for &i in &steps {
            // the part of this % step still to go
            let lo = (i as f64).max(soc);
            let hi = ((i + 1) as f64).min(target);
            if hi <= lo {
                continue;
            }
            // (a step the curve does not know takes the nearest known one before it, else the one now)
            let share = (0..=i).rev().find_map(at).unwrap_or(here).max(MIN_SHARE);
            hours += (hi - lo) / 100.0 * usable / (plateau * share);
        }
        Some(hours * 60.0)
    }

    /// The figures: what is still to add, how long it takes and on what each rests.
    pub fn eta(&self) -> Eta {
        let target = if self.to_full { Some(100.0) } else { self.limit_pct };
        let by_limit = target.and_then(|t| self.by_limit(t));
        // below the target by the battery % (unknown when the % or the target is)
        let below = self.soc.zip(target).map(|(s, t)| s < t - DONE_PCT);
        // the car's own figure first, when it is sane
        let can = self.can_to_go_kwh.filter(|k| {
            let inside = self.usable_kwh.is_none_or(|u| (0.0..=u * 1.02).contains(k));
            let agrees = match (by_limit, self.usable_kwh) {
                (Some(b), Some(u)) => (k - b).abs() <= SANE_SHARE * u,
                _ => !self.to_full,
            };
            // (a "nothing to go" while the % is clearly below the target, or the % still to go clearly asks for
            // more, is the car's figure gone quiet, not a charge that is done: it would read 0 min and done now)
            let nothing = *k < NOTHING_KWH && (below == Some(true) || by_limit.is_some_and(|b| b >= CLEARLY_KWH));
            *k >= 0.0 && inside && agrees && !nothing
        });
        let (to_add_kwh, to_add_basis) = match (can, by_limit) {
            (Some(k), _) => (Some(k), Some(ToAddBasis::Can)),
            (None, Some(b)) => (Some(b), Some(ToAddBasis::Limit)),
            _ => (None, None),
        };
        let done = match below {
            Some(below) => !below,
            None => to_add_kwh.is_some_and(|k| k < NOTHING_KWH),
        };
        let power = self.power_kw.filter(|p| *p >= MIN_KW);
        let (minutes, basis) = if done {
            (Some(0.0), None)
        } else if let Some(m) = self.car_min.filter(|m| *m > 0.0 && !self.to_full) {
            (Some(m), Some(Basis::Car))
        } else {
            let usable = self.usable_kwh.or(match (to_add_kwh, self.soc, target) {
                (Some(k), Some(s), Some(t)) if t > s + 1.0 => Some(k * 100.0 / (t - s)),
                _ => None,
            });
            let curved = target.zip(usable).and_then(|(t, u)| self.by_curve(t, u));
            match (curved, to_add_kwh, power) {
                (Some(m), _, _) => (Some(m), Some(Basis::Learned)),
                (None, Some(k), Some(p)) => (Some(k / p * 60.0), Some(Basis::Power)),
                _ => (None, None),
            }
        };
        Eta {
            target_pct: target,
            to_add_kwh: to_add_kwh.map(|k| (k * 100.0).round() / 100.0),
            to_add_basis,
            // (0 min is "done": a charge that is not done takes at least a minute more)
            minutes: minutes.map(|m| if done { m.round() } else { m.round().max(1.0) }),
            basis,
        }
    }
}

/// A past charge this near (m) was at the same charger, as far as a power to expect goes.
const SAME_SPOT_M: f64 = 250.0;
/// A pack and a charger to reckon with while nothing is known of them: slow rather than fast, as what is worked out is
/// when to start.
const UNKNOWN_KWH: f64 = 75.0;
const UNKNOWN_KW: f64 = 3.5;

/// How long an AC charge that has not started yet will take ([`ahead`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ahead {
    pub minutes: f64,
    /// The power it is reckoned with, before the taper.
    pub kw: f64,
    /// The past AC charges that power is from; 0: none is known, and it is a guess.
    pub charges: usize,
    /// They were where the car is now.
    pub here: bool,
}

/// The share of the plateau an AC charge keeps where no past charge says it: all of it up to 95 %, then ever less.
fn usual_share(soc: usize) -> f64 {
    if soc < 95 { 1.0 } else { 1.0 - (soc - 94) as f64 * 0.12 }
}

/// [`Ahead`] from `soc` to `target` (%), with what the car's charges taught and where it stands.
fn ahead_of(l: &Learned, usable: Option<f64>, at: Option<Spot>, soc: f64, target: f64) -> Ahead {
    let near =
        |p: &Option<Spot>| p.zip(at).is_some_and(|(a, b)| places::geo::distance_m(a.0, a.1, b.0, b.1) <= SAME_SPOT_M);
    let mut powers: Vec<f64> = l.ac_kw.iter().filter(|(p, _)| near(p)).map(|(_, kw)| *kw).collect();
    let here = !powers.is_empty();
    if !here {
        powers = l.ac_kw.iter().map(|(_, kw)| *kw).collect();
    }
    powers.sort_by(f64::total_cmp);
    // (of an even number the lower one: rather early than late)
    let kw = powers.get(powers.len().saturating_sub(1) / 2).copied().unwrap_or(UNKNOWN_KW);
    let usable = usable.or(l.usable_kwh).unwrap_or(UNKNOWN_KWH);
    let mut hours = 0.0;
    for i in soc.floor().clamp(0.0, 100.0) as usize..target.ceil().clamp(0.0, 100.0) as usize {
        let part = ((i + 1) as f64).min(target) - (i as f64).max(soc);
        let learned = l.ac.as_ref().and_then(|c| c.share.get(i).copied().flatten());
        hours += part.max(0.0) / 100.0 * usable / (kw * learned.unwrap_or_else(|| usual_share(i)).max(MIN_SHARE));
    }
    Ahead { minutes: hours * 60.0, kw, charges: powers.len(), here }
}

/// How long the car would charge on AC from `soc` to `target` (%), by its own past charges: at the charger it stands
/// at now when it charged there before, else at any. `current`: the charge under way, which teaches nothing yet.
pub fn ahead(
    e: &Engine,
    car: CarId,
    current: Option<ChargeId>,
    (soc, target): (f64, f64),
    now_ms: u64,
) -> QResult<Ahead> {
    let l = learned(e, car, current, now_ms)?;
    let s = e.now_read(car)?.now.map(|n| n.sample).unwrap_or_default();
    let own = s.extra.full_pack_kwh.zip(s.extra.buffer_kwh).map(|(f, b)| f - b).filter(|u| (10.0..250.0).contains(u));
    Ok(ahead_of(&l, own, s.lat.zip(s.lon), soc, target))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_charge_ahead_goes_by_the_charger_the_car_stands_at() {
        let home = (41.88, -87.63);
        let work = (41.95, -87.70);
        let l =
            Learned { ac_kw: vec![(Some(work), 3.0), (Some(home), 11.0), (Some(home), 10.0)], ..Learned::default() };
        let go = |l: &Learned, at, from, to| ahead_of(l, Some(60.0), at, from, to);
        // 6 kWh at 10 kW: 36 min
        let a = go(&l, Some(home), 80.0, 90.0);
        assert_eq!((a.minutes.round(), a.kw, a.charges, a.here), (36.0, 10.0, 2, true));
        let a = go(&l, Some(work), 80.0, 90.0);
        assert_eq!((a.minutes.round(), a.charges, a.here), (120.0, 1, true));
        // a place it never charged at, or none known: the middle one of all
        let a = go(&l, None, 80.0, 90.0);
        assert_eq!((a.kw, a.charges, a.here), (10.0, 3, false));
        // the last percents are slower, and part of a percent counts as a part
        assert!(go(&l, Some(home), 90.0, 100.0).minutes > 45.0);
        assert_eq!(go(&l, Some(home), 79.5, 80.0).minutes.round(), 2.0);
        // nothing to add
        assert_eq!(go(&l, Some(home), 90.0, 80.0).minutes, 0.0);
        // nothing known: a slow guess
        let a = ahead_of(&Learned::default(), None, None, 80.0, 90.0);
        assert_eq!((a.kw, a.charges), (UNKNOWN_KW, 0));
        assert!(a.minutes > 120.0);
        // its own taper, once it is learned
        let curve = learn(&[run(10, 100, tapering)]).unwrap();
        let tapers = Learned { ac: Some(curve), ..l.clone() };
        assert!(go(&tapers, Some(home), 80.0, 100.0).minutes > go(&l, Some(home), 80.0, 100.0).minutes);
    }

    /// A charge going through `from..to` % in 1 % steps at `kw(soc)`.
    fn run(from: u32, to: u32, kw: impl Fn(f64) -> f64) -> Vec<ChargePoint> {
        (from..to)
            .flat_map(|s| {
                [0.0, 0.5].map(|d| {
                    let soc = f64::from(s) + d;
                    ChargePoint { soc: Some(soc), power_kw: Some(kw(soc)), ..ChargePoint::default() }
                })
            })
            .collect()
    }

    /// 11 kW to 80 %, then a taper to 3.3 kW at 100 %.
    fn tapering(soc: f64) -> f64 {
        if soc < 80.0 { 11.0 } else { 11.0 - (soc - 80.0) * 0.385 }
    }

    fn base<'a>() -> Charging<'a> {
        Charging {
            soc: Some(25.0),
            limit_pct: Some(90.0),
            power_kw: Some(11.0),
            kind: Some(ChargeKind::Ac),
            usable_kwh: Some(75.0),
            ..Charging::default()
        }
    }

    #[test]
    fn the_energy_to_add_is_the_percent_still_to_go_of_the_usable_pack() {
        let eta = base().eta();
        assert_eq!(eta.to_add_kwh, Some(48.75));
        assert_eq!(eta.to_add_basis, Some(ToAddBasis::Limit));
        // flat power: 48.75 kWh at 11 kW is 4 h 26 min
        assert_eq!((eta.minutes, eta.basis), (Some(266.0), Some(Basis::Power)));
        assert_eq!(eta.target_pct, Some(90.0));
    }

    #[test]
    fn the_cars_own_energy_to_go_comes_first_when_sane_and_not_when_it_is_nonsense() {
        let c = Charging { can_to_go_kwh: Some(49.2), ..base() };
        assert_eq!((c.eta().to_add_kwh, c.eta().to_add_basis), (Some(49.2), Some(ToAddBasis::Can)));
        // zero while 65 % are still to go, and more than the pack: not believed
        for bad in [0.0, 120.0, 20.0] {
            let c = Charging { can_to_go_kwh: Some(bad), ..base() };
            assert_eq!((c.eta().to_add_kwh, c.eta().to_add_basis), (Some(48.75), Some(ToAddBasis::Limit)), "{bad}");
        }
        // CAN alone, no battery % and no limit: the car's figure stands
        let c = Charging { soc: None, limit_pct: None, can_to_go_kwh: Some(30.0), ..base() };
        assert_eq!(c.eta().to_add_kwh, Some(30.0));
    }

    #[test]
    fn a_cars_energy_to_go_of_nothing_below_the_target_is_not_believed_and_the_time_is_never_0_until_done() {
        // 89 % towards 90 % of 75 kWh: 0.75 kWh to go by the %, inside the 6 % window of the pack, yet not 0
        let c = Charging { soc: Some(89.0), can_to_go_kwh: Some(0.0), ..base() };
        let eta = c.eta();
        assert_eq!((eta.to_add_kwh, eta.to_add_basis), (Some(0.75), Some(ToAddBasis::Limit)));
        assert_eq!((eta.minutes, eta.basis), (Some(4.0), Some(Basis::Power)));
        // no pack energy known: the % alone says the charge is not done, so the car's 0 is no figure
        let c = Charging { usable_kwh: None, can_to_go_kwh: Some(0.1), ..base() };
        let eta = c.eta();
        assert_eq!((eta.to_add_kwh, eta.minutes), (None, None));
        // no battery %: the car's 0 stands and says done
        let c = Charging { soc: None, can_to_go_kwh: Some(0.0), ..base() };
        assert_eq!(c.eta().minutes, Some(0.0));
        // at the target, the car's 0 is right
        let c = Charging { soc: Some(89.8), can_to_go_kwh: Some(0.0), ..base() };
        assert_eq!((c.eta().to_add_kwh, c.eta().minutes), (Some(0.0), Some(0.0)));
        // a sliver to go at high power rounds to a minute, not to 0
        let c = Charging { soc: Some(89.0), power_kw: Some(150.0), kind: Some(ChargeKind::Dc), ..base() };
        assert_eq!(c.eta().minutes, Some(1.0));
    }

    #[test]
    fn a_health_test_charges_to_100_and_ignores_the_cars_figure_for_the_limit() {
        let c = Charging { to_full: true, can_to_go_kwh: Some(48.75), car_min: Some(12.0), ..base() };
        let eta = c.eta();
        assert_eq!(eta.target_pct, Some(100.0));
        assert_eq!((eta.to_add_kwh, eta.to_add_basis), (Some(56.25), Some(ToAddBasis::Limit)));
        assert_eq!(eta.basis, Some(Basis::Power), "the car's time is to its limit, not to 100 %");
        assert_eq!(eta.minutes, Some(307.0));
    }

    #[test]
    fn the_cars_time_is_used_unless_it_is_zero_while_the_charge_is_far_from_done() {
        let c = Charging { car_min: Some(250.0), ..base() };
        assert_eq!((c.eta().minutes, c.eta().basis), (Some(250.0), Some(Basis::Car)));
        let c = Charging { car_min: Some(0.0), ..base() };
        assert_eq!((c.eta().minutes, c.eta().basis), (Some(266.0), Some(Basis::Power)), "0 s is not a time to full");
        // at the limit, 0 is right
        let c = Charging { soc: Some(90.0), car_min: Some(0.0), ..base() };
        assert_eq!(c.eta().minutes, Some(0.0));
    }

    #[test]
    fn the_learned_taper_makes_the_time_longer_than_the_flat_power() {
        let past = [run(10, 100, tapering), run(5, 100, tapering), run(20, 98, tapering)];
        let curve = learn(&past).unwrap();
        assert_eq!(curve.charges, 3);
        assert_eq!(curve.share[50], Some(1.0));
        assert!(curve.share[95].unwrap() < 0.6, "{:?}", curve.share[95]);
        // 25 % to 90 %: flat 266 min; the taper from 80 to 90 % adds time
        let c = Charging { curve: Some(&curve), ..base() };
        let eta = c.eta();
        assert_eq!(eta.basis, Some(Basis::Learned));
        let flat = base().eta().minutes.unwrap();
        let m = eta.minutes.unwrap();
        assert!(m > flat + 8.0 && m < flat + 40.0, "{m} against {flat}");
        // from 85 % to 100 % the plateau is taken from the power now (already tapered): 0.77 of 11 kW
        let c = Charging {
            soc: Some(85.0),
            limit_pct: Some(100.0),
            power_kw: Some(11.0 - 5.0 * 0.385),
            curve: Some(&curve),
            ..base()
        };
        let (m, flat) = (c.eta().minutes.unwrap(), Charging { curve: None, ..c.clone() }.eta().minutes.unwrap());
        assert!(m > flat * 1.2, "{m} against {flat}");
    }

    #[test]
    fn a_curve_that_never_reached_the_way_ahead_is_not_used() {
        let curve = learn(&[run(10, 60, tapering)]).unwrap();
        let c = Charging { curve: Some(&curve), ..base() };
        assert_eq!(c.eta().basis, Some(Basis::Power));
        // one with too few steps teaches nothing
        assert_eq!(learn(&[run(10, 15, tapering)]), None);
    }

    #[test]
    fn what_cannot_be_known_stays_unknown() {
        let c = Charging { soc: None, limit_pct: None, ..base() };
        assert_eq!(c.eta(), Eta::default());
        // no pack energy and no figure of the car's: the % alone gives no kWh
        let c = Charging { usable_kwh: None, ..base() };
        assert_eq!((c.eta().to_add_kwh, c.eta().minutes), (None, None));
        // the car's time alone still stands
        let c = Charging { usable_kwh: None, car_min: Some(95.0), ..base() };
        assert_eq!((c.eta().minutes, c.eta().basis), (Some(95.0), Some(Basis::Car)));
    }
}
