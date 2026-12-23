//! A charge's two energies put right when they are read, so that its efficiency can be shown.
//!
//! What a row holds is not always what the charge did: the Tesla API, TeslaFi and TeslaMate give the power at the
//! wall, which a charge logged without the car's own CAN data has as its energy added; a brief top-up can hold the
//! counter of the charge before it, or none; TeslaFi's power can be 0 kW throughout while its volts and amps are
//! right. Worked out when read and never stored, so every charge already kept is right once the update is in.
//!
//! - **Energy added** ([`mended`]): where the row's own is missing or cannot be, the rated range the charge gained
//!   times the energy a km of range takes in this car, learnt from its measured charges ([`per_km`]).
//!   An import's that missed most of a charge read only in part ([`added_missed`]) too.
//! - **Grid energy** ([`finish`]): an imported AC charge's volts times amps, where its own is missing or too low. Where
//!   its own is far more than its power and its time allow ([`grid_mended`]), its volts times amps too.
//! - **Grid energy** ([`grid_judged`]): an imported one that cannot be right by what went into the battery (far over it,
//!   or TeslaFi's under it) gives way to what the charge's curve adds up to where that fits, else to none, with a note.
//! - **Top power** ([`top_worked`]): of an imported charge that says 0 kW, the most its volts times amps were, else none.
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
pub(crate) const LEARN_KWH: f64 = 5.0;
pub(crate) const LEARN_FROM: usize = 3;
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

/// An imported grid energy that leaves under half of it in the battery ([`charges::DC_EFF_MIN`]) is doubted only from
/// this much more (kWh) on: a short top-up warms the battery with most of what it takes.
const FAR_OVER_KWH: f64 = 5.0;
/// What an AC charge can take for heating beside what goes in: all a line gives for the first hours (a frozen battery,
/// a cold cabin), then this much (kW).
const HEAT_FIRST_H: f64 = 2.0;
const HEAT_KW: f64 = 3.5;
/// TeslaFi's grid energy is less than what went in from this many times it, and [`SHORT_SLACK_KWH`] more, on: its
/// power is in whole kW, a reading a minute.
const SHORT_OF: f64 = 1.05;
const SHORT_SLACK_KWH: f64 = 0.3;
/// The energy (kWh) a % of any car's battery takes, and the slack for a % in whole steps, where no range says it.
pub(crate) const PER_PCT: std::ops::RangeInclusive<f64> = 0.45..=1.5;
const PCT_SLACK_KWH: f64 = 1.5;
/// The most (kW) a reading in whole kW leaves out.
const WHOLE_KW: f64 = 0.5;
/// The phases are told from the energy added only where one phase's volts times amps are this much (kWh), and one only
/// where at least this share of that went in.
const PHASES_FROM_KWH: f64 = 3.0;
const ONE_PHASE_SHARE: f64 = 0.7;
/// A top power under this (kW) would show as 0.
const TOP_LEAST_KW: f64 = 0.05;

const WORKED_NOTE: &str = "Worked out from the range the charge added: what was recorded for this charge is not the \
                           energy that went into the battery.";
const TOO_SHORT_NOTE: &str = "Too short, or too little energy, to work out an efficiency.";
const FAR_OVER_NOTE: &str = "The energy from the grid recorded for this charge is far more than it can have taken for \
                             what went into the battery, and its readings give no better figure, so it is not shown \
                             or counted.";
const SHORT_NOTE: &str = "The energy from the grid recorded for this charge is less than what went into the battery \
                          (readings of it are missing), and its readings give no better figure, so it is not shown or \
                          counted.";

/// Whether the car's own CAN data is part of a logged charge.
pub(crate) fn has_can(ch: &Charge) -> bool {
    ch.source == Source::Live && (ch.inputs.is_empty() || ch.inputs.iter().any(|i| i == Input::Smo))
}

/// Whether a charge's energies were measured, so that others may be judged by them.
pub(crate) fn measured(ch: &Charge) -> bool {
    ch.source.is_imported() || has_can(ch)
}

fn range_gain(ch: &Charge) -> Option<f64> {
    ch.end_range_km.zip(ch.start_range_km).map(|(b, a)| b - a).filter(|d| d.is_finite())
}

/// The middle of `v`, of [`LEARN_FROM`] or more.
pub(crate) fn median(mut v: Vec<f64>) -> Option<f64> {
    if v.len() < LEARN_FROM {
        return None;
    }
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied()
}

/// The energy (kWh) a km of rated range takes: the middle of the car's measured charges, else its own factor.
pub(crate) fn per_km(e: &Engine, car: CarId) -> QResult<Option<f64>> {
    // (a drive written may change which of two imports' charges are shown: [`super::lone`])
    let kept = e.memo(car, "charge-per-km", On::Rows, 0, || {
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
    /// As the import's own missed most of it ([`added_missed`]): it says nothing of the pack's capacity.
    pub added_missed: bool,
    /// From its curve: its volts and amps, or its charging power.
    pub grid: bool,
    /// Why the row's own grid energy was left out with none in its place ([`grid_judged`]).
    pub grid_gone: Option<&'static str>,
}

/// `ch` with its energies put right where the row's own are not the charge's: the grid's first ([`grid_mended`]), as
/// the energy added is judged by it ([`added_mended`]), then the grid's by what went into the battery
/// ([`grid_judged`]). And which of them were worked out.
pub(crate) fn mended<'a>(e: &Engine, car: CarId, ch: &'a Charge) -> QResult<(Cow<'a, Charge>, Worked)> {
    let mut out = Cow::Borrowed(ch);
    let mut worked = Worked::default();
    if let Some(c) = grid_mended(e, car, ch)? {
        worked.grid = c.energy_used_kwh.is_some();
        out = Cow::Owned(c);
    }
    if let Some((c, missed)) = added_mended(e, car, &out)? {
        (worked.added, worked.added_missed) = (true, missed);
        out = Cow::Owned(c);
    }
    if let Some((c, gone)) = grid_judged(e, car, &out, worked.added)? {
        (worked.grid, worked.grid_gone) = (gone.is_none(), gone);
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

/// Whether a grid energy is less than what went into the battery by more than whole kW and minutes explain.
fn short_of(grid: f64, added: f64) -> bool {
    added > grid * SHORT_OF + SHORT_SLACK_KWH
}

/// Whether a grid energy is far over what went into the battery.
fn far_over(grid: f64, added: f64) -> bool {
    added < grid * charges::DC_EFF_MIN && grid - added > FAR_OVER_KWH
}

/// The most (kWh) an AC charge of `ms` can have taken for heating the battery and the cabin, beside what went in.
fn heat_most(ms: u64) -> f64 {
    let hours = ms as f64 / 3_600_000.0;
    let first = hours.min(HEAT_FIRST_H);
    first * model::charge_kind::AC_MAX_KW + (hours - first) * HEAT_KW
}

/// The least and the most (kWh) that can have gone in by the range the charge gained, or else by its %; `None`:
/// neither tells.
fn can_have_added(e: &Engine, car: CarId, ch: &Charge) -> QResult<Option<(f64, f64)>> {
    if let Some(km) = range_gain(ch)
        && let Some(k) = per_km(e, car)?
    {
        let takes = (km * k).max(0.0);
        return Ok(Some((takes / OVER - SLACK_KWH, takes * OVER + SLACK_KWH)));
    }
    Ok(pct_gain(ch).map(|up| (up * PER_PCT.start() - PCT_SLACK_KWH, up * PER_PCT.end() + PCT_SLACK_KWH)))
}

/// The % a charge added (0 where it lost some).
fn pct_gain(ch: &Charge) -> Option<f64> {
    ch.end_soc.zip(ch.start_soc).map(|(b, a)| (b - a).max(0.0)).filter(|up| up.is_finite())
}

/// An imported charge with another grid energy, or none and why, where its own cannot be right by what went into the
/// battery: far over it ([`far_over`]), where no heating explains it, or its curve says less; or, as TeslaFi's power is
/// added up only while its polls go on, less than it. What its curve adds up to takes its place where that fits.
/// An energy added that the range or % gained contradicts is no reason to keep a grid energy far over all that can have
/// gone in: that is judged by the most they allow, and the curve by the least. `None`: the row's own stays, as it does
/// where neither range nor % tells, and TeslaFi's too small one where they do not bear the energy added out.
/// `by_range`: the energy added was itself worked out from the range ([`added_mended`]).
fn grid_judged(e: &Engine, car: CarId, ch: &Charge, by_range: bool) -> QResult<Option<(Charge, Option<&'static str>)>> {
    if !ch.source.is_imported() {
        return Ok(None);
    }
    let Some(grid) = ch.energy_used_kwh.filter(|g| *g > 0.0) else { return Ok(None) };
    let Some(added) = charges::energy_added_of(ch).0.filter(|a| *a >= 0.0) else { return Ok(None) };
    // (one worked out from the range may be a good deal too much: a grid energy a little under it is no proof)
    let least = if by_range { added / OVER } else { added };
    let short = ch.source == Source::Teslafi && short_of(grid, least);
    if !short && !far_over(grid, added) {
        return Ok(None);
    }
    let went_in = match can_have_added(e, car, ch)? {
        Some((lo, hi)) if (lo..=hi).contains(&added) => (added, added),
        // (one TeslaFi added up to less than went in is wrong unless what went in is seen to be)
        None if short => (added, added),
        None => return Ok(None),
        Some(_) if short => return Ok(None),
        // (more than the range took, as where the car ran on the charge: that much did go in)
        Some((_, hi)) if added > hi => (added, added),
        Some((lo, hi)) => (lo, hi),
    };
    if !short && !far_over(grid, went_in.1) {
        return Ok(None);
    }
    let ms = ch.end_ms.saturating_sub(ch.start_ms);
    let seen = seen_of(e, car, ch)?;
    let better = if short {
        seen.line(ms).map(|k| k * phases_of(ch).unwrap_or(1.0)).filter(|k| *k >= added)
    } else {
        let dc = charges::kind_of(ch, &e.places()).kind == Some(ChargeKind::Dc);
        match judged_over(dc, ms, grid, went_in, &seen, phases_told(ch, &seen)) {
            Judged::Own => return Ok(None),
            Judged::Worked(k) => Some(k),
            Judged::Gone => None,
        }
    };
    let gone = better.is_none().then_some(if short { SHORT_NOTE } else { FAR_OVER_NOTE });
    Ok(Some((Charge { energy_used_kwh: r(better, 3), ..ch.clone() }, gone)))
}

/// What a grid energy far over the energy added gives way to.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Judged {
    /// It stays.
    Own,
    /// What the curve adds up to (kWh).
    Worked(f64),
    /// Nothing better is known.
    Gone,
}

/// Judges a `grid` energy far over what went in (the least and the most that can have: the energy added, where that is
/// borne out), by the curve of a charge of `ms`. On DC it is never right. On AC
/// (or where the kind is not known) heating can have taken it: it stays, unless that is more than any heating takes
/// ([`heat_most`]), or the curve covers the charge and says far less. A curve with gaps, which are what an import
/// counts too much for (its last power, times the hours nothing was read), tells only where the time it covers accounts
/// for all that went in; and heating is then believed for that time alone.
fn judged_over(dc: bool, ms: u64, grid: f64, went_in: (f64, f64), seen: &Seen, phases: Option<f64>) -> Judged {
    let (least, most) = went_in;
    // (what it adds up to, the most that can be with what rounding took, and the time it covers)
    let line = phases.filter(|_| !dc).zip(seen.line_kwh).map(|(p, k)| (k * p, k * p, seen.line_ms));
    let rounded = seen.power_ms as f64 / 3_600_000.0 * WHOLE_KW;
    let power = seen.power_kwh.map(|k| (k, k + rounded, seen.power_ms));
    let sums: Vec<(f64, f64, u64)> = line.into_iter().chain(power).collect();
    let heated = if seen.in_part(ms) { seen.read_ms() } else { ms };
    let room = if dc { 0.0 } else { heat_most(heated).max(FAR_OVER_KWH) };
    let fits = |k: f64| k >= least && if dc { most >= k * charges::DC_EFF_MIN } else { k - most <= room };
    let explained = !dc && grid - most <= room;
    if explained && sums.iter().any(|s| covers(s.2, ms) && grid <= s.1 * OVER_LINE + LINE_SLACK_KWH) {
        return Judged::Own;
    }
    if let Some(s) = sums.iter().find(|s| covers(s.2, ms) && fits(s.0)) {
        return Judged::Worked(s.0);
    }
    if explained {
        return Judged::Own;
    }
    sums.iter().find(|s| fits(s.0) && most >= s.0 * charges::DC_EFF_MIN).map_or(Judged::Gone, |s| Judged::Worked(s.0))
}

/// The phases an imported AC charge was on, where it says so or its volts do.
fn phases_told(ch: &Charge, seen: &Seen) -> Option<f64> {
    let volts = ch.charger_voltage_max_v.or(seen.volts_top_v);
    phases_of(ch).or_else(|| volts.is_some_and(|v| v > 0.0 && v < ONE_PHASE_VOLTS).then_some(1.0))
}

/// The phases a charge was on by its energy added over what one phase's volts and amps add up to: one where that much
/// fits one alone, three where two would not do. `None` for one that fits more than one count, or too small to tell.
fn phases_by_energy(one: f64, added: f64) -> Option<f64> {
    let share = added / one;
    if one < PHASES_FROM_KWH || !share.is_finite() {
        None
    } else if (ONE_PHASE_SHARE..=1.0).contains(&share) {
        Some(1.0)
    } else {
        (share > 2.0 && share <= 3.0).then_some(3.0)
    }
}

/// The top power (kW) of an imported charge that says 0 kW though energy went in (TeslaFi's power can be 0
/// throughout): the most its volts times its amps were, on AC, so at the wall and not into the pack. `Some(None)`
/// where that is not known (a fast charger, no volts and amps, phases nothing tells, or less than its average power):
/// never 0, never a guess. `None`: the row's own stays.
pub(crate) fn top_worked(
    e: &Engine,
    car: CarId,
    ch: &Charge,
    kind: Option<ChargeKind>,
) -> QResult<Option<Option<f64>>> {
    if !ch.source.is_imported() || !ch.power_max_kw.is_some_and(|p| p <= 0.0) {
        return Ok(None);
    }
    let Some(added) = charges::energy_added_of(ch).0.filter(|a| *a >= TOO_LITTLE_KWH) else { return Ok(None) };
    if kind == Some(ChargeKind::Dc) {
        return Ok(Some(None));
    }
    let seen = seen_of(e, car, ch)?;
    let ms = ch.end_ms.saturating_sub(ch.start_ms);
    let phases = phases_told(ch, &seen).or_else(|| phases_by_energy(seen.line(ms)?, added));
    let hours = ms as f64 / 3_600_000.0;
    let top = phases.zip(seen.line_top_kw).map(|(p, kw)| kw * p).filter(|kw| {
        (TOP_LEAST_KW..=model::charge_kind::DC_MIN_KW).contains(kw)
            && added <= (kw * SHORT_OF + SHORT_SLACK_KWH) * hours
    });
    Ok(Some(top))
}

/// `ch` with its energy added worked out from the range it gained where the row's own is missing or not the charge's;
/// `None` where it is the charge's. A charge the car's CAN data measured keeps its own. And whether it is as an import
/// missed most of it ([`added_missed`]).
fn added_mended(e: &Engine, car: CarId, ch: &Charge) -> QResult<Option<(Charge, bool)>> {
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
    let maybe_missed = !(doubted || none) && own.is_some_and(|a| pct_says_more(ch, a));
    if own.is_some() && !(doubted || none || wall || part || maybe_missed) {
        return Ok(None);
    }
    let Some(k) = per_km(e, car)? else { return Ok(None) };
    let worked = (km * k).max(0.0);
    let missed = match own.filter(|_| maybe_missed) {
        Some(a) => added_missed(e, car, ch, a, worked)?,
        None => false,
    };
    if own.is_some_and(|a| maybe_missed || a <= worked * OVER + SLACK_KWH) && !(none || wall || part || missed) {
        return Ok(None);
    }
    let mut ch = ch.clone();
    ch.energy_added_kwh = Some((worked * 1000.0).round() / 1000.0);
    if ch.energy_spans.is_some_and(|s| most_of(s.grid_ms)) {
        ch.energy_spans = None;
    }
    Ok(Some((ch, missed)))
}

/// Whether an import's energy added (`own`) is far less than the % it gained takes.
fn pct_says_more(ch: &Charge, own: f64) -> bool {
    ch.source.is_imported() && pct_gain(ch).is_some_and(|up| own < up * PER_PCT.start() - PCT_SLACK_KWH)
}

/// Whether an import's energy added (`own`, [`pct_says_more`]) left out most of what went in: its curve has readings of
/// only part of the charge, and the range too (which takes `worked`) says far more, as its grid energy does.
fn added_missed(e: &Engine, car: CarId, ch: &Charge, own: f64, worked: f64) -> QResult<bool> {
    let far_under = own + SLACK_KWH < worked / OVER && ch.energy_used_kwh.is_some_and(|g| g >= worked);
    Ok(far_under && seen_of(e, car, ch)?.in_part(ch.end_ms.saturating_sub(ch.start_ms)))
}

/// The car's usual charging efficiency (0 to 1), the middle of the charges both energies of which were measured.
#[derive(Debug, Clone, Copy, Default)]
struct Typical {
    ac: Option<f64>,
    dc: Option<f64>,
}

fn typical(e: &Engine, car: CarId) -> QResult<Arc<Typical>> {
    e.memo(car, "charge-typical", On::Rows, 0, || {
        let shown = super::system::Shown::new(e, car, None)?;
        let (mut ac, mut dc) = (Vec::new(), Vec::new());
        super::drives::each::<Charge>(e, car, 0, u64::MAX, None, &shown, false, |ch| {
            match measured_efficiency(e, car, &ch)? {
                Some((ChargeKind::Ac, x)) => ac.push(x),
                Some((ChargeKind::Dc, x)) => dc.push(x),
                None => {}
            }
            Ok(true)
        })?;
        Ok::<_, QueryError>(Typical { ac: median(ac), dc: median(dc) })
    })
}

/// The efficiency (0 to 1) of a charge both energies of which were measured, for others to be judged by; else `None`.
pub(crate) fn measured_efficiency(e: &Engine, car: CarId, ch: &Charge) -> QResult<Option<(ChargeKind, f64)>> {
    if !measured(ch) {
        return Ok(None);
    }
    // (an import's grid energy far over what went in, by the row alone, is no usual one, right or not)
    let own = charges::energy_added_of(ch).0.zip(ch.energy_used_kwh);
    if ch.source.is_imported() && own.is_some_and(|(a, g)| far_over(g, a)) {
        return Ok(None);
    }
    if let Some((a, g)) = charges::compared_energies(ch).filter(|x| x.1 >= LEARN_KWH) {
        return Ok(Some((ChargeKind::Ac, a / g)));
    }
    if ch.kind != Some(ChargeKind::Dc) {
        return Ok(None);
    }
    let grid = e.invoice_grid_kwh(car, ch)?.or(ch.energy_used_kwh).filter(|g| *g >= LEARN_KWH);
    Ok(charges::dc_compared(ch.kind, ch.energy_added_kwh, grid, true).map(|(a, g)| (ChargeKind::Dc, a / g)))
}

/// Whether readings that cover `part` ms leave out no more than a fifth of a charge of `ms`.
fn covers(part: u64, ms: u64) -> bool {
    part.saturating_mul(5) >= ms.saturating_mul(4)
}

/// What the readings of a charge's curve add up to, the time between two too far apart ([`GAP_MS`]) left out.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct Seen {
    /// The volts times the amps of one phase (kWh); none of a fast charger's, whose volts are the pack's.
    #[serde(with = "super::dayparts::exact_opt")]
    line_kwh: Option<f64>,
    line_ms: u64,
    #[serde(with = "super::dayparts::exact_opt")]
    line_top_kw: Option<f64>,
    #[serde(with = "super::dayparts::exact_opt")]
    volts_top_v: Option<f64>,
    /// The charging power (kWh); none where it is 0 kW throughout.
    #[serde(with = "super::dayparts::exact_opt")]
    power_kwh: Option<f64>,
    power_ms: u64,
}

impl Seen {
    fn of(points: &[ChargePoint]) -> Seen {
        let read: Vec<(u64, f64, f64)> = points
            .iter()
            .filter_map(|p| Some((p.t_ms, p.voltage_v?, p.current_a?)))
            .filter(|(_, v, a)| v.is_finite() && a.is_finite() && *a >= 0.0)
            .collect();
        let volts_top_v = read.iter().map(|x| x.1).reduce(f64::max);
        let of_pack = volts_top_v.is_some_and(|v| v > AC_VOLTS_MOST);
        let line: Vec<(u64, f64)> = read.iter().filter(|_| !of_pack).map(|(t, v, a)| (*t, v * a / 1000.0)).collect();
        let power: Vec<(u64, f64)> =
            points.iter().filter_map(|p| Some((p.t_ms, p.power_kw.filter(|k| k.is_finite() && *k >= 0.0)?))).collect();
        let ((line_kwh, line_ms), (power_kwh, power_ms)) = (added_up(&line), added_up(&power));
        Seen {
            line_kwh,
            line_ms,
            line_top_kw: line.iter().map(|x| x.1).reduce(f64::max),
            volts_top_v,
            power_kwh,
            power_ms,
        }
    }

    /// The time the readings cover.
    fn read_ms(&self) -> u64 {
        self.line_ms.max(self.power_ms)
    }

    /// Whether there are readings, and of only part of a charge of `ms`.
    fn in_part(&self, ms: u64) -> bool {
        self.read_ms() > 0 && !covers(self.read_ms(), ms)
    }

    /// One phase's volts times amps (kWh), where the readings cover four fifths of a charge of `ms`.
    fn line(&self, ms: u64) -> Option<f64> {
        self.line_kwh.filter(|_| covers(self.line_ms, ms))
    }
}

/// The energy (kWh, where there is any) readings of a power (kW) add up to, and the time (ms) they cover.
fn added_up(read: &[(u64, f64)]) -> (Option<f64>, u64) {
    let (mut kwh, mut covered) = (0.0, 0u64);
    for w in read.windows(2) {
        let [(t0, a), (t1, b)] = w else { continue };
        let dt = t1.saturating_sub(*t0);
        if dt <= GAP_MS {
            kwh += (a + b) / 2.0 * dt as f64 / 3_600_000.0;
            covered += dt;
        }
    }
    (Some(kwh).filter(|k| *k > 0.0), covered)
}

/// The name what a charge's curve adds up to ([`Seen`]) is kept under, in memory and in the key/value store.
const SEEN: &str = "curve-sums";

/// [`Seen`] of an imported charge, read from its curve again only once that changed.
fn seen_of(e: &Engine, car: CarId, ch: &Charge) -> QResult<Arc<Seen>> {
    let stamps =
        e.memo(car, "curve-sums-stamps", On::Imported, 0, || Ok::<_, QueryError>(Mutex::new(CurveStamps::default())))?;
    let stamp = stamps.lock().unwrap_or_else(PoisonError::into_inner).of(e, car, ch)?;
    let key = super::dayparts::key_of(&[&ch.source, &ch.id]);
    if let Some(s) = e.grouped::<Seen>(car, SEEN, key, stamp) {
        return Ok(s);
    }
    let kv_key = format!("car/{car}/{SEEN}/{key}");
    let seen = if let Some(s) = super::dayparts::read_kept::<Seen>(e, &kv_key, stamp) {
        s
    } else {
        // (points that can't be read tell nothing, never an error for the whole list; tried again next time)
        let Ok(points) = costs::curve_of(e, car, ch) else { return Ok(Arc::default()) };
        let s = Seen::of(&points);
        super::dayparts::write_kept(e, &kv_key, stamp, &s);
        s
    };
    let seen = Arc::new(seen);
    e.keep_grouped(car, SEEN, key, stamp, seen.clone(), std::mem::size_of::<Seen>() + 64);
    Ok(seen)
}

/// The grid energy (kWh) the volts and amps of an imported charge's curve add up to, over its phases (one where
/// nothing says); `None` where they leave out more than a fifth of its time, or are a fast charger's.
fn line_of(e: &Engine, car: CarId, ch: &Charge) -> QResult<Option<f64>> {
    let ms = ch.end_ms.saturating_sub(ch.start_ms);
    Ok(seen_of(e, car, ch)?.line(ms).map(|k| k * phases_of(ch).unwrap_or(1.0)))
}

/// The volts times amps an imported charge not on a fast charger shows as its grid energy: where its own (`grid`) is
/// missing, or below the energy `added` that they fit.
fn line_in_place(e: &Engine, car: CarId, ch: &Charge, added: Option<f64>, grid: Option<f64>) -> QResult<Option<f64>> {
    if !ch.source.is_imported() {
        return Ok(None);
    }
    let has = grid.unwrap_or(0.0);
    let line = line_of(e, car, ch)?.filter(|k| *k >= TOO_LITTLE_KWH && *k > has);
    // (over a grid energy of the row's own only where that makes the two fit; with none, never one that is less than what
    // went in, as one phase's of three is)
    let line = line.filter(|k| match added {
        Some(a) if has > 0.0 => a <= *k,
        Some(a) => !short_of(*k, a),
        None => has <= 0.0,
    });
    Ok(r(line, 3))
}

/// The grid energy (kWh) the page of `ch` ([`mended`], its grid energy not worked out there) puts in place of its own
/// ([`finish`]); `None` where that stays.
pub(crate) fn page_grid(e: &Engine, car: CarId, ch: &Charge) -> QResult<Option<f64>> {
    if !ch.source.is_imported()
        || charges::kind_of(ch, &e.places()).kind == Some(ChargeKind::Dc)
        || charges::compared_energies(ch).is_some()
    {
        return Ok(None);
    }
    line_in_place(e, car, ch, r(charges::energy_added_of(ch).0, 3), r(ch.energy_used_kwh, 3))
}

/// `ch` ([`mended`]) with the grid energy its page works out for it ([`page_grid`]), as its place's price is over it;
/// `None` where it works out none, or one below the energy added (the amps read low: it cannot be the wall's).
pub(crate) fn at_the_wall(e: &Engine, car: CarId, ch: &Charge) -> QResult<Option<Charge>> {
    let added = r(charges::energy_added_of(ch).0, 3);
    let line = page_grid(e, car, ch)?.filter(|k| added.is_none_or(|a| a <= *k));
    Ok(line.map(|k| Charge { energy_used_kwh: Some(k), ..ch.clone() }))
}

/// Says a charge's energy added was worked out ([`mended`]), and its efficiency with it.
pub(crate) fn say_worked(v: &mut ChargeView) {
    v.energy_note = Some(WORKED_NOTE.into());
    if v.efficiency_basis == Some("car") {
        v.efficiency_basis = Some("estimated");
    }
}

/// Says a charge's grid energy was worked out from its curve ([`grid_mended`], [`grid_judged`]), and its efficiency with
/// it.
pub(crate) fn say_grid_worked(v: &mut ChargeView) {
    v.energy_grid_source = Some("estimated");
    if matches!(v.efficiency_basis, Some("car" | "imported")) {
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
    // (nor where its curve was found to give no better figure than one that cannot be right)
    if !dc
        && v.energy_grid_note.is_none()
        && matches!(v.energy_grid_source, None | Some("measured"))
        && let Some(k) = line_in_place(e, car, ch, v.energy_added_kwh, v.energy_grid_kwh)?
    {
        v.energy_grid_kwh = Some(k);
        v.energy_grid_source = Some("estimated");
        worked = true;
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
    if little(added) && little(grid) && (v.charging_ms.unwrap_or(0) < TOO_SHORT_MS || added.or(grid).is_some()) {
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
        let line = |p: &[ChargePoint], ms: u64| Seen::of(p).line(ms);
        let p = points(60, 240.0, 40.0);
        assert!((line(&p, 3_600_000).unwrap() - 9.6).abs() < 1e-9);
        assert!((Seen::of(&p).line_top_kw.unwrap() - 9.6).abs() < 1e-9);
        // readings of a third of the charge, a fast charger's volts, and no amps say nothing
        assert_eq!(line(&p, 3 * 3_600_000), None);
        assert_eq!(line(&points(60, 400.0, 40.0), 3_600_000), None);
        assert_eq!(line(&points(60, 240.0, 0.0), 3_600_000), None);
    }

    #[test]
    fn what_a_curve_adds_up_to_is_kept_whole() {
        let s = Seen { power_kwh: Some(0.1 + 0.2), power_ms: 7, ..Seen::of(&points(9, 231.7, 13.3)) };
        let kept: Seen = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(kept, s);
    }

    /// A curve whose power, in whole kW, adds up to `kwh` over `hours`.
    fn power(kwh: f64, hours: u64) -> Seen {
        Seen { power_kwh: Some(kwh), power_ms: hours * 3_600_000, ..Seen::default() }
    }

    #[test]
    fn a_grid_energy_far_over_the_energy_added_is_judged_by_the_curve() {
        const H: u64 = 3_600_000;
        let none = Seen::default();
        let judged_over = |dc: bool, ms: u64, grid: f64, added: f64, seen: &Seen, phases: Option<f64>| {
            super::judged_over(dc, ms, grid, (added, added), seen, phases)
        };
        // a fast charge: never right; the curve where it fits what went in, gaps left out, else nothing
        assert_eq!(judged_over(true, H, 210.0, 24.0, &none, None), Judged::Gone);
        assert_eq!(judged_over(true, 3 * H, 210.0, 24.0, &power(26.0, 1), None), Judged::Worked(26.0));
        assert_eq!(judged_over(true, 3 * H, 210.0, 24.0, &power(12.0, 1), None), Judged::Gone);
        assert_eq!(judged_over(true, H, 210.0, 24.0, &power(205.0, 1), None), Judged::Gone);
        // AC, or no known kind: ten hours of warming a cold car can take it, twenty times that not
        assert_eq!(judged_over(false, 10 * H, 30.0, 3.0, &none, None), Judged::Own);
        assert_eq!(judged_over(false, 10 * H, 300.0, 3.0, &none, None), Judged::Gone);
        // the curve bears it out, or covers the charge and says far less
        assert_eq!(judged_over(false, 10 * H, 30.0, 3.0, &power(28.0, 10), None), Judged::Own);
        assert_eq!(judged_over(false, 10 * H, 30.0, 3.0, &power(5.0, 10), None), Judged::Worked(5.0));
        // a slow socket's 1.4 kW read as 1: no proof against it
        assert_eq!(judged_over(false, 10 * H, 14.0, 6.0, &power(10.0, 10), None), Judged::Own);
        // amps that read less than went in prove nothing
        assert_eq!(judged_over(false, 10 * H, 30.0, 3.0, &power(1.0, 10), None), Judged::Own);
        // volts and amps count only with phases known
        let line = Seen { line_kwh: Some(4.0), line_ms: 10 * H, ..Seen::default() };
        assert_eq!(judged_over(false, 10 * H, 30.0, 3.0, &line, None), Judged::Own);
        assert_eq!(judged_over(false, 10 * H, 30.0, 3.0, &line, Some(1.0)), Judged::Worked(4.0));
        // a curve stuck at full power for longer than any heating is no better
        assert_eq!(judged_over(false, 30 * H, 320.0, 5.0, &power(310.0, 30), None), Judged::Gone);
    }

    /// Heating is believed for the time that was read; with no reading at all, for the whole charge.
    #[test]
    fn hours_nothing_was_read_in_explain_no_grid_energy() {
        const H: u64 = 3_600_000;
        let of = |seen: &Seen| judged_over(false, 30 * H, 120.0, (5.0, 5.0), seen, None);
        assert_eq!(of(&Seen::default()), Judged::Own);
        assert_eq!(of(&power(4.0, 1)), Judged::Gone);
        assert_eq!(of(&power(90.0, 28)), Judged::Own);
        // the curve is judged by the least that can have gone in, the grid energy by the most
        assert_eq!(judged_over(false, 20 * H, 200.0, (18.0, 32.0), &power(26.0, 20), None), Judged::Worked(26.0));
        assert_eq!(judged_over(false, 20 * H, 200.0, (18.0, 32.0), &power(12.0, 20), None), Judged::Gone);
    }

    #[test]
    fn the_phases_are_told_only_where_one_count_fits() {
        assert_eq!(phases_by_energy(10.0, 9.1), Some(1.0));
        assert_eq!(phases_by_energy(10.0, 27.0), Some(3.0));
        // two or three phases, mostly heating, too small, and more than three can give
        for (one, added) in [(10.0, 17.0), (10.0, 4.0), (1.0, 0.9), (10.0, 31.0), (0.0, 1.0)] {
            assert_eq!(phases_by_energy(one, added), None, "{added} of {one}");
        }
    }
}
