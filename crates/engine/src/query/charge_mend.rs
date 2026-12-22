//! A charge's two energies put right when they are read, so that its efficiency can be shown.
//!
//! What a row holds is not always what the charge did: the Tesla API, TeslaFi and TeslaMate give the power at the
//! wall, which a charge logged without the car's own CAN data has as its energy added; a brief top-up can hold the
//! counter of the charge before it, or none; TeslaFi's power can be 0 kW throughout while its volts and amps are
//! right. Worked out when read and never stored, so every charge already kept is right once the update is in.
//!
//! - **Energy added** ([`mended`]): where the row's own is missing or cannot be, the rated range the charge gained
//!   times the energy a km of range takes in this car, learnt from its measured charges ([`per_km`]).
//! - **Grid energy** ([`finish`]): an imported AC charge's volts times amps, where its own is missing or too low. Where
//!   its own is far more than its power and its time allow ([`grid_mended`]), its volts times amps too.
//! - **Neither** ([`finish`]): the car's typical efficiency ([`typical`]), said to be that and never counted.

use super::charges::{self, ChargeView, CurveStamps};
use super::{QResult, QueryError, r};
use crate::memo::On;
use crate::{Engine, costs};
use model::{CarId, Charge, ChargeKind, ChargePoint, Input, Source};
use std::borrow::Cow;
use std::sync::{Arc, Mutex, PoisonError};

/// No car stores more than this per km of rated range (kWh).
const MOST_PER_KM: f64 = 0.4;
/// The kWh per km of rated range a measured charge may show and be learnt from.
const PER_KM: std::ops::RangeInclusive<f64> = 0.08..=MOST_PER_KM;
/// An imported energy added over this many times what the range gained takes, and [`SLACK_KWH`] more, is not the charge's.
const OVER: f64 = 1.3;
const SLACK_KWH: f64 = 0.7;
/// No onboard charger puts a larger share of the grid's energy into the pack: more is the wall's power, counted as
/// the pack's.
const AC_EFF_MOST: f64 = 0.96;
/// Less than this (kWh) is nothing to work an efficiency out from.
const TOO_LITTLE_KWH: f64 = 0.05;
const TOO_SHORT_MS: u64 = 60_000;
/// A charge is learnt from when it gained this much range (km), or took this much from the grid (kWh).
const LEARN_KM: f64 = 50.0;
const LEARN_KWH: f64 = 5.0;
const LEARN_FROM: usize = 3;
/// Two readings further apart than this (ms) say nothing of the time between them.
const GAP_MS: u64 = 3 * 60_000;
/// Over this (V) it is the pack's voltage, on a fast charger.
const AC_VOLTS_MOST: f64 = 300.0;
/// A grid energy of less than this (kWh) is never judged too much.
const GRID_JUDGED_KWH: f64 = 0.5;
/// The average power of a grid energy may be this many times the charge's top power, and [`POWER_SLACK_KW`] more (the
/// top power is a reading now and then, in whole kW from an import).
const OVER_POWER: f64 = 1.5;
const POWER_SLACK_KW: f64 = 1.0;
/// An imported grid energy over this many times its volts times amps, and [`LINE_SLACK_KWH`] more, is not the charge's.
const OVER_LINE: f64 = 1.5;
const LINE_SLACK_KWH: f64 = 0.1;
/// Under this (V) the charge is on one phase, whether or not anything says its phases.
const ONE_PHASE_VOLTS: f64 = 150.0;

const WORKED_NOTE: &str = "Worked out from the range the charge added: what was recorded for this charge is not the \
                           energy that went into the battery.";
const TOO_SHORT_NOTE: &str = "Too short, or too little energy, to work out an efficiency.";

/// Whether the car's own CAN data is part of a logged charge.
fn has_can(ch: &Charge) -> bool {
    ch.source == Source::Live && (ch.inputs.is_empty() || ch.inputs.iter().any(|i| i == Input::Smo))
}

/// Whether a charge's energies were measured, so that others may be judged by them.
fn measured(ch: &Charge) -> bool {
    ch.source.is_imported() || has_can(ch)
}

fn range_gain(ch: &Charge) -> Option<f64> {
    ch.end_range_km.zip(ch.start_range_km).map(|(b, a)| b - a).filter(|d| d.is_finite())
}

fn median(mut v: Vec<f64>) -> Option<f64> {
    if v.len() < LEARN_FROM {
        return None;
    }
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied()
}

/// The energy (kWh) a km of rated range takes: the middle of the car's measured charges, else its own factor.
fn per_km(e: &Engine, car: CarId) -> QResult<Option<f64>> {
    let kept = e.memo(car, "charge-per-km", On::Charges, 0, || {
        let shown = super::system::Shown::new(e, car, None)?;
        let mut all = Vec::new();
        super::drives::each::<Charge>(e, car, 0, u64::MAX, None, &shown, false, |ch| {
            if measured(&ch)
                && let (Some(a), Some(km)) = (charges::energy_added_of(&ch).0, range_gain(&ch))
                && km >= LEARN_KM
                && PER_KM.contains(&(a / km))
            {
                all.push(a / km);
            }
            Ok(true)
        })?;
        Ok::<_, QueryError>(median(all))
    })?;
    if kept.is_some() {
        return Ok(*kept);
    }
    // (that one rests on the car's samples: a day of them written again moves it, with no charge changed)
    let own = e.memo(car, "charge-per-km-own", On::All, 0, || {
        let c = super::car_of(e, car)?;
        let rated = super::battery::rated_for_drives(e, &c)?.0;
        Ok::<_, QueryError>(rated.map(|w| w / 1000.0).filter(|k| PER_KM.contains(k)))
    })?;
    Ok(*own)
}

/// Which of a charge's energies [`mended`] worked out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Worked {
    /// From the range it gained.
    pub added: bool,
    /// From its volts and amps.
    pub grid: bool,
}

/// `ch` with its energies put right where the row's own are not the charge's: the grid's first ([`grid_mended`]), as
/// the energy added is judged by it ([`added_mended`]). And which of them were worked out.
pub(crate) fn mended<'a>(e: &Engine, car: CarId, ch: &'a Charge) -> QResult<(Cow<'a, Charge>, Worked)> {
    let mut out = Cow::Borrowed(ch);
    let mut worked = Worked::default();
    if let Some(c) = grid_mended(e, car, ch)? {
        worked.grid = c.energy_used_kwh.is_some();
        out = Cow::Owned(c);
    }
    if let Some(c) = added_mended(e, car, &out)? {
        worked.added = true;
        out = Cow::Owned(c);
    }
    Ok((out, worked))
}

/// The phases a charge says it was on.
fn phases_of(ch: &Charge) -> Option<f64> {
    ch.charger_phases_max.and_then(|p| model::api_phases(f64::from(p)))
}

/// `ch` with another grid energy, where the row's own would take far more power than the charge ever had: an imported
/// charge's volts times amps, and none for a logged one whose volts were the pack's. `None`: the row's own stays.
fn grid_mended(e: &Engine, car: CarId, ch: &Charge) -> QResult<Option<Charge>> {
    let Some(grid) = ch.energy_used_kwh.filter(|g| *g > GRID_JUDGED_KWH) else { return Ok(None) };
    let Some(top) = ch.power_max_kw.filter(|p| p.is_finite() && *p >= 0.0) else { return Ok(None) };
    let hours = ch.end_ms.saturating_sub(ch.start_ms) as f64 / 3_600_000.0;
    if hours <= 0.0 || grid / hours <= top * OVER_POWER + POWER_SLACK_KW || !charges::is_ac(ch) {
        return Ok(None);
    }
    if !ch.source.is_imported() {
        let of_pack = ch.charger_voltage_max_v.is_some_and(|v| v > AC_VOLTS_MOST);
        return Ok(of_pack.then(|| Charge { energy_used_kwh: None, energy_spans: None, ..ch.clone() }));
    }
    // (three phases taken for one would leave a third of the energy)
    let one_phase = ch.charger_voltage_max_v.is_some_and(|v| v > 0.0 && v < ONE_PHASE_VOLTS);
    if phases_of(ch).is_none() && !one_phase {
        return Ok(None);
    }
    // (an energy added that is over the line's too, and fits the grid's, bears the grid's out: the amps read low)
    let added = charges::energy_added_of(ch).0.filter(|a| *a <= grid);
    let most = |k: &f64| *k * OVER_LINE + LINE_SLACK_KWH;
    let line = line_of(e, car, ch)?.filter(|k| grid > most(k) && added.is_none_or(|a| a <= most(k)));
    Ok(line.map(|k| Charge { energy_used_kwh: r(Some(k), 3), ..ch.clone() }))
}

/// `ch` with its energy added worked out from the range it gained where the row's own is missing or not the charge's;
/// `None` where it is the charge's. A charge the car's CAN data measured keeps its own.
fn added_mended(e: &Engine, car: CarId, ch: &Charge) -> QResult<Option<Charge>> {
    let Some(km) = range_gain(ch) else { return Ok(None) };
    let ms = ch.end_ms.saturating_sub(ch.start_ms);
    let most_of = |part: u64| part.saturating_mul(10) >= ms.saturating_mul(9);
    let (own, can) = (charges::energy_added_of(ch).0, has_can(ch));
    let none = own.is_some_and(|a| !can && a < TOO_LITTLE_KWH && km >= 1.5);
    let grid = ch.energy_used_kwh.filter(|g| *g > 0.0);
    // (one its own grid energy bears out is never doubted)
    let doubted = own.is_some_and(|a| !can && grid.is_none_or(|g| a > g));
    // (the power at the wall counted as the pack's: all of it, or the part the car's own data does not cover)
    let wall = ch.source == Source::Live
        && charges::is_ac(ch)
        && own.is_some_and(|a| !can || grid.is_some_and(|g| a / g > AC_EFF_MOST));
    let part = ch.energy_spans.is_some_and(|s| !most_of(s.added_ms) && most_of(s.grid_ms));
    if own.is_some() && !(doubted || none || wall || part) {
        return Ok(None);
    }
    let Some(k) = per_km(e, car)? else { return Ok(None) };
    let worked = (km * k).max(0.0);
    if own.is_some_and(|a| a <= worked * OVER + SLACK_KWH) && !(none || wall || part) {
        return Ok(None);
    }
    let mut ch = ch.clone();
    ch.energy_added_kwh = Some((worked * 1000.0).round() / 1000.0);
    if ch.energy_spans.is_some_and(|s| most_of(s.grid_ms)) {
        ch.energy_spans = None;
    }
    Ok(Some(ch))
}

/// The car's usual charging efficiency (0 to 1), the middle of the charges both energies of which were measured.
#[derive(Debug, Clone, Copy, Default)]
struct Typical {
    ac: Option<f64>,
    dc: Option<f64>,
}

fn typical(e: &Engine, car: CarId) -> QResult<Arc<Typical>> {
    e.memo(car, "charge-typical", On::Charges, 0, || {
        let shown = super::system::Shown::new(e, car, None)?;
        let (mut ac, mut dc) = (Vec::new(), Vec::new());
        super::drives::each::<Charge>(e, car, 0, u64::MAX, None, &shown, false, |ch| {
            if !measured(&ch) {
                return Ok(true);
            }
            if let Some((a, g)) = charges::compared_energies(&ch).filter(|x| x.1 >= LEARN_KWH) {
                ac.push(a / g);
            } else if ch.kind == Some(ChargeKind::Dc) {
                let grid = e.invoice_grid_kwh(car, &ch)?.or(ch.energy_used_kwh).filter(|g| *g >= LEARN_KWH);
                if let Some((a, g)) = charges::dc_compared(ch.kind, ch.energy_added_kwh, grid, true) {
                    dc.push(a / g);
                }
            }
            Ok(true)
        })?;
        Ok::<_, QueryError>(Typical { ac: median(ac), dc: median(dc) })
    })
}

/// The grid energy (kWh) the volts and amps of a charge's readings add up to, over `phases`; `None` where they leave
/// out more than a fifth of its time `ms`, or are a fast charger's.
fn line_kwh(points: &[ChargePoint], ms: u64, phases: f64) -> Option<f64> {
    let read: Vec<(u64, f64, f64)> = points
        .iter()
        .filter_map(|p| Some((p.t_ms, p.voltage_v?, p.current_a?)))
        .filter(|(_, v, a)| v.is_finite() && a.is_finite() && *a >= 0.0)
        .collect();
    if read.iter().any(|x| x.1 > AC_VOLTS_MOST) {
        return None;
    }
    let (mut kwh, mut covered) = (0.0, 0u64);
    for w in read.windows(2) {
        let [(t0, v0, a0), (t1, v1, a1)] = w else { continue };
        let dt = t1.saturating_sub(*t0);
        if dt <= GAP_MS {
            kwh += (v0 * a0 + v1 * a1) / 2.0 / 1000.0 * phases * dt as f64 / 3_600_000.0;
            covered += dt;
        }
    }
    (covered.saturating_mul(5) >= ms.saturating_mul(4) && kwh > 0.0).then_some(kwh)
}

/// The name a charge's [`line_kwh`] is kept under, in memory and in the key/value store.
const LINE: &str = "ac-line-energy";

#[derive(serde::Serialize, serde::Deserialize)]
struct KeptLine(#[serde(with = "super::dayparts::exact_opt")] Option<f64>);

/// [`line_kwh`] of an imported charge, read from its curve again only once that changed.
fn line_of(e: &Engine, car: CarId, ch: &Charge) -> QResult<Option<f64>> {
    let stamps =
        e.memo(car, "ac-line-stamps", On::Imported, 0, || Ok::<_, QueryError>(Mutex::new(CurveStamps::default())))?;
    let stamp = stamps.lock().unwrap_or_else(PoisonError::into_inner).of(e, car, ch)?;
    let key = super::dayparts::key_of(&[&ch.source, &ch.id]);
    if let Some(k) = e.grouped::<Option<f64>>(car, LINE, key, stamp) {
        return Ok(*k);
    }
    let kv_key = format!("car/{car}/{LINE}/{key}");
    let k = if let Some(KeptLine(k)) = super::dayparts::read_kept(e, &kv_key, stamp) {
        k
    } else {
        // (points that can't be read give none, never an error for the whole list; tried again next time)
        let Ok(points) = costs::curve_of(e, car, ch) else { return Ok(None) };
        let phases = phases_of(ch).unwrap_or(1.0);
        let k = line_kwh(&points, ch.end_ms.saturating_sub(ch.start_ms), phases);
        super::dayparts::write_kept(e, &kv_key, stamp, &KeptLine(k));
        k
    };
    e.keep_grouped(car, LINE, key, stamp, Arc::new(k), std::mem::size_of::<Option<f64>>() + 64);
    Ok(k)
}

/// Says a charge's energy added was worked out ([`mended`]), and its efficiency with it.
pub(crate) fn say_worked(v: &mut ChargeView) {
    v.energy_note = Some(WORKED_NOTE.into());
    if v.efficiency_basis == Some("car") {
        v.efficiency_basis = Some("estimated");
    }
}

/// Says a charge's grid energy was worked out from its volts and amps ([`grid_mended`]), and its efficiency with it.
pub(crate) fn say_grid_worked(v: &mut ChargeView) {
    v.energy_grid_source = Some("estimated");
    if v.efficiency_basis == Some("car") {
        v.efficiency_basis = Some("estimated");
    }
}

/// Gives a finished charge still without an efficiency the best there is: over its volts times amps (`estimated`),
/// 0 % where it only ran the car (heating), else the car's typical one (`typical`: no losses, in no total). One too
/// short for any says so (`too_short`).
pub(crate) fn finish(e: &Engine, car: CarId, ch: &Charge, v: &mut ChargeView) -> QResult<()> {
    if v.flags.in_progress || v.efficiency_pct.is_some() {
        return Ok(());
    }
    let dc = v.kind == Some("dc");
    let mut worked = v.energy_note.is_some() || v.energy_grid_source == Some("estimated");
    if !dc && ch.source.is_imported() && matches!(v.energy_grid_source, None | Some("measured")) {
        let has = v.energy_grid_kwh.unwrap_or(0.0);
        let line = line_of(e, car, ch)?.filter(|k| *k >= TOO_LITTLE_KWH && *k > has);
        // (over a grid energy of the row's own only where that makes the two fit)
        if let Some(k) = line.filter(|k| has <= 0.0 || v.energy_added_kwh.is_some_and(|a| a <= *k)) {
            v.energy_grid_kwh = r(Some(k), 3);
            v.energy_grid_source = Some("estimated");
            worked = true;
        }
    }
    let ac = v.kind == Some("ac") || v.kind.is_none() && v.energy_grid_source == Some("estimated");
    let (added, grid) = (v.energy_added_kwh, v.energy_grid_kwh);
    if ac
        && ch.energy_spans.is_none()
        && let (Some(a), Some(g)) = (added, grid)
        && g >= TOO_LITTLE_KWH
        && (0.0..=g).contains(&a)
    {
        v.losses_kwh = r(Some(g - a), 3);
        v.efficiency_pct = r(Some(a / g * 100.0), 1);
        v.efficiency_basis = Some(if worked { "estimated" } else { "car" });
        v.efficiency_note = None;
        return Ok(());
    }
    let little = |k: Option<f64>| k.unwrap_or(0.0) < TOO_LITTLE_KWH;
    if little(added) && little(grid) && (v.charging_ms < TOO_SHORT_MS || added.or(grid).is_some()) {
        v.efficiency_basis = Some("too_short");
        v.efficiency_note = Some(TOO_SHORT_NOTE.into());
        return Ok(());
    }
    let usual = match v.kind {
        Some("ac") => typical(e, car)?.ac,
        Some("dc") => typical(e, car)?.dc,
        _ => None,
    };
    if let Some(t) = usual {
        v.efficiency_pct = r(Some(t * 100.0), 1);
        v.efficiency_basis = Some("typical");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn points(n: u64, volts: f64, amps: f64) -> Vec<ChargePoint> {
        (0..=n)
            .map(|i| ChargePoint {
                t_ms: i * 60_000,
                power_kw: Some(0.0),
                voltage_v: Some(volts),
                current_a: Some(amps),
                ..ChargePoint::default()
            })
            .collect()
    }

    #[test]
    fn the_line_energy_is_volts_times_amps_times_phases() {
        let p = points(60, 240.0, 40.0);
        assert!((line_kwh(&p, 3_600_000, 1.0).unwrap() - 9.6).abs() < 1e-9);
        assert!((line_kwh(&p, 3_600_000, 3.0).unwrap() - 28.8).abs() < 1e-9);
        // readings of a third of the charge, a fast charger's volts, and no amps say nothing
        assert_eq!(line_kwh(&p, 3 * 3_600_000, 1.0), None);
        assert_eq!(line_kwh(&points(60, 400.0, 40.0), 3_600_000, 1.0), None);
        assert_eq!(line_kwh(&points(60, 240.0, 0.0), 3_600_000, 1.0), None);
    }
}
