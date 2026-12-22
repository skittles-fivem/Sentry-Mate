//! The gate every input's readings pass before one is shown as the car's: a value the car can't have, or can't have
//! come to since its last good reading, is held back, whoever sent it (SMO's logs and live stream, the Tesla API's
//! answers and driving stream, TeslaFi, the local TeslaMate). One set of rules, pure: no database, no clock.
//!
//! 1. **Bounds** ([`drop_impossible`]): what no car can have is no reading at all.
//! 2. **Steps**: the position, the odometer, the battery % and the range are held against the car's
//!    last good reading and the time since. What can't follow from it is held back and the last good value stays, with
//!    its own time.
//! 3. **A real change is never locked out** ([`Gate`]): a reading held back is taken once the same input goes on saying
//!    it, or another input says it too, or the car was not heard of for [`LONG_GAP_MS`].
//! 4. **Records that name none of their values** (Tesla's driving stream): one value out of place and the whole
//!    record is left out, and such records never confirm each other.
//!
//! [`Gate`] judges readings as they come, knowing only what was before. The history knows what came after too:
//! [`settle`] leaves out the readings that jump away and come back, and [`imported`] does the same for what file imports
//! brought. None of them changes what is stored.

use crate::streamed::{is_record, odd_power, record_possible};
use model::{Input, Sample};
use std::collections::VecDeque;
use std::ops::RangeInclusive;

pub mod imported;

/// The highest value a car's range can have (km), and its odometer (km): past them a value is no reading.
pub const MAX_RANGE_KM: f64 = 1_610.0;
pub const MAX_ODOMETER_KM: f64 = 2_000_000.0;

/// What a car's other values can be. Past them a value is no reading.
pub(crate) const SPEED_KMH: RangeInclusive<f64> = -60.0..=403.0;
pub(crate) const ELEVATION_M: RangeInclusive<f64> = -500.0..=9_000.0;
pub(crate) const POWER_KW: RangeInclusive<f64> = -1_000.0..=1_500.0;
const OUTSIDE_C: RangeInclusive<f64> = -60.0..=100.0;
const INSIDE_C: RangeInclusive<f64> = -60.0..=150.0;
const TYRE_BAR: RangeInclusive<f64> = 0.0..=7.0;
const CHARGER_V: RangeInclusive<f64> = 0.0..=1_100.0;
const CHARGER_A: RangeInclusive<f64> = -1_500.0..=1_500.0;
const CHARGER_KW: RangeInclusive<f64> = -50.0..=1_500.0;

/// The car can lose or gain this many points of its battery % at once (another pack figure, worked out again), and
/// this many more a minute (a fast charge).
const SOC_STEP_PCT: f64 = 20.0;
const SOC_PCT_PER_MIN: f64 = 5.0;
/// The same of its range (km).
const RANGE_STEP_KM: f64 = 150.0;
const RANGE_KM_PER_MIN: f64 = 30.0;
/// A battery % or a range of 0 is mostly no reading: it follows only from one this low.
const SOC_NEAR_EMPTY_PCT: f64 = 3.0;
const RANGE_NEAR_EMPTY_KM: f64 = 15.0;
/// Two odometers of about the same moment may differ by this (km): another rounding, a lag.
const ODOMETER_SLACK_KM: f64 = 5.0;

/// A speed this much (km/h) from the same input's last one can't follow from it at once, nor this much more a second.
const SPEED_STEP_KMH: f64 = 60.0;
const SPEED_KMH_PER_S: f64 = 60.0;
/// Two speeds further apart in time than this (ms) say nothing of each other ...
const SPEED_NEAR_MS: u64 = 10_000;
/// ... but that a car creeping along (km/h) is not on a race track (km/h) and back within this long (ms).
const CREEP_KMH: f64 = 60.0;
const TRACK_KMH: f64 = 250.0;
const TRACK_NEAR_MS: u64 = 120_000;

/// The most power (kW) a car can put on the road at a speed (km/h, a moment's lag allowed for): its tyres hold no more.
fn most_power_kw(speed_kmh: f64) -> f64 {
    250.0 + 12.0 * (speed_kmh.abs() + 20.0)
}

/// The range (km) one point of battery % can stand for: past either end the two are not of one car.
const KM_PER_PCT: RangeInclusive<f64> = 0.5..=16.1;
/// Points a battery % may be off the range beside it (rounding, a moment apart), and how far apart the two may be read
/// (ms).
const PCT_SLACK: f64 = 2.0;
const ONE_MOMENT_MS: u64 = 60_000;

/// A car not heard of for this long (ms) may be anywhere, at any battery %: the next reading that names its values is
/// taken as it is. (A place or an odometer no time explains, from a car that drives, is still to be said again: that
/// takes seconds.)
pub const LONG_GAP_MS: u64 = 3_600_000;
/// An input that goes on saying what was held back is believed after this many readings over this long (ms) ...
const SURE_READINGS: u32 = 3;
const SURE_MS: u64 = 10_000;
/// ... or two this far apart (ms), for one read now and then.
const SURE_TWO_MS: u64 = 45_000;
/// A 0 has to stay this long (ms): a car waking up says 0 until it has worked its figures out.
const SURE_ZERO_MS: u64 = 60_000;
/// A battery % the pack's own figure in the same samples speaks against, or a value an input that goes before this one
/// goes on speaking against, has to stay this long (ms).
const SURE_AGAINST_MS: u64 = 600_000;
/// How far a car drives by its speed (km) before a place held back is believed: one that is the car's moves with it by
/// at least this part of the way, a heading in the latitude's place does not.
const PLACE_MOVES_KM: f64 = 0.03;
const PLACE_MOVES_PART: f64 = 0.2;
/// Readings held back that lie further apart than this (ms) don't speak for each other.
const HELD_TOGETHER_MS: u64 = 900_000;

/// This many readings in a row held back over this long (ms) set the input's value aside for [`ASIDE_MS`], or until it
/// was right as often as one held back has to be said ([`often`]).
const ASIDE_READINGS: u32 = 5;
const ASIDE_AFTER_MS: u64 = 30_000;
const ASIDE_MS: u64 = 600_000;

/// Whether `n` readings over `span_ms` say a thing often enough to believe it.
fn often(n: u32, span_ms: u64) -> bool {
    (n >= SURE_READINGS && span_ms >= SURE_MS) || (n >= 2 && span_ms >= SURE_TWO_MS)
}

/// Seconds held back that are remembered per input: the same samples come again when they are stored.
const REMEMBERED: usize = 600;

/// A power this near (in degrees) to the car's latitude or longitude is one of them: about as far as a car goes in two
/// minutes.
const PLACE_DEG: f64 = 0.1;

/// With no position known, a record's is believed once the car went this far by its speed (km) and the positions with
/// it.
const MOVED_KM: f64 = 0.3;

/// Takes the values no car can have out of an input's sample: a battery % outside 0 to 100, a range below 0 or
/// past [`MAX_RANGE_KM`], an odometer below 0 or past [`MAX_ODOMETER_KM`], a position off the globe, 0,0 or a
/// placeholder (with its accuracy), and a speed, power, elevation, temperature, tyre pressure or charger figure past
/// what there is, or a power no tyres can hold at the speed beside it. (Half a position alone stays: an input may send
/// the two apart.) Whether there was one.
pub fn drop_impossible(s: &mut Sample) -> bool {
    let mut dropped = drop_out_of_bounds(s);
    if s.battery_power_kw.zip(s.speed_kmh).is_some_and(|(p, v)| p > most_power_kw(v)) {
        s.battery_power_kw = None;
        dropped = true;
    }
    dropped
}

/// [`drop_impossible`] of a sample whose values are of different moments (a car's Now): each by itself, never one
/// held against another.
pub fn drop_out_of_bounds(s: &mut Sample) -> bool {
    let mut dropped = false;
    let mut out = |v: &mut Option<f64>, within: RangeInclusive<f64>| {
        let bad = v.is_some_and(|v| !within.contains(&v));
        if bad {
            *v = None;
            dropped = true;
        }
        bad
    };
    if out(&mut s.soc, 0.0..=100.0) {
        s.soc_basis = None;
    }
    out(&mut s.soc_bms, 0.0..=100.0);
    out(&mut s.extra.usable_soc, 0.0..=100.0);
    out(&mut s.range_km, 0.0..=MAX_RANGE_KM);
    out(&mut s.ideal_range_km, 0.0..=MAX_RANGE_KM);
    out(&mut s.odometer_km, 0.0..=MAX_ODOMETER_KM);
    out(&mut s.speed_kmh, SPEED_KMH);
    out(&mut s.battery_power_kw, POWER_KW);
    out(&mut s.elevation_m, ELEVATION_M);
    out(&mut s.outside_temp_c, OUTSIDE_C);
    out(&mut s.inside_temp_c, INSIDE_C);
    out(&mut s.battery_temp_c, INSIDE_C);
    out(&mut s.charger_voltage_v, CHARGER_V);
    out(&mut s.charger_current_a, CHARGER_A);
    out(&mut s.charge_power_kw, CHARGER_KW);
    for bar in &mut s.tpms_bar {
        out(bar, TYRE_BAR);
    }
    let off =
        s.lat.is_some_and(|v| !(-90.0..=90.0).contains(&v)) || s.lon.is_some_and(|v| !(-180.0..=180.0).contains(&v));
    if off || s.lat.zip(s.lon).is_some_and(|(lat, lon)| !crate::real_fix(lat, lon)) {
        (s.lat, s.lon, s.gps_accuracy_m) = (None, None, None);
        dropped = true;
    }
    dropped
}

/// What a stored column of samples can be, by its field's name (`None`: nothing is said of it).
fn bounds_of(field: &str) -> Option<RangeInclusive<f64>> {
    Some(match field {
        "soc" | "soc_bms" => 0.0..=100.0,
        "range_km" | "ideal_range_km" => 0.0..=MAX_RANGE_KM,
        "odometer_km" => 0.0..=MAX_ODOMETER_KM,
        "speed_kmh" => SPEED_KMH,
        "battery_power_kw" => POWER_KW,
        "elevation_m" => ELEVATION_M,
        "outside_temp_c" => OUTSIDE_C,
        "inside_temp_c" | "battery_temp_c" => INSIDE_C,
        "charger_voltage_v" => CHARGER_V,
        "charger_current_a" => CHARGER_A,
        "charge_power_kw" => CHARGER_KW,
        "tpms_fl_bar" | "tpms_fr_bar" | "tpms_rl_bar" | "tpms_rr_bar" => TYRE_BAR,
        _ => return None,
    })
}

/// The value a car's computers send in a field before they have written anything ([`drop_empty`]), by its name.
fn empty_of(field: &str) -> Option<f64> {
    match field {
        "speed_kmh" | "battery_temp_c" | "inside_temp_c" => Some(-40.0),
        "odometer_km" | "total_charge_kwh" | "total_discharge_kwh" => Some(0.0),
        _ => None,
    }
}

/// Takes the values no car can have out of a row's figures of a charge or a drive, by the name a sample has for them
/// ([`drop_out_of_bounds`]' bounds).
pub fn possible(field: &str, v: Option<f64>) -> Option<f64> {
    v.filter(|v| bounds_of(field).is_none_or(|b| b.contains(v)))
}

/// Whether the 0 `v` (ms, value) of a row's figure can't be the car's beside the row's `other` one of the same field: a
/// waking car says 0 until it has worked its figures out.
pub fn false_zero(field: &str, v: (u64, f64), other: (u64, f64)) -> bool {
    let of = |(t_ms, x): (u64, f64)| Reading { t_ms, x, y: 0.0 };
    let (v, other) = (of(v), of(other));
    value_of(field).is_some_and(|f| f.sudden_zero(Some(other), v) && f.apart(other, v))
}

/// One value of a sample, with the time it was read.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Reading {
    pub(crate) t_ms: u64,
    x: f64,
    /// The longitude (0 for any other value).
    y: f64,
}

/// The values samples are held against each other by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Value {
    Position,
    Odometer,
    Soc,
    Range,
}

impl Value {
    pub(crate) const ALL: [Value; 4] = [Value::Position, Value::Odometer, Value::Soc, Value::Range];

    pub(crate) fn word(self) -> &'static str {
        match self {
            Value::Position => "position",
            Value::Odometer => "odometer",
            Value::Soc => "soc",
            Value::Range => "range",
        }
    }

    /// The name of its time in a car's Now and in [`model::SampleExtra::signal_ms`].
    fn field(self) -> &'static str {
        match self {
            Value::Position => "lat",
            Value::Odometer => "odometer_km",
            Value::Soc => "soc",
            Value::Range => "range_km",
        }
    }

    fn bit(self) -> u8 {
        1 << (self as u8)
    }

    /// `s`'s value, when it has one: the battery % only as the car says it, never an estimate.
    pub(crate) fn read(self, s: &Sample) -> Option<Reading> {
        let (x, y) = match self {
            Value::Position => (s.lat?, s.lon?),
            Value::Odometer => (s.odometer_km?, 0.0),
            Value::Soc => (s.car_soc()?, 0.0),
            Value::Range => (s.range_km?, 0.0),
        };
        Some(Reading { t_ms: s.t_ms, x, y })
    }

    /// Whether the reading says something (a 0 is often no reading).
    pub(crate) fn says(self, r: Reading) -> bool {
        match self {
            Value::Position => crate::real_fix(r.x, r.y),
            _ => r.x > 0.0,
        }
    }

    /// Whether `a` and `b` can't both be the car's, by the time between them.
    pub(crate) fn apart(self, a: Reading, b: Reading) -> bool {
        let minutes = a.t_ms.abs_diff(b.t_ms) as f64 / 60_000.0;
        let step = |most: f64, empty: f64, per_min: f64| {
            let one_is_0 = (a.x == 0.0) != (b.x == 0.0);
            let at_once = if one_is_0 { empty } else { most };
            (a.x - b.x).abs() > at_once + per_min * minutes
        };
        match self {
            Value::Position => crate::fixes_apart((a.t_ms, a.x, a.y), (b.t_ms, b.x, b.y)),
            Value::Odometer => {
                let (older, newer) = if a.t_ms <= b.t_ms { (a.x, b.x) } else { (b.x, a.x) };
                let most = ODOMETER_SLACK_KM + crate::MAX_FIX_KMH * minutes / 60.0;
                !(-ODOMETER_SLACK_KM..=most).contains(&(newer - older))
            }
            Value::Soc => step(SOC_STEP_PCT, SOC_NEAR_EMPTY_PCT, SOC_PCT_PER_MIN),
            Value::Range => step(RANGE_STEP_KM, RANGE_NEAR_EMPTY_KM, RANGE_KM_PER_MIN),
        }
    }

    /// Whether `r` is a 0 that does not follow from the reading before it (`None`: none known), however long ago that
    /// was: a 0 has to be said again before it is believed.
    fn sudden_zero(self, before: Option<Reading>, r: Reading) -> bool {
        let empty = match self {
            Value::Position => return false,
            Value::Odometer => 1.0,
            Value::Soc => SOC_NEAR_EMPTY_PCT,
            Value::Range => RANGE_NEAR_EMPTY_KM,
        };
        r.x == 0.0 && before.is_none_or(|b| b.x > empty)
    }

    /// Whether what comes after `b` may say that it is not the car's, after `a` ([`settle`]).
    fn doubtful(self, a: Reading, b: Reading) -> bool {
        self.apart(a, b) || self.sudden_zero(Some(a), b)
    }

    fn clear(self, s: &mut Sample) {
        match self {
            Value::Position => (s.lat, s.lon, s.gps_accuracy_m) = (None, None, None),
            Value::Odometer => s.odometer_km = None,
            Value::Soc => (s.soc, s.soc_basis) = (None, None),
            Value::Range => s.range_km = None,
        }
    }
}

/// Whether the power `p` is the latitude or the longitude of the position `at`.
pub(crate) fn power_is_of(at: Reading, p: f64) -> bool {
    [at.x, at.y].iter().any(|v| (v - p).abs() <= PLACE_DEG)
}

/// Whether two speeds (ms, km/h) of one input can't follow from each other.
fn speeds_apart(a: (u64, f64), b: (u64, f64)) -> bool {
    let apart_ms = a.0.abs_diff(b.0);
    if apart_ms > SPEED_NEAR_MS {
        let (slow, fast) = (a.1.abs().min(b.1.abs()), a.1.abs().max(b.1.abs()));
        return apart_ms <= TRACK_NEAR_MS && slow < CREEP_KMH && fast > TRACK_KMH;
    }
    (a.1 - b.1).abs() > SPEED_STEP_KMH + SPEED_KMH_PER_S * apart_ms as f64 / 1000.0
}

/// Whether a battery % and a range of one moment can't be of one car.
fn at_odds(soc: Reading, range: Reading) -> bool {
    if soc.t_ms.abs_diff(range.t_ms) > ONE_MOMENT_MS {
        return false;
    }
    range.x > (soc.x + PCT_SLACK) * KM_PER_PCT.end() || range.x < (soc.x - PCT_SLACK) * KM_PER_PCT.start()
}

/// How samples come: what is remembered of an input is kept apart for each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    /// By name, to be stored: an API's answers, a log.
    Named,
    /// Records of Tesla's driving stream, which name none of their values.
    Records,
    /// SMO's live stream, ahead of the logs of the same seconds.
    Live,
}

/// Bits of [`Judged::out`] beside the [`Value`]s'.
const SPEED: u8 = 1 << 4;
const WHOLE: u8 = 1 << 7;
/// Each of them, as [`Seen::runs`] keeps them.
const PARTS: [u8; 6] = [1, 1 << 1, 1 << 2, 1 << 3, SPEED, WHOLE];

/// What the gate says of a sample.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Judged {
    out: u8,
    /// Something of it could not be right, seen for the first time (the same sample come again counts once).
    pub left_out: bool,
    /// The input's readings can't be used for a while from this one on.
    pub set_aside: bool,
}

impl Judged {
    /// Nothing of the sample is held back.
    pub fn clean(&self) -> bool {
        self.out == 0
    }

    /// Takes what is held back out of the sample judged; `false`: nothing of it counts.
    pub fn strip(&self, s: &mut Sample) -> bool {
        if self.out & WHOLE != 0 {
            return false;
        }
        for v in Value::ALL {
            if self.out & v.bit() != 0 {
                v.clear(s);
            }
        }
        if self.out & SPEED != 0 {
            s.speed_kmh = None;
        }
        true
    }
}

/// Readings of one input that were held back and agree with each other.
#[derive(Debug, Clone, Copy)]
struct Held {
    input: Input,
    way: Way,
    value: Value,
    first: Reading,
    last: Reading,
    n: u32,
    /// The time of the first sample that said it (a value's own time may be older).
    said_ms: u64,
    /// How far the car went by its speed since the first (km).
    km: f64,
}

/// How often in a row one part of an input's samples was held back, and since when; after it was set aside, how often
/// it was right.
#[derive(Debug, Clone, Copy, Default)]
struct Run {
    bad: u32,
    bad_from_ms: u64,
    good: u32,
    good_from_ms: u64,
    /// Set aside until then.
    aside_until_ms: u64,
}

impl Run {
    /// Notes a sample that has the part (`bad`: held back). Whether it is set aside from this one on.
    fn note(&mut self, t_ms: u64, bad: bool) -> bool {
        if !bad {
            self.bad = 0;
            if t_ms < self.aside_until_ms {
                if self.good == 0 {
                    self.good_from_ms = t_ms;
                }
                self.good += 1;
                if often(self.good, t_ms.saturating_sub(self.good_from_ms)) {
                    self.aside_until_ms = 0;
                }
            }
            return false;
        }
        self.good = 0;
        if self.bad == 0 {
            self.bad_from_ms = t_ms;
        }
        self.bad = self.bad.saturating_add(1);
        let long = t_ms.saturating_sub(self.bad_from_ms) >= ASIDE_AFTER_MS;
        let aside = self.bad >= ASIDE_READINGS && long && t_ms >= self.aside_until_ms;
        if aside {
            self.aside_until_ms = t_ms.saturating_add(ASIDE_MS);
        }
        aside
    }
}

/// What is remembered of one input.
#[derive(Debug, Clone)]
struct Seen {
    input: Input,
    way: Way,
    /// The newest second judged.
    newest_ms: u64,
    /// The seconds something was held back of, and what.
    out: VecDeque<(u64, u8)>,
    /// Per [`Value::ALL`], its last reading taken: what goes on from it is no jump, whatever another input says.
    own: [Option<Reading>; 4],
    /// The last speed that counts, and one held back after it.
    speed: Option<(u64, f64)>,
    odd_speed: Option<(u64, f64)>,
    /// Per [`PARTS`], how it went lately: each on its own, so a value that is never right takes no other with it.
    runs: [Run; PARTS.len()],
    /// Records with no position known: the first one of the stretch, the newest, and how far the car went between them
    /// by its speed (km).
    way_from: Option<(Reading, u64, f64)>,
}

impl Seen {
    fn new(input: Input, way: Way) -> Seen {
        Seen {
            input,
            way,
            newest_ms: 0,
            out: VecDeque::new(),
            own: [None; 4],
            speed: None,
            odd_speed: None,
            runs: [Run::default(); PARTS.len()],
            way_from: None,
        }
    }

    fn held_at(&self, t_ms: u64) -> Option<u8> {
        // (they are in time order: for a new second only the last one is looked at)
        self.out.iter().rev().take_while(|o| o.0 >= t_ms).find(|o| o.0 == t_ms).map(|o| o.1)
    }

    /// Whether the speed of the sample is held back: one far from the input's last (`any`: the last of any input,
    /// where it gave none), until the next one bears it out.
    fn speed_out(&mut self, t_ms: u64, kmh: f64, any: Option<(u64, f64)>) -> bool {
        let new = (t_ms, kmh);
        let last = self.speed.or(any);
        let far = |x: Option<(u64, f64)>| x.is_none_or(|x| speeds_apart(x, new));
        let odd = last.is_some() && far(last) && far(self.odd_speed);
        if odd {
            self.odd_speed = Some(new);
        } else {
            (self.speed, self.odd_speed) = (Some(new), None);
        }
        odd
    }

    /// Whether the positions of the records so far go as far as the car does by its speed: only then are they its
    /// positions, with nothing else known of where it is.
    fn moves_with(&mut self, r: Reading, speed_kmh: Option<f64>) -> bool {
        let Some((first, last_ms, km)) = self.way_from else {
            self.way_from = Some((r, r.t_ms, 0.0));
            return false;
        };
        let dt = r.t_ms.saturating_sub(last_ms);
        if dt > SPEED_NEAR_MS {
            self.way_from = Some((r, r.t_ms, 0.0));
            return false;
        }
        let km = km + speed_kmh.unwrap_or(0.0) * dt as f64 / 3_600_000.0;
        if km < MOVED_KM {
            self.way_from = Some((first, r.t_ms, km));
            return false;
        }
        let moved = crate::calc::haversine_km((first.x, first.y), (r.x, r.y));
        let goes = (0.2 * km..=1.5 * km + 0.2).contains(&moved);
        self.way_from = (!goes).then_some((r, r.t_ms, 0.0));
        goes
    }
}

/// A car's gate: what its inputs last said that counts, and what of them is held back. In memory, one per car.
#[derive(Debug, Clone, Default)]
pub struct Gate {
    /// Per [`Value::ALL`], the last reading taken, from any input ...
    taken: [Option<Reading>; 4],
    /// ... and from one that names its values: a record is never the measure of one of those.
    named: [Option<Reading>; 4],
    /// The last speed taken, from any input.
    speed: Option<(u64, f64)>,
    held: Vec<Held>,
    seen: Vec<Seen>,
    /// The time of the newest reading taken.
    newest_ms: u64,
}

impl Gate {
    /// Begins with a car's stored Now (`s`), after a start: `at` gives when a value was recorded and which input sent
    /// it.
    pub fn seed(&mut self, s: &Sample, at: impl Fn(&str) -> (u64, Input)) {
        for v in Value::ALL {
            let Some(r) = v.read(s) else { continue };
            let (t_ms, input) = at(v.field());
            // (the Tesla API's may be a record's)
            self.take(v, Reading { t_ms, ..r }, input != Input::TeslaApi);
        }
    }

    fn take(&mut self, v: Value, r: Reading, names: bool) {
        let i = v as usize;
        self.newest_ms = self.newest_ms.max(r.t_ms);
        if self.taken[i].is_none_or(|t| t.t_ms <= r.t_ms) {
            self.taken[i] = Some(r);
        }
        if names && self.named[i].is_none_or(|t| t.t_ms <= r.t_ms) {
            self.named[i] = Some(r);
        }
    }

    /// Whether `r` can't follow from what the car's readings said so far. `own`: the last one taken from an input that
    /// names its values (`names`). `moving`: the car drives in the sample.
    fn sudden(&self, v: Value, r: Reading, names: bool, own: Option<Reading>, moving: bool) -> bool {
        let i = v as usize;
        if own.is_some_and(|o| !v.sudden_zero(Some(o), r) && !v.apart(o, r)) {
            return false;
        }
        let Some(t) = self.taken[i] else { return v.sudden_zero(None, r) };
        if v.sudden_zero(Some(t), r) {
            return true;
        }
        // (a car shipped or sold stands when it is heard of again; one that drives says it again in a moment)
        let again_soon = moving && matches!(v, Value::Position | Value::Odometer);
        if names && (self.named[i].is_none() || (t.t_ms.abs_diff(r.t_ms) > LONG_GAP_MS && !again_soon)) {
            return false;
        }
        v.apart(t, r) && self.named[i].is_none_or(|n| v.apart(n, r))
    }

    /// Notes a reading held back; whether it counts all the same, as the input goes on saying it or another one does.
    /// `s`: the sample it is of.
    fn sure(&mut self, input: Input, way: Way, v: Value, r: Reading, s: &Sample) -> bool {
        let kmh = s.speed_kmh.map_or(0.0, f64::abs);
        let at = self.held.iter().position(|h| h.input == input && h.way == way && h.value == v);
        let new = Held { input, way, value: v, first: r, last: r, n: 1, said_ms: s.t_ms, km: 0.0 };
        let h = if let Some(i) = at {
            let h = &mut self.held[i];
            // (local TeslaMate sends a value when it changes, and its last one again with each new sample: the same
            // again is no second reading)
            let same = input == Input::TeslamateLocal && (h.last.x, h.last.y) == (r.x, r.y);
            if h.last.t_ms.abs_diff(r.t_ms) > HELD_TOGETHER_MS || v.apart(h.last, r) {
                *h = new;
            } else if r.t_ms > h.last.t_ms && !same {
                let km = kmh * (r.t_ms - h.last.t_ms) as f64 / 3_600_000.0;
                (h.last, h.n, h.km) = (r, h.n + 1, h.km + km);
            }
            *h
        } else {
            self.held.push(new);
            new
        };
        let span = h.last.t_ms.saturating_sub(h.first.t_ms);
        let known = self.taken[v as usize];
        let pack_says = |p: f64| known.is_some_and(|k| (k.x - p).abs() <= SOC_STEP_PCT / 2.0) && r.x + SOC_STEP_PCT < p;
        let zero = r.x == 0.0 && v != Value::Position;
        // (an input that goes before this one says the old value still. Not a position: SMO's may be read wrong, and
        // whether one held back is the car's its own way tells)
        let denied = v != Value::Position
            && self.seen.iter().any(|x| {
                let says = x.own[v as usize].is_some_and(|o| o.t_ms > h.first.t_ms && v.apart(o, r));
                x.input < input && x.way != Way::Records && says
            });
        let mut own = if denied || (v == Value::Soc && s.soc_bms.is_some_and(pack_says)) {
            h.n >= 2 && span >= SURE_AGAINST_MS
        } else if zero {
            h.n >= 2 && span >= SURE_ZERO_MS
        } else {
            often(h.n, span)
        };
        // (a value an input sends once, when it changes, is the car's if it stands for so long)
        own |= s.t_ms.saturating_sub(h.said_ms) >= LONG_GAP_MS;
        if own && v == Value::Position {
            if h.km >= PLACE_MOVES_KM {
                let moved = crate::calc::haversine_km((h.first.x, h.first.y), (r.x, r.y));
                own = moved >= PLACE_MOVES_PART * h.km;
                if !own {
                    let same = |k: &&mut Held| (k.input, k.way, k.value) == (input, way, v);
                    self.held.iter_mut().filter(same).for_each(|k| *k = new);
                }
            } else if kmh > 0.0 {
                own = false;
            }
        }
        let other = || {
            let near = |o: &Held| o.last.t_ms.abs_diff(r.t_ms) <= HELD_TOGETHER_MS && !v.apart(o.last, r);
            self.held.iter().any(|o| o.input != input && o.value == v && near(o))
        };
        // (two inputs that ask the same waking car both say 0)
        own || (!zero && other())
    }

    fn forget_held(&mut self, input: Input, way: Way, v: Value) {
        self.held.retain(|h| !(h.input == input && h.way == way && h.value == v));
    }

    /// Judges a sample of `input` (`live`: SMO's live stream), its impossible values taken out already
    /// ([`drop_impossible`]). Samples come in time order; those of a second judged before get the same answer, and
    /// change nothing.
    pub fn judge(&mut self, input: Input, live: bool, s: &Sample) -> Judged {
        // (a broker's kept copy says nothing of when: the Now takes it only where it has nothing)
        if s.is_kept_copy() {
            return Judged::default();
        }
        let way = if live {
            Way::Live
        } else if input == Input::TeslaApi && is_record(s) {
            Way::Records
        } else {
            Way::Named
        };
        let names = way != Way::Records;
        let i = match self.seen.iter().position(|x| x.input == input && x.way == way) {
            Some(i) => i,
            None => {
                self.seen.push(Seen::new(input, way));
                self.seen.len() - 1
            }
        };
        let held_before = self.seen[i].held_at(s.t_ms);
        // (a sample long before the car's newest reading is of its history: a log read again)
        let old = s.t_ms.saturating_add(LONG_GAP_MS) < self.newest_ms;
        let again = old || s.t_ms < self.seen[i].newest_ms || held_before.is_some();
        // (each value at its own time, where the input says it: 0 is not known)
        let time = |v: Value| s.extra.signal_ms.get(v.field()).copied().unwrap_or(s.t_ms);
        let read = Value::ALL.map(|v| v.read(s).map(|r| Reading { t_ms: time(v), ..r }).filter(|r| r.t_ms > 0));
        let mut out = held_before.unwrap_or(0);
        // held back, though nothing says it is wrong; and jumped, but borne out
        let (mut waits, mut sure) = (0, 0);
        if way == Way::Records {
            let place = self.taken[Value::Position as usize];
            let power = odd_power(s);
            if !record_possible(s) || power.zip(place).is_some_and(|(p, at)| power_is_of(at, p)) {
                out |= WHOLE;
            }
            for (v, r) in Value::ALL.into_iter().zip(read) {
                if r.is_some_and(|r| self.sudden(v, r, false, None, false)) {
                    out |= WHOLE;
                }
            }
            if let (None, Some(r)) = (place, read[Value::Position as usize]) {
                if power.is_some() {
                    out |= WHOLE;
                } else if again || (out == 0 && !self.seen[i].moves_with(r, s.speed_kmh)) {
                    waits |= Value::Position.bit();
                }
            }
        } else {
            let moving = s.speed_kmh.is_some_and(|v| v.abs() > 0.0);
            let [_, _, soc, range] = read;
            let odds = soc.zip(range).is_some_and(|(soc, range)| at_odds(soc, range));
            for (v, r) in Value::ALL.into_iter().zip(read) {
                let Some(r) = r else { continue };
                // (of a % and a range at odds, the range, and the % too where nothing speaks for it)
                let alone = self.taken[v as usize].is_none();
                let own = self.seen[i].own[v as usize];
                let bad =
                    self.sudden(v, r, true, own, moving) || (odds && (v == Value::Range || (v == Value::Soc && alone)));
                if again {
                    out |= if bad { v.bit() } else { 0 };
                } else if !bad {
                    self.forget_held(input, way, v);
                } else if self.sure(input, way, v, r, s) {
                    sure |= v.bit();
                } else {
                    out |= v.bit();
                }
            }
        }
        if again {
            return Judged { out: out | waits, ..Judged::default() };
        }
        let any = self.speed;
        let seen = &mut self.seen[i];
        seen.newest_ms = s.t_ms;
        if s.speed_kmh.is_some_and(|v| seen.speed_out(s.t_ms, v, any)) {
            out |= if names { SPEED } else { WHOLE };
        }
        let left_out = out != 0;
        // which parts the sample has
        let mut has = if s.speed_kmh.is_some() { SPEED } else { 0 };
        for (v, r) in Value::ALL.into_iter().zip(read) {
            has |= if r.is_some() { v.bit() } else { 0 };
        }
        has |= if has != 0 { WHOLE } else { 0 };
        let held_now = out;
        out |= waits;
        let mut set_aside = false;
        for (part, run) in PARTS.into_iter().zip(&mut seen.runs) {
            if (has | held_now) & part != 0 {
                set_aside |= run.note(s.t_ms, held_now & part != 0);
            }
            if sure & part != 0 {
                run.aside_until_ms = 0;
            }
            if s.t_ms < run.aside_until_ms {
                out |= part;
            }
        }
        if out != 0 {
            if seen.out.len() >= REMEMBERED {
                seen.out.pop_front();
            }
            seen.out.push_back((s.t_ms, out));
        }
        if let Some(v) = s.speed_kmh.filter(|_| out & (WHOLE | SPEED) == 0) {
            self.speed = Some((s.t_ms, v));
        }
        for (v, r) in Value::ALL.into_iter().zip(read) {
            if let Some(r) = r.filter(|_| out & (WHOLE | v.bit()) == 0) {
                self.take(v, r, names);
                self.seen[i].own[v as usize] = Some(r);
            }
        }
        Judged { out, left_out, set_aside }
    }
}

fn is_empty(v: f64, empty: f64) -> bool {
    (v - empty).abs() < 1e-6
}

/// Takes out of a stored second of SMO's logs what a car's computers send before they have written anything (every bit
/// 0, or every bit 1): a speed or a temperature of exactly -40, an odometer or a lifetime energy of 0, 655.35 V, four
/// tyres at 0. A log read now has none of them; the seconds an older server stored do.
pub fn drop_empty(s: &mut Sample) {
    let out = |v: &mut Option<f64>, empty: f64| {
        if v.is_some_and(|v| is_empty(v, empty)) {
            *v = None;
        }
    };
    out(&mut s.speed_kmh, -40.0);
    out(&mut s.battery_temp_c, -40.0);
    out(&mut s.inside_temp_c, -40.0);
    out(&mut s.odometer_km, 0.0);
    out(&mut s.total_charge_kwh, 0.0);
    out(&mut s.total_discharge_kwh, 0.0);
    if s.battery_voltage_v.is_some_and(|v| is_empty(v, 655.35)) {
        (s.battery_voltage_v, s.battery_power_kw) = (None, None);
    }
    if s.tpms_bar == [Some(0.0); 4] {
        s.tpms_bar = [None; 4];
    }
}

/// A jump that comes back within this long (ms) was none: the readings in between are left out of the history.
const BACK_WITHIN_MS: u64 = 600_000;
/// A series that begins with this many readings at most, over this long at most (ms), and then goes on elsewhere for
/// longer began wrong (a car waking up).
const FALSE_START: usize = 3;
const FALSE_START_MS: u64 = 60_000;

/// Leaves out of one input's samples (in time order) the odometers, battery %s, ranges and speeds that jump away from
/// the ones before them and back to them, which no car does; one that jumps and stays is a real change. (Positions:
/// [`crate::drop_bad_fixes`]. Records that name none of their values: [`crate::streamed::bad_seconds`].) How many
/// values were left out.
pub fn settle(points: &mut [Sample]) -> u64 {
    let mut n = 0;
    for v in [Value::Odometer, Value::Soc, Value::Range] {
        let zero = |a, b| v.sudden_zero(Some(a), b);
        n += leave_out(points, |s| v.read(s), |a, b| v.apart(a, b), zero, |s| v.clear(s));
    }
    let speed = |s: &Sample| Some(Reading { t_ms: s.t_ms, x: s.speed_kmh?, y: 0.0 });
    n + leave_out(points, speed, speed_jumps, |_, _| false, |s| s.speed_kmh = None)
}

/// [`speeds_apart`] of two readings.
fn speed_jumps(a: Reading, b: Reading) -> bool {
    speeds_apart((a.t_ms, a.x), (b.t_ms, b.x))
}

/// The value a stored column of samples is judged by, by its field's name (`None`: a speed, or nothing but its bounds).
fn value_of(field: &str) -> Option<Value> {
    match field {
        "odometer_km" => Some(Value::Odometer),
        "soc" => Some(Value::Soc),
        "range_km" => Some(Value::Range),
        _ => None,
    }
}

/// Takes out of columns of one input's stored samples (a time each, in order; a battery % with no estimate among them)
/// what [`drop_out_of_bounds`] and [`settle`] take out of whole samples, and of SMO's (`smo`) what a waking car's empty
/// frames gave ([`drop_empty`]).
pub fn settle_columns(t_ms: &[u64], columns: &mut [(String, Vec<Option<f64>>)], smo: bool) {
    for (name, col) in columns {
        let (within, empty) = (bounds_of(name), empty_of(name).filter(|_| smo));
        if within.is_some() || empty.is_some() {
            for x in col.iter_mut() {
                let bad = |v: f64| {
                    within.as_ref().is_some_and(|b| !b.contains(&v)) || empty.is_some_and(|none| is_empty(v, none))
                };
                if x.is_some_and(bad) {
                    *x = None;
                }
            }
        }
        for i in column_jumps(name, t_ms, col) {
            col[i] = None;
        }
    }
}

/// Where a column's readings jump away and back.
fn column_jumps(name: &str, t_ms: &[u64], col: &[Option<f64>]) -> Vec<usize> {
    let readings = || {
        let all = t_ms.iter().zip(col).enumerate();
        all.filter_map(|(i, (&t_ms, x))| Some((i, Reading { t_ms, x: (*x)?, y: 0.0 })))
    };
    match value_of(name) {
        Some(v) => jumped(readings, |a, b| v.apart(a, b), |a, b| v.sudden_zero(Some(a), b)),
        None if name == "speed_kmh" => jumped(readings, speed_jumps, |_, _| false),
        None => Vec::new(),
    }
}

/// Whether a value of `points` in `[from, to)` can't follow from the one before it (however long before `from` that
/// was): what was before the first of `points`, or comes after the last, may say which of the two is the car's
/// ([`settle`]).
pub fn jumps_in(points: &[Sample], from: u64, to: u64) -> bool {
    let of = |read: &dyn Fn(&Sample) -> Option<Reading>, apart: &dyn Fn(Reading, Reading) -> bool| {
        let mut last = None;
        let until = points.iter().take_while(|s| s.t_ms < to);
        until.filter_map(read).any(|r| last.replace(r).is_some_and(|l| r.t_ms >= from && apart(l, r)))
    };
    let speed = |s: &Sample| Some(Reading { t_ms: s.t_ms, x: s.speed_kmh?, y: 0.0 });
    [Value::Odometer, Value::Soc, Value::Range].iter().any(|v| of(&|s| v.read(s), &|a, b| v.doubtful(a, b)))
        || of(&speed, &speed_jumps)
}

/// [`jumps_in`] of columns.
pub fn columns_jump_in(t_ms: &[u64], columns: &[(String, Vec<Option<f64>>)], from: u64, to: u64) -> bool {
    let (a, b) = (t_ms.partition_point(|&t| t < from), t_ms.partition_point(|&t| t < to));
    columns.iter().any(|(name, col)| {
        let value = value_of(name);
        if value.is_none() && name != "speed_kmh" {
            return false;
        }
        let at = |i: usize| Some(Reading { t_ms: t_ms[i], x: col.get(i).copied().flatten()?, y: 0.0 });
        let mut last = (0..a).rev().find_map(at);
        (a..b)
            .filter_map(at)
            .any(|r| last.replace(r).is_some_and(|l| value.map_or_else(|| speed_jumps(l, r), |v| v.doubtful(l, r))))
    })
}

/// Clears the readings of `points` that jump away and back ([`settle`]).
fn leave_out<T>(
    points: &mut [T],
    read: impl Fn(&T) -> Option<Reading>,
    apart: impl Fn(Reading, Reading) -> bool,
    zero: impl Fn(Reading, Reading) -> bool,
    clear: impl Fn(&mut T),
) -> u64 {
    let out = {
        let points: &[T] = points;
        let read = &read;
        jumped(|| points.iter().enumerate().filter_map(move |(i, s)| Some((i, read(s)?))), apart, zero)
    };
    for &i in &out {
        clear(&mut points[i]);
    }
    out.len() as u64
}

/// The places of the `readings` (each with its place, in time order) that jump away and back ([`settle`]). `apart`: two
/// of them can't both be the car's. `zero`: the second is a 0 the first does not lead to, however long after it.
fn jumped<I: Iterator<Item = (usize, Reading)>>(
    readings: impl Fn() -> I,
    apart: impl Fn(Reading, Reading) -> bool,
    zero: impl Fn(Reading, Reading) -> bool,
) -> Vec<usize> {
    // (nearly every series has no jump at all: found with nothing kept)
    let mut last = None;
    if !readings().any(|(_, r)| last.replace(r).is_some_and(|l| apart(l, r))) {
        return Vec::new();
    }
    let at: Vec<(usize, Reading)> = readings().collect();
    let mut out: Vec<usize> = Vec::new();
    // (the last reading that counts, and how many of its level there are; whether it is the series' first level)
    let (mut good, mut level, mut first) = (0, 1, true);
    let mut k = 1;
    while k < at.len() {
        let far = apart(at[good].1, at[k].1);
        if !far && !zero(at[good].1, at[k].1) {
            (good, level, k) = (k, level + 1, k + 1);
            continue;
        }
        let near = |j: &usize| at[*j].1.t_ms.saturating_sub(at[k].1.t_ms) <= BACK_WITHIN_MS;
        let ahead = || (k + 1..at.len()).take_while(near);
        let back = ahead().find(|&j| apart(at[j - 1].1, at[j].1) && !apart(at[good].1, at[j].1));
        if let Some(j) = back {
            out.extend(k..j);
            (good, level, k) = (j, level + 1, j + 1);
            continue;
        }
        let brief = level <= FALSE_START && at[good].1.t_ms.saturating_sub(at[0].1.t_ms) <= FALSE_START_MS;
        let soon = at[k].1.t_ms.saturating_sub(at[good].1.t_ms) <= BACK_WITHIN_MS;
        // (nothing but 0 up to here, soon gone: a waking car's, however often it said it)
        let woke = at[k].1.t_ms.saturating_sub(at[0].1.t_ms) <= BACK_WITHIN_MS
            && at[..=good].iter().all(|r| zero(at[k].1, r.1))
            && ahead().count() >= 2;
        if first && far && ((brief && soon && ahead().count() > 2 * level) || woke) {
            out.extend(0..=good);
        }
        (good, level, first, k) = (k, 1, false, k + 1);
    }
    out.sort_unstable();
    out.dedup();
    out.into_iter().map(|j| at[j].0).collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
    use super::*;
    use model::{Gear, SocBasis};

    // made up, on the open sea
    const T: u64 = 1_700_000_000_000;

    /// The car `s` seconds on, 36 km/h eastwards, as an input that names its values gives it.
    fn car(s: u64) -> Sample {
        Sample {
            t_ms: T + s * 1000,
            speed_kmh: Some(36.0),
            odometer_km: Some(20_000.0 + s as f64 * 0.01),
            soc: Some(80.0),
            soc_basis: Some(SocBasis::Screen),
            range_km: Some(400.0),
            lat: Some(40.0),
            lon: Some(-20.0 + s as f64 * 0.000_117),
            gear: Some(Gear::D),
            outside_temp_c: Some(12.0),
            ..Sample::default()
        }
    }

    /// The same as a record of Tesla's driving stream.
    fn record(s: u64) -> Sample {
        Sample { outside_temp_c: None, soc_basis: None, battery_power_kw: Some(12.0), ..car(s) }
    }

    /// A sample as it passes: `None` when nothing of it does.
    fn pass(g: &mut Gate, input: Input, s: Sample) -> Option<Sample> {
        let mut out = s;
        let j = g.judge(input, false, &out);
        j.strip(&mut out).then_some(out)
    }

    /// A gate that took `n` seconds of SMO's.
    fn driven(n: u64) -> Gate {
        let mut g = Gate::default();
        for s in 0..n {
            assert!(g.judge(Input::Smo, false, &car(s)).clean(), "second {s} of a real drive held back");
        }
        g
    }

    const APIS: [Input; 3] = [Input::TeslaApi, Input::TeslafiApi, Input::TeslamateLocal];

    #[test]
    fn a_real_drive_passes_from_every_input_at_once() {
        let mut g = Gate::default();
        for s in 0..600 {
            assert!(g.judge(Input::Smo, false, &car(s)).clean());
            assert!(g.judge(Input::Smo, true, &car(s)).clean());
            assert!(g.judge(Input::TeslaApi, false, &record(s)).clean(), "record {s}");
            if s % 30 == 0 {
                for i in APIS {
                    assert_eq!(pass(&mut g, i, car(s)), Some(car(s)), "{i:?} at {s}");
                }
            }
        }
    }

    #[test]
    fn the_incident_never_passes_from_any_input() {
        for i in [Input::Smo, Input::TeslaApi, Input::TeslafiApi, Input::TeslamateLocal] {
            let mut g = driven(60);
            let mut bad = Sample { soc: Some(3.0), range_km: Some(-57.0), lat: Some(88.0), lon: Some(40.0), ..car(61) };
            assert!(drop_impossible(&mut bad));
            assert_eq!(bad.range_km, None);
            let got = pass(&mut g, i, bad).unwrap();
            assert_eq!((got.soc, got.range_km, got.lat, got.lon), (None, None, None, None), "{i:?}");
            assert_eq!((got.speed_kmh, got.odometer_km), (Some(36.0), car(61).odometer_km), "its others stay");
            // (+89 is a range a car can have)
            let got = pass(&mut g, i, Sample { range_km: Some(89.0), ..car(62) }).unwrap();
            assert_eq!((got.soc, got.range_km), (Some(80.0), None), "{i:?}");
            assert_eq!(pass(&mut g, i, car(63)), Some(car(63)), "{i:?}: the next good one");
        }
    }

    #[test]
    fn a_record_with_one_value_out_of_place_is_left_out_whole() {
        let odd = [
            Sample { soc: Some(3.0), ..record(61) },
            Sample { range_km: Some(20.0), ..record(61) },
            Sample { lat: Some(88.0), lon: Some(40.0), ..record(61) },
            Sample { odometer_km: Some(12.5), ..record(61) },
            // a coordinate in the power's place, and a speed that was another value
            Sample { battery_power_kw: Some(-19.99), ..record(61) },
            Sample { speed_kmh: Some(320.0), ..record(61) },
        ];
        for bad in odd {
            let mut g = driven(60);
            assert!(g.judge(Input::TeslaApi, false, &record(60)).clean());
            assert_eq!(pass(&mut g, Input::TeslaApi, bad.clone()), None, "{bad:?}");
            assert_eq!(pass(&mut g, Input::TeslaApi, record(62)), Some(record(62)));
        }
        // records don't bear each other out, however many say the same
        let mut g = driven(60);
        for s in 60..400 {
            assert_eq!(pass(&mut g, Input::TeslaApi, Sample { soc: Some(3.0), ..record(s) }), None, "at {s}");
        }
    }

    #[test]
    fn a_records_position_is_believed_once_it_moves_as_the_car_does() {
        // nothing else ever gave a position: the heading in the latitude's place stands while the car drives
        let mut g = Gate::default();
        for s in 0..120 {
            let bad = Sample { lat: Some(88.0), lon: Some(12.5), ..record(s) };
            assert_eq!(pass(&mut g, Input::TeslaApi, bad).unwrap().lat, None, "at {s}");
        }
        let mut g = Gate::default();
        let first = (0..120).find(|&s| pass(&mut g, Input::TeslaApi, record(s)).unwrap().lat.is_some());
        assert!(first.is_some_and(|s| (30..=31).contains(&s)), "300 m on: {first:?}");
        let mut g = Gate::default();
        let odd = Sample { battery_power_kw: Some(-45.25), ..record(0) };
        assert_eq!(pass(&mut g, Input::TeslaApi, odd), None, "no power is a part of a kW");
    }

    #[test]
    fn a_real_change_is_taken_once_it_is_said_again() {
        // the pack's % worked out again, in every second
        let mut g = driven(60);
        let new = |s: u64| Sample { soc: Some(45.0), ..car(s) };
        let at = (60..200).find(|&s| pass(&mut g, Input::Smo, new(s)).unwrap().soc.is_some());
        assert_eq!(at, Some(70));
        // an API read once a minute: at the second time
        for i in APIS {
            let mut g = driven(60);
            let new = |m: u64| Sample { soc: Some(45.0 + m as f64 * 0.1), ..car(60 + m * 60) };
            assert_eq!(pass(&mut g, i, new(1)).unwrap().soc, None);
            assert!(pass(&mut g, i, new(2)).unwrap().soc.is_some(), "{i:?}");
        }
        // another input that says the same: at once
        let mut g = driven(60);
        let new = |s: u64| Sample { soc: Some(45.0), ..car(s) };
        assert_eq!(pass(&mut g, Input::TeslaApi, new(61)).unwrap().soc, None);
        assert_eq!(pass(&mut g, Input::TeslafiApi, new(62)).unwrap().soc, Some(45.0));
        // a new odometer that starts over (a new car computer)
        let mut g = driven(60);
        let new = |s: u64| Sample { odometer_km: Some(12.0 + s as f64 * 0.01), ..car(s) };
        assert_eq!((60..200).find(|&s| pass(&mut g, Input::Smo, new(s)).unwrap().odometer_km.is_some()), Some(70));
    }

    #[test]
    fn what_real_cars_do_is_never_held_back() {
        // a fast charge: 8 points and 40 km a minute, a reading a minute
        let mut g = driven(60);
        for m in 1..8 {
            let s = Sample {
                soc: Some(80.0 - 60.0 + 8.0 * m as f64),
                range_km: Some(100.0 + 40.0 * m as f64),
                speed_kmh: Some(0.0),
                ..car(3600 * 2 + m * 60)
            };
            assert!(g.judge(Input::TeslaApi, false, &s).clean(), "minute {m}");
        }
        // hours without data, then another place, %, range and odometer (a drive with no signal, a ferry, a sale)
        let mut g = driven(60);
        let far = |s: u64, kmh: f64| Sample {
            lat: Some(-12.0),
            lon: Some(150.0 + s as f64 * 0.000_117),
            soc: Some(9.0),
            range_km: Some(40.0),
            odometer_km: Some(900.0 + s as f64 * 0.01),
            speed_kmh: Some(kmh),
            ..car(8 * 3600 + s)
        };
        assert_eq!(pass(&mut g, Input::Smo, far(0, 0.0)), Some(far(0, 0.0)));
        // already driving there: said again for some seconds, its % at once
        let mut g = driven(60);
        assert_eq!(pass(&mut g, Input::Smo, far(0, 36.0)).unwrap().soc, Some(9.0));
        assert_eq!((1..60).find(|&s| pass(&mut g, Input::Smo, far(s, 36.0)) == Some(far(s, 36.0))), Some(10));
        // a car train at 180 km/h, in P, its odometer still
        let mut g = driven(1);
        for s in 1..900 {
            let s = Sample {
                lat: Some(40.0 + s as f64 * 0.05 / 111.0),
                speed_kmh: Some(0.0),
                gear: Some(Gear::P),
                odometer_km: Some(20_000.0),
                ..car(s)
            };
            assert!(g.judge(Input::Smo, false, &s).clean());
        }
        // empty for real: down to 0 % and 0 km, and driving on
        let mut g = Gate::default();
        for s in 0..900 {
            let soc = (3.0 - s as f64 / 100.0).max(0.0);
            let s = Sample { soc: Some(soc.round()), range_km: Some(soc * 4.0), ..car(s) };
            assert!(g.judge(Input::Smo, false, &s).clean(), "{s:?}");
        }
        // regen on a long descent, a hard launch, the cold, across the date line
        let mut g = Gate::default();
        for s in 0..60 {
            let lon = 179.999 + s as f64 * 0.000_117;
            let s = Sample {
                battery_power_kw: Some(if s < 30 { -220.0 } else { 750.0 }),
                speed_kmh: Some(s as f64 * 4.5),
                outside_temp_c: Some(-45.0),
                lat: Some(0.5),
                lon: Some(if lon > 180.0 { lon - 360.0 } else { lon }),
                ..car(s)
            };
            let mut whole = s.clone();
            assert!(!drop_impossible(&mut whole));
            assert!(g.judge(Input::Smo, false, &s).clean(), "{s:?}");
        }
    }

    #[test]
    fn a_zero_of_a_waking_car_is_no_reading_until_it_stays() {
        for before in [None, Some(car(0))] {
            let mut g = Gate::default();
            if let Some(b) = &before {
                assert!(g.judge(Input::Smo, false, b).clean());
            }
            // hours on, after a sleep
            let none = Some(0.0);
            let zero = |s: u64| Sample { soc: none, range_km: none, odometer_km: none, ..car(8 * 3600 + s) };
            let got = pass(&mut g, Input::TeslaApi, zero(0)).unwrap();
            assert_eq!((got.soc, got.range_km, got.odometer_km), (None, None, None));
            assert_eq!(pass(&mut g, Input::TeslaApi, zero(30)).unwrap().soc, None);
            assert_eq!(pass(&mut g, Input::TeslaApi, zero(60)).unwrap().soc, Some(0.0), "it stays");
        }
    }

    #[test]
    fn a_percent_the_pack_speaks_against_waits_longer() {
        let mut g = driven(60);
        let new = |s: u64| Sample { soc: Some(3.0), soc_bms: Some(80.0), ..car(s) };
        let at = (60..2_000).find(|&s| pass(&mut g, Input::Smo, new(s)).unwrap().soc.is_some());
        assert_eq!(at, Some(660));
    }

    #[test]
    fn a_range_that_does_not_go_with_the_percent_is_held_back() {
        // the first of all: 3 % with 400 km
        let mut g = Gate::default();
        let got = pass(&mut g, Input::TeslafiApi, Sample { soc: Some(3.0), ..car(0) }).unwrap();
        assert_eq!((got.soc, got.range_km), (None, None));
        assert_eq!(pass(&mut g, Input::TeslafiApi, car(60)), Some(car(60)));
    }

    #[test]
    fn a_speed_of_one_second_is_none() {
        let mut g = driven(60);
        let got = pass(&mut g, Input::Smo, Sample { speed_kmh: Some(322.0), ..car(60) }).unwrap();
        assert_eq!(got.speed_kmh, None);
        assert_eq!(pass(&mut g, Input::Smo, car(61)), Some(car(61)));
        // said again, it is one
        let fast = |s: u64| Sample { speed_kmh: Some(170.0), ..car(s) };
        assert_eq!(pass(&mut g, Input::Smo, fast(62)).unwrap().speed_kmh, None);
        assert_eq!(pass(&mut g, Input::Smo, fast(63)).unwrap().speed_kmh, Some(170.0));
    }

    #[test]
    fn a_race_between_two_looks_at_a_creeping_car_is_none() {
        // an API read once a minute
        let poll = |m: u64, kmh: f64| Sample { speed_kmh: Some(kmh), ..car(60 * m) };
        let mut g = Gate::default();
        assert_eq!(pass(&mut g, Input::TeslafiApi, poll(0, 8.0)).unwrap().speed_kmh, Some(8.0));
        assert_eq!(pass(&mut g, Input::TeslafiApi, poll(1, 320.0)).unwrap().speed_kmh, None);
        assert_eq!(pass(&mut g, Input::TeslafiApi, poll(2, 8.0)).unwrap().speed_kmh, Some(8.0));
        // on a track, from one look to the next, and from a pit stop once it is said again
        for (m, kmh) in [(3, 90.0), (4, 265.0), (5, 120.0)] {
            assert_eq!(pass(&mut g, Input::TeslafiApi, poll(m, kmh)).unwrap().speed_kmh, Some(kmh));
        }
        assert_eq!(pass(&mut g, Input::TeslafiApi, poll(6, 5.0)).unwrap().speed_kmh, Some(5.0));
        assert_eq!(pass(&mut g, Input::TeslafiApi, poll(7, 260.0)).unwrap().speed_kmh, None);
        assert_eq!(pass(&mut g, Input::TeslafiApi, poll(8, 262.0)).unwrap().speed_kmh, Some(262.0));
        // the history: not the drive's top speed
        let mut v = vec![poll(0, 8.0), poll(1, 320.0), poll(2, 8.0), poll(3, 9.0)];
        assert_eq!(settle(&mut v), 1);
        assert_eq!(v[1].speed_kmh, None);
        // the power of a hard launch is one, that of a car creeping along is not
        let mut s = Sample { battery_power_kw: Some(900.0), ..poll(0, 8.0) };
        assert!(drop_impossible(&mut s) && s.battery_power_kw.is_none());
        let mut s = Sample { battery_power_kw: Some(760.0), ..poll(0, 60.0) };
        assert!(!drop_impossible(&mut s));
    }

    #[test]
    fn an_input_that_goes_on_with_what_can_t_be_is_set_aside_and_the_others_go_on() {
        let mut g = driven(60);
        let mut aside = 0;
        for s in 60..160 {
            // another place each second
            let bad = Sample { lat: Some(-60.0 + (s % 7) as f64 * 15.0), ..car(s) };
            let j = g.judge(Input::TeslafiApi, false, &bad);
            assert!(!j.clean() && j.left_out);
            aside += u32::from(j.set_aside);
            assert!(g.judge(Input::Smo, false, &car(s)).clean());
        }
        assert_eq!(aside, 1, "said once");
        assert_eq!(pass(&mut g, Input::TeslafiApi, car(200)).unwrap().lat, None, "still set aside");
        assert_eq!(pass(&mut g, Input::TeslafiApi, car(200 + 600)), Some(car(800)));
    }

    #[test]
    fn a_value_that_is_never_right_takes_no_other_with_it_and_one_that_is_right_again_comes_back() {
        // a waking car: 0 % for 40 seconds, its place read wrong all along
        let mut g = driven(1);
        let odd = |s: u64| Some(-60.0 + (s % 7) as f64 * 15.0);
        for s in 1..41 {
            let got = pass(&mut g, Input::Smo, Sample { soc: Some(0.0), lat: odd(s), ..car(s) }).unwrap();
            assert_eq!((got.soc, got.lat), (None, None), "at {s}");
        }
        let at = (41..700).find(|&s| pass(&mut g, Input::Smo, Sample { lat: odd(s), ..car(s) }).unwrap().soc.is_some());
        assert_eq!(at, Some(51), "seconds after it is right again, not ten minutes");
        for s in 52..900 {
            let got = pass(&mut g, Input::Smo, Sample { lat: odd(s), ..car(s) }).unwrap();
            assert_eq!((got.soc, got.lat), (Some(80.0), None), "at {s}");
        }
    }

    #[test]
    fn a_layout_shifted_for_good_never_passes_by_saying_it_again() {
        // the heading as the latitude, the latitude as the longitude: the place does not go as the car does
        for i in [Input::TeslafiApi, Input::TeslamateLocal] {
            let mut g = driven(60);
            for s in 60..1_200 {
                let bad = Sample {
                    lat: Some(88.0),
                    lon: Some(40.0 + s as f64 * 0.000_09),
                    soc: Some(4.0 + (s / 40 % 2) as f64),
                    range_km: Some(40.0),
                    ..car(s)
                };
                let got = pass(&mut g, i, bad).unwrap();
                assert_eq!((got.lat, got.lon), (None, None), "{i:?} at {s}");
                assert!(g.judge(Input::Smo, false, &car(s)).clean());
                assert!(s > 600 || got.soc.is_none(), "{i:?} at {s}: SMO goes on saying 80 %");
            }
            // the same from the first drive after a night
            let mut g = driven(60);
            for s in 14 * 3600..14 * 3600 + 300 {
                let bad = Sample { lat: Some(-88.0), lon: Some(40.0 + s as f64 * 0.000_09), ..car(s) };
                assert_eq!(pass(&mut g, i, bad).unwrap().lat, None, "{i:?} at {s}");
            }
        }
        // creeping along, as in the incident
        let mut g = driven(60);
        for s in 60..900 {
            let bad =
                Sample { lat: Some(88.0), lon: Some(40.0 + s as f64 * 0.000_007_5), speed_kmh: Some(3.0), ..car(s) };
            assert_eq!(pass(&mut g, Input::TeslafiApi, bad).unwrap().lat, None, "at {s}");
        }
    }

    #[test]
    fn two_inputs_that_say_0_of_a_waking_car_do_not_bear_each_other_out() {
        let mut g = driven(1);
        let zero = |s: u64| Sample { soc: Some(0.0), range_km: Some(0.0), ..car(8 * 3600 + s) };
        for (s, i) in [(0, Input::TeslaApi), (1, Input::TeslafiApi), (2, Input::TeslamateLocal), (3, Input::TeslaApi)] {
            let got = pass(&mut g, i, zero(s)).unwrap();
            assert_eq!((got.soc, got.range_km), (None, None), "{i:?}");
        }
    }

    #[test]
    fn a_wrong_first_reading_and_a_car_asleep_for_months_lock_nothing_out() {
        for i in [Input::Smo, Input::TeslaApi, Input::TeslafiApi, Input::TeslamateLocal] {
            // the first of all is wrong in every value
            let mut g = Gate::default();
            let bad = Sample { soc: Some(3.0), range_km: None, lat: Some(-70.0), ..car(0) };
            pass(&mut g, i, Sample { odometer_km: Some(900_000.0), ..bad });
            let good = |s: u64| Sample { soc: Some(80.0 - s as f64 * 0.001), ..car(s) };
            let at = (1..300).find(|&s| pass(&mut g, i, good(s)) == Some(good(s)));
            assert_eq!(at, Some(11), "{i:?}");
            // months asleep: what it says first is taken
            let far = Sample { soc: Some(31.0), range_km: Some(150.0), ..car(200 * 86_400) };
            let far = Sample { lon: car(0).lon, odometer_km: good(300).odometer_km, speed_kmh: Some(0.0), ..far };
            assert_eq!(pass(&mut g, i, far.clone()), Some(far), "{i:?}");
        }
        // local TeslaMate sends a value once, when it changes, and carries it with that time
        let mut g = driven(60);
        let said = |s: u64| {
            let mut x = Sample { soc: Some(45.0), ..car(s) };
            x.extra.signal_ms.insert("soc".into(), T + 60_000);
            x
        };
        let at = (1..100).find(|&m| pass(&mut g, Input::TeslamateLocal, said(m * 60)).unwrap().soc.is_some());
        assert_eq!(at, Some(61), "it stands: the car's");
    }

    #[test]
    fn seconds_an_older_server_stored_empty_are_no_readings() {
        let mut s = Sample {
            speed_kmh: Some(-40.0),
            odometer_km: Some(0.0),
            inside_temp_c: Some(-40.0),
            outside_temp_c: Some(-40.0),
            total_charge_kwh: Some(0.0),
            battery_voltage_v: Some(655.35),
            battery_power_kw: Some(0.07),
            tpms_bar: [Some(0.0); 4],
            ..car(0)
        };
        drop_empty(&mut s);
        assert_eq!((s.speed_kmh, s.odometer_km, s.inside_temp_c, s.total_charge_kwh), (None, None, None, None));
        assert_eq!((s.battery_voltage_v, s.battery_power_kw, s.tpms_bar), (None, None, [None; 4]));
        assert_eq!(s.outside_temp_c, Some(-40.0), "a cold place");
        let mut real = Sample { tpms_bar: [Some(2.9), Some(0.0), Some(2.9), Some(2.9)], ..car(0) };
        let as_it_was = real.clone();
        drop_empty(&mut real);
        assert_eq!(real, as_it_was);
    }

    #[test]
    fn the_same_samples_come_again_get_the_same_answer_and_count_once() {
        let mut g = driven(60);
        let batch = [car(61), Sample { soc: Some(3.0), ..car(62) }, car(63)];
        let first: Vec<Judged> = batch.iter().map(|s| g.judge(Input::TeslaApi, false, s)).collect();
        let again: Vec<Judged> = batch.iter().map(|s| g.judge(Input::TeslaApi, false, s)).collect();
        assert_eq!(first.iter().map(|j| j.out).collect::<Vec<_>>(), again.iter().map(|j| j.out).collect::<Vec<_>>());
        assert_eq!((first[1].left_out, again.iter().any(|j| j.left_out)), (true, false));
    }

    #[test]
    fn a_car_s_history_read_again_changes_nothing() {
        let mut g = driven(8 * 3600);
        let old = Sample { soc: Some(3.0), odometer_km: Some(0.0), ..car(60) };
        assert!(!g.judge(Input::TeslaApi, false, &old).left_out);
        assert!(g.judge(Input::TeslaApi, false, &car(8 * 3600)).clean());
    }

    #[test]
    fn a_gate_begun_with_a_stored_now_goes_on_from_it() {
        let now = car(0);
        let mut g = Gate::default();
        g.seed(&now, |_| (now.t_ms, Input::Smo));
        assert_eq!(pass(&mut g, Input::Smo, Sample { soc: Some(3.0), ..car(10) }).unwrap().soc, None);
        // one whose position a record of Tesla's stream may have given: an answer that names its values is taken
        let mut g = Gate::default();
        g.seed(&Sample { lat: Some(88.0), ..now.clone() }, |_| (now.t_ms, Input::TeslaApi));
        assert_eq!(pass(&mut g, Input::TeslaApi, car(10)), Some(car(10)));
        // a wrong value stored by an older server goes as soon as the car's own is said again
        let mut g = Gate::default();
        g.seed(&Sample { soc: Some(3.0), ..now.clone() }, |_| (now.t_ms, Input::TeslafiApi));
        assert_eq!((1..60).find(|&s| pass(&mut g, Input::Smo, car(s)).unwrap().soc.is_some()), Some(11));
    }

    #[test]
    fn what_no_car_can_have_is_out_of_bounds() {
        let odd = |f: fn(&mut Sample)| {
            let mut s = car(0);
            f(&mut s);
            assert!(drop_impossible(&mut s));
            s
        };
        assert_eq!(odd(|s| s.speed_kmh = Some(1_000.0)).speed_kmh, None);
        assert_eq!(odd(|s| s.battery_power_kw = Some(99_999.0)).battery_power_kw, None);
        assert_eq!(odd(|s| s.elevation_m = Some(12_000.0)).elevation_m, None);
        assert_eq!(odd(|s| s.inside_temp_c = Some(700.0)).inside_temp_c, None);
        assert_eq!(odd(|s| s.outside_temp_c = Some(-400.0)).outside_temp_c, None);
        assert_eq!(odd(|s| s.tpms_bar[0] = Some(42.0)).tpms_bar, [None; 4]);
        assert_eq!(odd(|s| s.charger_voltage_v = Some(65_535.0)).charger_voltage_v, None);
        assert_eq!(odd(|s| s.range_km = Some(f64::NAN)).range_km, None);
        assert_eq!(odd(|s| s.soc = Some(255.0)).soc, None);
        assert_eq!(odd(|s| s.battery_temp_c = Some(612.0)).battery_temp_c, None);
        // a power at another moment's speed is not held against it in a Now, only by its own bounds
        let mut now = Sample { battery_power_kw: Some(600.0), speed_kmh: Some(0.0), ..car(0) };
        assert!(!drop_out_of_bounds(&mut now));
        assert!(drop_impossible(&mut now));
    }

    /// A car asleep for hours that says 0 for a moment as it wakes; one whose battery really ran flat.
    #[test]
    fn a_zero_after_a_long_sleep_that_goes_again_is_left_out_and_a_flat_battery_stays() {
        let s = |t: u64, soc: f64| Sample { t_ms: T + t * 1000, soc: Some(soc), ..Sample::default() };
        const H: u64 = 3600;
        let mut v = vec![s(0, 60.0), s(9 * H, 0.0), s(9 * H + 1, 0.0), s(9 * H + 5, 58.0), s(9 * H + 60, 58.0)];
        assert_eq!(settle(&mut v), 2);
        assert_eq!(v.iter().map(|s| s.soc).collect::<Vec<_>>()[1..4], [None, None, Some(58.0)]);
        // the day that ends with those 0s has to be read on to know
        let v = [s(0, 60.0), s(9 * H, 0.0)];
        assert!(jumps_in(&v, T, T + 10 * H * 1000));
        assert!(jumps_in(&v, T + 8 * H * 1000, T + 10 * H * 1000), "a zero hours after the last reading too");
        let mut v = vec![s(0, 6.0), s(9 * H, 0.0), s(9 * H + 60, 0.0), s(9 * H + 120, 1.0), s(9 * H + 240, 2.0)];
        assert_eq!(settle(&mut v), 0);
    }

    #[test]
    fn columns_lose_what_whole_samples_lose() {
        let mut v: Vec<Sample> = (0..300).map(car).collect();
        v[100].soc = Some(3.0);
        v[101].range_km = Some(-57.0);
        v[102].range_km = Some(0.0);
        v[150].odometer_km = Some(0.0);
        v[200].speed_kmh = Some(320.0);
        v[210].speed_kmh = Some(-40.0);
        v[220].outside_temp_c = Some(700.0);
        let t: Vec<u64> = v.iter().map(|s| s.t_ms).collect();
        let columns = |v: &[Sample]| -> Vec<(String, Vec<Option<f64>>)> {
            let of = |name: &str, f: fn(&Sample) -> Option<f64>| (name.to_string(), v.iter().map(f).collect());
            vec![
                of("soc", |s| s.soc),
                of("range_km", |s| s.range_km),
                of("odometer_km", |s| s.odometer_km),
                of("speed_kmh", |s| s.speed_kmh),
                of("outside_temp_c", |s| s.outside_temp_c),
            ]
        };
        let mut c = columns(&v);
        assert!(columns_jump_in(&t, &c, T + 90_000, T + 101_000) && jumps_in(&v, T + 90_000, T + 101_000));
        assert!(!columns_jump_in(&t, &c, T, T + 100_000) && !jumps_in(&v, T, T + 100_000));
        // (the first of the stretch, against the one before it)
        assert!(columns_jump_in(&t, &c, T + 100_000, T + 101_000) && jumps_in(&v, T + 100_000, T + 101_000));
        settle_columns(&t, &mut c, true);
        for s in &mut v {
            drop_impossible(s);
            drop_empty(s);
        }
        settle(&mut v);
        assert_eq!(c, columns(&v));
        let gone = |k: usize| c[k].1.iter().filter(|x| x.is_none()).count();
        assert_eq!([0, 1, 2, 3, 4].map(gone), [1, 2, 1, 2, 1]);
    }

    #[test]
    fn the_history_leaves_out_what_jumps_away_and_back() {
        let clean: Vec<Sample> = (0..300).map(car).collect();
        let mut v = clean.clone();
        assert_eq!(settle(&mut v), 0);
        assert_eq!(v, clean);
        v[100].soc = Some(3.0);
        v[101].soc = Some(5.0);
        v[150].odometer_km = Some(0.0);
        v[160].range_km = Some(0.0);
        v[200].speed_kmh = Some(320.0);
        assert_eq!(settle(&mut v), 5);
        assert_eq!((v[100].soc, v[101].soc, v[150].odometer_km, v[160].range_km), (None, None, None, None));
        assert_eq!((v[200].speed_kmh, v[102].soc), (None, Some(80.0)));
        // a car that wakes up with 0 % for a second or two
        let mut v = clean.clone();
        (v[0].soc, v[1].soc) = (Some(0.0), Some(0.0));
        assert_eq!(settle(&mut v), 2);
        assert_eq!((v[0].soc, v[1].soc, v[2].soc), (None, None, Some(80.0)));
        // or for most of a minute
        let mut v = clean.clone();
        v[..40].iter_mut().for_each(|s| s.soc = Some(0.0));
        assert_eq!(settle(&mut v), 40);
        assert_eq!((v[0].soc, v[39].soc, v[40].soc), (None, None, Some(80.0)));
        // (one that stands with a speed of 0 and is next heard of driving is no such thing)
        let mut v = clean.clone();
        v[..40].iter_mut().for_each(|s| s.speed_kmh = Some(0.0));
        v[40..].iter_mut().for_each(|s| s.speed_kmh = Some(130.0));
        assert_eq!(settle(&mut v), 0);
        // a change that stays, both ways, and one at the very end
        for (at, soc) in [(150, 45.0), (298, 45.0)] {
            let mut v = clean.clone();
            for s in &mut v[at..] {
                s.soc = Some(soc);
            }
            assert_eq!(settle(&mut v), 0);
        }
    }
}
