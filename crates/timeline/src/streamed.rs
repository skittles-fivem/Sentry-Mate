//! Tesla's streaming records, which name none of their values: a record laid out otherwise than asked for reads as
//! values of other things (the heading as the latitude, the longitude as the range). What tells one from a real
//! reading:
//!
//! 1. what a car can send ([`record_possible`]);
//! 2. what is known of the car at about that time from an input that names its values ([`Known`]);
//! 3. for the records stored before they were checked as they came ([`bad_seconds`]): the samples around them.
//!
//! A reading is only ever bad when it is impossible, never when it is merely odd.

use model::Sample;

/// Samples at most this far apart in time are held against each other (ms).
pub const NEAR_MS: u64 = 120_000;
/// No pack gains or loses this many points of its battery % within [`NEAR_MS`].
const SOC_STEP_PCT: f64 = 20.0;
/// Nor its range this much (km).
const RANGE_STEP_KM: f64 = 150.0;
/// Two odometers of about the same moment may differ by this (km): another rounding, a lag.
const ODOMETER_SLACK_KM: f64 = 5.0;
/// A record with nothing of its own to judge it by goes with a bad one this near (ms).
const BESIDE_MS: u64 = 10_000;
/// A power this near (in degrees) to the car's latitude or longitude is one of them: about as far as a car goes within
/// [`NEAR_MS`].
const PLACE_DEG: f64 = 0.1;
/// Records with no other input near are left out by their own neighbours only when at least this many are
/// impossibly far from it, and at most a quarter as many agree with it.
const OWN_MIN: usize = 4;

/// The highest value a car's range can have (km), and its odometer (km): past them a value is no reading.
pub const MAX_RANGE_KM: f64 = 1_610.0;
pub const MAX_ODOMETER_KM: f64 = 2_000_000.0;

/// Takes the values no car can have out of an input's sample: a battery % outside 0 to 100, a range below 0 or
/// past [`MAX_RANGE_KM`], an odometer below 0 or past [`MAX_ODOMETER_KM`], and a position off the globe, 0,0 or a
/// placeholder, with its accuracy. (Half a position alone stays: an input may send the two apart.)
pub fn drop_impossible(s: &mut Sample) {
    let out = |v: Option<f64>, max: f64| v.is_some_and(|v| !(0.0..=max).contains(&v));
    if out(s.soc, 100.0) {
        (s.soc, s.soc_basis) = (None, None);
    }
    if out(s.soc_bms, 100.0) {
        s.soc_bms = None;
    }
    if out(s.extra.usable_soc, 100.0) {
        s.extra.usable_soc = None;
    }
    if out(s.range_km, MAX_RANGE_KM) {
        s.range_km = None;
    }
    if out(s.ideal_range_km, MAX_RANGE_KM) {
        s.ideal_range_km = None;
    }
    if out(s.odometer_km, MAX_ODOMETER_KM) {
        s.odometer_km = None;
    }
    let off =
        s.lat.is_some_and(|v| !(-90.0..=90.0).contains(&v)) || s.lon.is_some_and(|v| !(-180.0..=180.0).contains(&v));
    if off || s.lat.zip(s.lon).is_some_and(|(lat, lon)| !crate::real_fix(lat, lon)) {
        (s.lat, s.lon, s.gps_accuracy_m) = (None, None, None);
    }
}

/// Whether `s` has nothing but what a streaming record gives: a `vehicle_data` answer always has more (the charging
/// state, temperatures, tyres), so none is ever taken for a record.
pub fn is_record(s: &Sample) -> bool {
    *s == Sample {
        t_ms: s.t_ms,
        speed_kmh: s.speed_kmh,
        odometer_km: s.odometer_km,
        soc: s.soc,
        elevation_m: s.elevation_m,
        lat: s.lat,
        lon: s.lon,
        battery_power_kw: s.battery_power_kw,
        gear: s.gear,
        range_km: s.range_km,
        ..Sample::default()
    }
}

/// Whether every value of a record is one a car can send.
pub fn record_possible(s: &Sample) -> bool {
    let within = |v: Option<f64>, lo: f64, hi: f64| v.is_none_or(|v| (lo..=hi).contains(&v));
    // (before 2001: no time at all, another value in its place)
    s.t_ms >= 1_000_000_000_000
        && within(s.speed_kmh, 0.0, 403.0)
        && within(s.odometer_km, 0.0, MAX_ODOMETER_KM)
        && within(s.soc, 0.0, 100.0)
        && within(s.elevation_m, -500.0, 9_000.0)
        && within(s.battery_power_kw, -1_000.0, 1_500.0)
        && within(s.range_km, 0.0, MAX_RANGE_KM)
        && match (s.lat, s.lon) {
            (None, None) => true,
            (Some(lat), Some(lon)) => crate::real_fix(lat, lon),
            _ => false,
        }
}

/// The values two samples are held against each other by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Value {
    Position,
    Odometer,
    Soc,
    Range,
}

impl Value {
    const ALL: [Value; 4] = [Value::Position, Value::Odometer, Value::Soc, Value::Range];

    fn word(self) -> &'static str {
        match self {
            Value::Position => "position",
            Value::Odometer => "odometer",
            Value::Soc => "soc",
            Value::Range => "range",
        }
    }

    /// Whether `s` has a value of it that says something (a 0 is often no reading).
    fn of(self, s: &Sample) -> bool {
        match self {
            Value::Position => s.lat.zip(s.lon).is_some_and(|(lat, lon)| crate::real_fix(lat, lon)),
            Value::Odometer => s.odometer_km.is_some_and(|v| v > 0.0),
            Value::Soc => s.soc.is_some_and(|v| v > 0.0),
            Value::Range => s.range_km.is_some_and(|v| v > 0.0),
        }
    }

    /// Whether the record `s` has a value of it at all: a 0 is held against the others too, as [`Known::against`] does.
    fn has(self, s: &Sample) -> bool {
        match self {
            Value::Position => s.lat.is_some() && s.lon.is_some(),
            Value::Odometer => s.odometer_km.is_some(),
            Value::Soc => s.soc.is_some(),
            Value::Range => s.range_km.is_some(),
        }
    }

    /// Whether `a` and `b` can't both be the car's: `false` when either lacks the value.
    fn apart(self, a: &Sample, b: &Sample) -> bool {
        let near = a.t_ms.abs_diff(b.t_ms) <= NEAR_MS;
        match self {
            Value::Position => {
                let fix = |s: &Sample| Some((s.t_ms, s.lat?, s.lon?));
                fix(a).zip(fix(b)).is_some_and(|(a, b)| crate::fixes_apart(a, b))
            }
            Value::Odometer => a.odometer_km.zip(b.odometer_km).is_some_and(|(x, y)| {
                let (older, newer) = if a.t_ms <= b.t_ms { (x, y) } else { (y, x) };
                let hours = a.t_ms.abs_diff(b.t_ms) as f64 / 3_600_000.0;
                !(-ODOMETER_SLACK_KM..=ODOMETER_SLACK_KM + crate::MAX_FIX_KMH * hours).contains(&(newer - older))
            }),
            Value::Soc => near && a.soc.zip(b.soc).is_some_and(|(x, y)| (x - y).abs() > SOC_STEP_PCT),
            Value::Range => near && a.range_km.zip(b.range_km).is_some_and(|(x, y)| (x - y).abs() > RANGE_STEP_KM),
        }
    }
}

/// What a car's inputs that name their values last said of it: what a new streaming record is held against. Never
/// taken from a record, so a bad one can't become the measure of the next.
#[derive(Debug, Clone, Default)]
pub struct Known {
    /// Per [`Value::ALL`], the newest sample that has it.
    last: [Option<Sample>; Value::ALL.len()],
    /// The time of the newest sample.
    pub at_ms: Option<u64>,
}

impl Known {
    pub fn note(&mut self, s: &Sample) {
        self.at_ms = self.at_ms.max(Some(s.t_ms));
        let mut s = Sample {
            t_ms: s.t_ms,
            lat: s.lat,
            lon: s.lon,
            odometer_km: s.odometer_km,
            soc: s.soc,
            range_km: s.range_km,
            ..Sample::default()
        };
        drop_impossible(&mut s);
        for (v, last) in Value::ALL.into_iter().zip(&mut self.last) {
            if v.of(&s) && last.as_ref().is_none_or(|l| l.t_ms <= s.t_ms) {
                *last = Some(s.clone());
            }
        }
    }

    /// The value of the record `s` that can't be the car's, if one can't.
    pub fn against(&self, s: &Sample) -> Option<&'static str> {
        let mut all = Value::ALL.into_iter().zip(&self.last);
        all.find(|(v, last)| last.as_ref().is_some_and(|l| v.apart(l, s))).map(|(v, _)| v.word())
    }
}

/// The nearest samples of `by` (in time order) that have the value, at most [`NEAR_MS`] before (or at) and after `t`.
fn around<'a>(by: &[&'a Sample], v: Value, t: u64) -> (Option<&'a Sample>, Option<&'a Sample>) {
    let i = by.partition_point(|s| s.t_ms <= t);
    let near = |s: &&&Sample| s.t_ms.abs_diff(t) <= NEAR_MS;
    let before = by[..i].iter().rev().take_while(near).find(|s| v.of(s)).copied();
    let after = by[i..].iter().take_while(near).find(|s| v.of(s)).copied();
    (before, after)
}

/// What the samples `by` of an input that names its values say of a record's value: `Some(true)` it can't be the
/// car's, `Some(false)` it is, `None` they don't say. Those before and after must both be against it; for the
/// position and the odometer, which the car can't have jumped to, one side is enough with none on the other when
/// `one_side`.
fn said(by: &[&Sample], v: Value, s: &Sample, one_side: bool) -> Option<bool> {
    match around(by, v, s.t_ms) {
        (None, None) => None,
        (Some(a), Some(b)) => Some(v.apart(a, s) && v.apart(b, s)),
        (Some(x), None) | (None, Some(x)) if v.apart(x, s) => {
            (one_side && matches!(v, Value::Position | Value::Odometer)).then_some(true)
        }
        _ => Some(false),
    }
}

/// Whether the input `by`, whose samples around `s` are against its value, agrees with some other record near them:
/// one that never does reads that value otherwise, and says nothing of `s`.
fn fits(by: &[&Sample], records: &[&Sample], v: Value, s: &Sample) -> bool {
    let (before, after) = around(by, v, s.t_ms);
    before.into_iter().chain(after).any(|w| {
        let from = records.partition_point(|r| r.t_ms.saturating_add(NEAR_MS) < w.t_ms);
        records[from..].iter().take_while(|r| r.t_ms <= w.t_ms + NEAR_MS).any(|r| v.of(r) && !v.apart(w, r))
    })
}

/// A record's power that may be a coordinate: Tesla's stream gives whole kW.
fn odd_power(s: &Sample) -> Option<f64> {
    s.battery_power_kw.filter(|p| p.fract() != 0.0)
}

/// Whether the power `p` of the record `s` is the latitude or the longitude the samples `by` give the car just before
/// or after it. `None`: they give no position there. (Older servers stored a record with a heading past 90 in the
/// latitude's place without a position: its longitude, in the power, is all that is wrong with it.)
fn power_is_place(by: &[&Sample], s: &Sample, p: f64) -> Option<bool> {
    let (before, after) = around(by, Value::Position, s.t_ms);
    let at = |w: &Sample| [w.lat, w.lon].into_iter().flatten().any(|v| (v - p).abs() <= PLACE_DEG);
    before.or(after)?;
    Some(before.into_iter().chain(after).any(at))
}

/// The `vehicle_data` answers among the Tesla API's samples.
fn answers(tesla: &[Sample]) -> Vec<&Sample> {
    tesla.iter().filter(|s| !is_record(s)).collect()
}

/// Whether [`bad_seconds`] of these samples needs the other inputs: a record has a value no `vehicle_data` answer
/// near it says anything of, or a power that may be a place and no answer near it with one.
pub fn needs_others(tesla: &[Sample]) -> bool {
    let rest = answers(tesla);
    let open = |s: &Sample| {
        Value::ALL.into_iter().any(|v| v.has(s) && said(&rest, v, s, true).is_none())
            || odd_power(s).is_some_and(|p| power_is_place(&rest, s, p).is_none())
    };
    tesla.iter().any(|s| is_record(s) && record_possible(s) && open(s))
}

/// The seconds of the Tesla API's stored samples `tesla` (in time order) that are streaming records laid out
/// otherwise than asked for. `others`: the samples of other inputs that name their values, in time order (empty: not
/// needed, [`needs_others`]).
///
/// A record is bad when a value of it is impossible by itself, or against the `vehicle_data` answers around it
/// (`said`), or, where those say nothing, against another input's samples on both sides of it (one that agrees with
/// other records there), or, where no input says anything, against nearly all the records around it; or when its power
/// is the car's latitude or longitude (`power_is_place`). One with no value that can be judged is bad only beside a
/// bad one. A `vehicle_data` answer never is.
pub fn bad_seconds(tesla: &[Sample], others: &[&[Sample]]) -> Vec<u64> {
    let rest = answers(tesla);
    let others: Vec<Vec<&Sample>> = others.iter().map(|o| o.iter().collect()).collect();
    let records: Vec<&Sample> = tesla.iter().filter(|s| is_record(s)).collect();
    let mut bad = vec![false; records.len()];
    // the values nothing but the records themselves speaks of
    let mut open: Vec<(usize, Value)> = Vec::new();
    for (i, s) in records.iter().enumerate() {
        if !record_possible(s) {
            bad[i] = true;
            continue;
        }
        if let Some(p) = odd_power(s) {
            let other = || others.iter().find_map(|o| power_is_place(o, s, p));
            if power_is_place(&rest, s, p).or_else(other) == Some(true) {
                bad[i] = true;
                continue;
            }
        }
        for v in Value::ALL.into_iter().filter(|v| v.has(s)) {
            let other = || others.iter().find_map(|o| said(o, v, s, false).filter(|is| !is || fits(o, &records, v, s)));
            match said(&rest, v, s, true).or_else(other) {
                Some(is) => bad[i] |= is,
                None => open.push((i, v)),
            }
        }
    }
    // (against the records not found bad so far, before and after it)
    let found = bad.clone();
    for (i, v) in open.into_iter().filter(|(i, _)| !found[*i]) {
        let s = records[i];
        let count = |x: &mut dyn Iterator<Item = usize>| {
            let (mut apart, mut agree) = (0, 0);
            for j in x.take_while(|&j| records[j].t_ms.abs_diff(s.t_ms) <= NEAR_MS) {
                if !found[j] && v.of(records[j]) {
                    if v.apart(records[j], s) {
                        apart += 1;
                    } else {
                        agree += 1;
                    }
                }
            }
            (apart, agree)
        };
        let before = count(&mut (0..i).rev());
        let after = count(&mut (i + 1..records.len()));
        let (apart, agree) = (before.0 + after.0, before.1 + after.1);
        bad[i] |= before.0 > 0 && after.0 > 0 && apart >= OWN_MIN && agree * 4 <= apart;
    }
    let sure: Vec<u64> = records.iter().zip(&bad).filter(|(_, b)| **b).map(|(s, _)| s.t_ms).collect();
    for (i, s) in records.iter().enumerate() {
        if !bad[i] && !Value::ALL.into_iter().any(|v| v.has(s)) {
            let at = sure.partition_point(|&t| t < s.t_ms);
            let near = |t: &u64| t.abs_diff(s.t_ms) <= BESIDE_MS;
            bad[i] = sure[..at].last().is_some_and(near) || sure.get(at).is_some_and(near);
        }
    }
    records.iter().zip(&bad).filter(|(_, b)| **b).map(|(s, _)| s.t_ms).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::Gear;

    // made up, on the open sea
    const T: u64 = 1_800_000_000_000;

    /// The car `s` seconds on, 72 km/h eastwards, as a record.
    fn record(s: u64) -> Sample {
        Sample {
            t_ms: T + s * 1000,
            speed_kmh: Some(72.0),
            odometer_km: Some(20_000.0 + s as f64 * 0.02),
            soc: Some(80.0),
            elevation_m: Some(3.0),
            lat: Some(12.5),
            lon: Some(-45.25 + s as f64 * 0.000_18),
            battery_power_kw: Some(12.0),
            gear: Some(Gear::D),
            range_km: Some(400.0),
            ..Sample::default()
        }
    }

    /// The same as a `vehicle_data` answer.
    fn answer(s: u64) -> Sample {
        Sample { charging: Some(false), outside_temp_c: Some(12.0), elevation_m: None, ..record(s) }
    }

    /// A record whose items stood elsewhere: each value alone is one a car can send.
    fn moved(s: u64) -> Sample {
        Sample { soc: Some(7.0), lat: Some(71.0), lon: Some(12.5), range_km: Some(20.0), ..record(s) }
    }

    fn drive() -> Vec<Sample> {
        (0..600).map(|s| if s % 5 == 0 { answer(s) } else { record(s) }).collect()
    }

    #[test]
    fn a_real_drive_has_none() {
        assert!(bad_seconds(&drive(), &[]).is_empty());
        assert!(!needs_others(&drive()));
        let alone: Vec<Sample> = (0..600).map(record).collect();
        assert!(bad_seconds(&alone, &[]).is_empty());
        assert!(needs_others(&alone));
    }

    #[test]
    fn moved_records_are_found_among_the_answers_and_no_answer_is() {
        let mut d = drive();
        for (s, x) in (0..).zip(&mut d) {
            if (100..200).contains(&s) && s % 5 != 0 {
                *x = moved(s);
            }
        }
        let want: Vec<u64> = (100..200).filter(|s| s % 5 != 0).map(|s| T + s * 1000).collect();
        assert_eq!(bad_seconds(&d, &[]), want);
        // an answer that is odd itself is no record: it stays, and takes no real record with it
        d[300] = Sample { soc: Some(7.0), ..answer(300) };
        assert_eq!(bad_seconds(&d, &[]), want);
    }

    #[test]
    fn a_value_no_car_has_is_enough() {
        for bad in [
            Sample { range_km: Some(-20.0), ..record(1) },
            Sample { soc: Some(101.0), ..record(1) },
            Sample { lon: None, ..record(1) },
            Sample { battery_power_kw: Some(20_000.0), ..record(1) },
        ] {
            assert_eq!(bad_seconds(&[record(0), bad, record(2)], &[]), [T + 1000]);
        }
    }

    #[test]
    fn a_drop_the_next_answer_confirms_stays() {
        // the pack's % worked out again: 80, then 55 from there on, in every input
        let mut d = drive();
        for s in &mut d[300..] {
            s.soc = Some(55.0);
        }
        assert!(bad_seconds(&d, &[]).is_empty());
        let alone: Vec<Sample> = d.iter().filter(|s| is_record(s)).cloned().collect();
        assert!(bad_seconds(&alone, &[]).is_empty());
    }

    #[test]
    fn a_power_that_is_the_cars_longitude_is_enough() {
        // the heading past 90 in the latitude's place, stored without a position: all else goes with the answers
        let power = |s: u64, kw: f64| Sample {
            lat: None,
            lon: None,
            gear: None,
            range_km: None,
            battery_power_kw: Some(kw),
            ..record(s)
        };
        let mut d = drive();
        d[101] = power(101, -45.232);
        d[201] = power(201, -45.0);
        d[301] = power(301, -20.5);
        assert_eq!(bad_seconds(&d, &[]), [T + 101_000], "whole kW, or no place of the car's, stay");
        // no answer near: another input's position tells
        let few = [record(299), power(300, -45.196), record(301)];
        assert!(needs_others(&few));
        let other = [answer(280), answer(330)];
        assert_eq!(bad_seconds(&few, &[&other]), [T + 300_000]);
        assert!(bad_seconds(&few, &[]).is_empty(), "nothing says");
    }

    #[test]
    fn a_zero_is_judged_and_a_real_one_stays() {
        let mut d = drive();
        d[101].soc = Some(0.0);
        d[201].range_km = Some(0.0);
        d[301].odometer_km = Some(0.0);
        assert_eq!(bad_seconds(&d, &[]), [T + 101_000, T + 201_000, T + 301_000]);
        // a pack that does run empty
        let mut d = drive();
        for (s, x) in (0..).zip(&mut d) {
            let left = if s < 300 { 1.0 } else { 0.0 };
            (x.soc, x.range_km) = (Some(3.0 * left), Some(12.0 * left));
        }
        assert!(bad_seconds(&d, &[]).is_empty());
        let alone: Vec<Sample> = d.into_iter().filter(is_record).collect();
        assert!(bad_seconds(&alone, &[]).is_empty());
    }

    #[test]
    fn with_no_answers_the_other_inputs_or_the_records_around_tell() {
        let mut alone: Vec<Sample> = (0..600).map(record).collect();
        alone[300] = Sample { soc: Some(7.0), ..record(300) };
        assert_eq!(bad_seconds(&alone, &[]), [T + 300_000], "by the records around it");
        let few = [record(299), alone[300].clone(), record(301)];
        let other = [answer(280), answer(330)];
        assert_eq!(bad_seconds(&few, &[&other]), [T + 300_000], "by another input");
        assert!(bad_seconds(&few, &[&other[..1]]).is_empty(), "one side alone is not enough for a %");
        assert!(bad_seconds(&few, &[]).is_empty(), "nothing says");
        // an input that reads the % otherwise all along says nothing of it
        let otherwise = other.map(|s| Sample { soc: Some(30.0), ..s });
        assert!(bad_seconds(&few, &[&otherwise]).is_empty());
    }

    #[test]
    fn a_record_with_nothing_to_judge_goes_with_a_bad_one_beside_it() {
        let bare = |s: u64| Sample { t_ms: T + s * 1000, speed_kmh: Some(3.0), ..Sample::default() };
        let mut d = drive();
        d[101] = moved(101);
        d[103] = bare(103);
        d[203] = bare(203);
        assert_eq!(bad_seconds(&d, &[]), [T + 101_000, T + 103_000]);
    }

    #[test]
    fn a_new_record_is_held_against_what_is_known() {
        let mut k = Known::default();
        assert_eq!(k.against(&moved(0)), None, "nothing known yet");
        k.note(&answer(0));
        assert_eq!(k.against(&record(2)), None);
        assert_eq!(k.against(&moved(2)), Some("position"));
        assert_eq!(k.against(&Sample { soc: Some(7.0), ..record(2) }), Some("soc"));
        assert_eq!(k.against(&Sample { odometer_km: Some(80.0), ..record(2) }), Some("odometer"));
        assert_eq!(k.against(&Sample { odometer_km: Some(20_400.0), ..record(2) }), Some("odometer"));
        assert_eq!(k.against(&Sample { range_km: Some(40.0), ..record(2) }), Some("range"));
        // long after, only what no time makes possible
        assert_eq!(k.against(&Sample { soc: Some(30.0), odometer_km: Some(20_300.0), ..record(4 * 3600) }), None);
    }

    #[test]
    fn values_no_car_has_are_taken_out_alone() {
        let mut s = Sample { soc: Some(-1.0), range_km: Some(-20.0), lat: Some(120.0), ..answer(0) };
        drop_impossible(&mut s);
        assert_eq!((s.soc, s.range_km, s.lat, s.lon), (None, None, None, None));
        assert_eq!((s.odometer_km, s.gear), (Some(20_000.0), Some(Gear::D)));
        let mut whole = answer(0);
        drop_impossible(&mut whole);
        assert_eq!(whole, answer(0));
        let mut half = Sample { t_ms: T, lat: Some(12.5), ..Sample::default() };
        drop_impossible(&mut half);
        assert_eq!(half.lat, Some(12.5), "sent apart from its longitude");
    }
}
