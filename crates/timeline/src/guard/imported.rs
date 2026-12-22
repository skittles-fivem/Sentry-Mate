//! What a file import brought (a TeslaMate database, TeslaFi's exports), judged by the gate's rules where the history
//! reads it: the files are the readings of other programs, with the same faults a live input can have. What is stored
//! stays as the file gave it, so what was imported long ago is covered too, with nothing to import again.
//!
//! - Samples ([`settle_samples`]) and a charge's points ([`settle_points`]): without the values no car can have and
//!   those that jump away and come back. A place too: both sides of a true jump (out of a tunnel, off a ferry) stay.
//! - Some columns of samples read alone: [`column_odd`] tells which may hold one, so only those days are read whole.
//! - Finished drives and charges ([`settle_drive`], [`settle_charge`]): the file's own rows, which its samples can
//!   contradict. A row that looks right is never touched, nor are its samples read ([`drive_odd`], [`charge_odd`]);
//!   of one that looks odd, a value goes only where the samples of its own time say another, or no car can have it.

use super::{
    CHARGER_A, CHARGER_KW, CHARGER_V, INSIDE_C, MAX_ODOMETER_KM, MAX_RANGE_KM, OUTSIDE_C, POWER_KW, Reading, SPEED_KMH,
    SPEED_STEP_KMH, TRACK_KMH, Value, at_odds, bounds_of, drop_impossible, leave_out, most_power_kw, settle,
    speed_jumps, value_of,
};
use crate::calc::haversine_km;
use crate::{FIX_PLACEHOLDER_DEG, MAX_FIX_KMH, real_fix};
use model::{Charge, ChargePoint, Drive, Position, Sample, Source};
use std::ops::RangeInclusive;

/// What a battery's temperature can be (C).
const BATTERY_C: RangeInclusive<f64> = -60.0..=150.0;
/// The energy (kWh) one point of battery % can stand for in a charge: past either end its samples are looked at.
const KWH_PER_PCT: RangeInclusive<f64> = 0.4..=1.6;

/// Takes out of an import's samples (in time order) the values no car can have and those that jump away and back; the
/// other values of those samples stay. How many samples or values it was.
pub fn settle_samples(points: &mut [Sample]) -> u64 {
    let mut n = 0;
    for s in points.iter_mut() {
        n += u64::from(drop_impossible(s));
    }
    n += settle(points);
    let v = Value::Position;
    n + leave_out(points, |s| v.read(s), |a, b| v.apart(a, b), |_, _| false, |s| v.clear(s))
}

/// [`super::jumps_in`] of an import's samples, whose places are judged too.
pub fn jumps_in(points: &[Sample], from: u64, to: u64) -> bool {
    let v = Value::Position;
    let mut last = None;
    let mut places = points.iter().take_while(|s| s.t_ms < to).filter_map(|s| v.read(s));
    super::jumps_in(points, from, to)
        || places.any(|r| last.replace(r).is_some_and(|l| r.t_ms >= from && v.apart(l, r)))
}

/// The same of the points of a charge.
pub fn settle_points(points: &mut [ChargePoint]) -> u64 {
    let mut n = 0;
    for p in points.iter_mut() {
        for (v, within) in [
            (&mut p.soc, 0.0..=100.0),
            (&mut p.range_km, 0.0..=MAX_RANGE_KM),
            (&mut p.power_kw, CHARGER_KW),
            (&mut p.voltage_v, CHARGER_V),
            (&mut p.current_a, CHARGER_A),
            (&mut p.battery_temp_c, BATTERY_C),
        ] {
            n += u64::from(drop_past(v, &within));
        }
    }
    let soc = |p: &ChargePoint| Some(Reading { t_ms: p.t_ms, x: p.soc?, y: 0.0 });
    let zero = |v: Value| move |a: Reading, b: Reading| v.sudden_zero(Some(a), b);
    n += leave_out(points, soc, |a, b| Value::Soc.apart(a, b), zero(Value::Soc), |p| p.soc = None);
    let range = |p: &ChargePoint| Some(Reading { t_ms: p.t_ms, x: p.range_km?, y: 0.0 });
    n + leave_out(points, range, |a, b| Value::Range.apart(a, b), zero(Value::Range), |p| p.range_km = None)
}

/// Whether the samples' column `name` (as the db names it) of the times `t_ms` may hold a value [`settle_samples`]
/// takes out, or one that what comes after it may say is wrong. A quick look at one column: `true` says only that the
/// samples have to be read whole.
pub fn column_odd(name: &str, t_ms: &[u64], col: &[Option<f64>]) -> bool {
    let within = match name {
        // (what the speed beside it allows is not known here: standing, the least)
        "battery_power_kw" => *POWER_KW.start()..=most_power_kw(0.0),
        "lat" => -90.0..=90.0,
        "lon" => -180.0..=180.0,
        _ => match bounds_of(name) {
            Some(within) => within,
            None => return false,
        },
    };
    let place = matches!(name, "lat" | "lon");
    let no_place = |x: f64| place && (x == 0.0 || (x.abs() - FIX_PLACEHOLDER_DEG).abs() < 1e-6);
    let value = value_of(name);
    let apart = |a: Reading, b: Reading| match (value, name) {
        (Some(v), _) => v.doubtful(a, b),
        (None, "speed_kmh") => speed_jumps(a, b),
        (None, "lat" | "lon") => degrees_apart(a, b),
        _ => false,
    };
    let mut last: Option<Reading> = None;
    for (t, v) in t_ms.iter().zip(col) {
        let Some(x) = *v else { continue };
        let r = Reading { t_ms: *t, x, y: 0.0 };
        if !within.contains(&x) || no_place(x) || last.is_some_and(|l| apart(l, r)) {
            return true;
        }
        last = Some(r);
    }
    false
}

/// Whether a latitude or a longitude alone changed by so much that the place it is of may be too far from the last one
/// (about half of what [`crate::fixes_apart`] allows a place: a jump may lie in both).
fn degrees_apart(a: Reading, b: Reading) -> bool {
    const KM_PER_DEG: f64 = 111.2;
    let hours = a.t_ms.abs_diff(b.t_ms) as f64 / 3_600_000.0;
    (a.x - b.x).abs() * KM_PER_DEG > 5.0 + 100.0 * hours
}

/// Clears of the samples' column `name` what is not in `judged` (the samples of the same times after
/// [`settle_samples`], in time order).
pub fn keep_judged(name: &str, t_ms: &[u64], col: &mut [Option<f64>], judged: &[Sample]) {
    let read: fn(&Sample) -> Option<f64> = match name {
        "soc" => |s| s.soc,
        "soc_bms" => |s| s.soc_bms,
        "range_km" => |s| s.range_km,
        "ideal_range_km" => |s| s.ideal_range_km,
        "odometer_km" => |s| s.odometer_km,
        "speed_kmh" => |s| s.speed_kmh,
        "battery_power_kw" => |s| s.battery_power_kw,
        "elevation_m" => |s| s.elevation_m,
        "outside_temp_c" => |s| s.outside_temp_c,
        "inside_temp_c" => |s| s.inside_temp_c,
        "battery_temp_c" => |s| s.battery_temp_c,
        "charger_voltage_v" => |s| s.charger_voltage_v,
        "charger_current_a" => |s| s.charger_current_a,
        "charge_power_kw" => |s| s.charge_power_kw,
        "tpms_fl_bar" => |s| s.tpms_bar[0],
        "tpms_fr_bar" => |s| s.tpms_bar[1],
        "tpms_rl_bar" => |s| s.tpms_bar[2],
        "tpms_rr_bar" => |s| s.tpms_bar[3],
        "lat" => |s| s.lat,
        "lon" => |s| s.lon,
        _ => return,
    };
    let mut at = 0;
    for (t, v) in t_ms.iter().zip(col) {
        while judged.get(at).is_some_and(|s| s.t_ms < *t) {
            at += 1;
        }
        if judged.get(at).is_some_and(|s| s.t_ms == *t && read(s).is_none()) {
            *v = None;
        }
    }
}

/// Clears a value that is not `within`; whether it did.
fn drop_past(v: &mut Option<f64>, within: &RangeInclusive<f64>) -> bool {
    let past = v.is_some_and(|x| !within.contains(&x));
    if past {
        *v = None;
    }
    past
}

/// A value of a row at its start and at its end.
type Ends = [Option<Reading>; 2];

/// Whether a car can have the reading at all.
fn possible(v: Value, r: Reading) -> bool {
    match v {
        Value::Position => real_fix(r.x, r.y),
        Value::Odometer => (0.0..=MAX_ODOMETER_KM).contains(&r.x),
        Value::Soc => (0.0..=100.0).contains(&r.x),
        Value::Range => (0.0..=MAX_RANGE_KM).contains(&r.x),
    }
}

/// Whether a car can't have one of the two, or not both.
fn ends_odd(v: Value, [a, b]: Ends) -> bool {
    a.is_some_and(|r| !possible(v, r))
        || b.is_some_and(|r| !possible(v, r))
        || a.zip(b).is_some_and(|(a, b)| v.apart(a, b))
}

/// How much more the value is at the end than at the start.
fn gained([a, b]: Ends) -> Option<f64> {
    a.zip(b).map(|(a, b)| b.x - a.x)
}

/// A row's ends as its samples have them (`seen`: their first and last reading): one that is none, or that the
/// samples' can't be beside, is theirs. With no samples to tell, two ends that can't both be are both left out.
fn ends_by(v: Value, was: Ends, seen: Ends) -> Ends {
    let mut now = was;
    for (n, s) in now.iter_mut().zip(seen) {
        let Some(r) = *n else { continue };
        if !possible(v, r) || s.is_some_and(|s| v.apart(s, r)) {
            *n = s.map(|s| Reading { t_ms: r.t_ms, ..s });
        }
    }
    let told = seen.iter().any(Option::is_some);
    if !told && now[0].zip(now[1]).is_some_and(|(a, b)| v.apart(a, b)) {
        return [None, None];
    }
    now
}

/// The first and the last reading of `v` there is.
fn first_and_last(mut all: impl DoubleEndedIterator<Item = Reading>) -> Ends {
    let first = all.next();
    [first, all.next_back().or(first)]
}

/// The most of some values.
fn most(all: impl Iterator<Item = f64>) -> Option<f64> {
    all.reduce(f64::max)
}

/// A place of a row as a sample, to judge its values by the same rules.
fn sample_of(p: &Position) -> Sample {
    Sample {
        t_ms: p.t_ms,
        lat: Some(p.lat),
        lon: Some(p.lon),
        elevation_m: p.elevation_m,
        speed_kmh: p.speed_kmh,
        battery_power_kw: p.power_kw,
        soc: p.soc,
        odometer_km: p.odometer_km,
        range_km: p.range_km,
        outside_temp_c: p.outside_temp_c,
        inside_temp_c: p.inside_temp_c,
        ..Sample::default()
    }
}

/// Whether a place of a row has a value no car can have.
fn place_odd(p: Option<&Position>) -> bool {
    p.is_some_and(|p| drop_impossible(&mut sample_of(p)))
}

/// Takes out of a row's place the values no car can have; the place itself with them when it is none.
fn settle_place(at: &mut Option<Position>) {
    let Some(p) = at else { return };
    let mut s = sample_of(p);
    if !drop_impossible(&mut s) {
        return;
    }
    if s.lat.is_none() {
        *at = None;
        return;
    }
    p.elevation_m = s.elevation_m;
    p.speed_kmh = s.speed_kmh;
    p.power_kw = s.battery_power_kw;
    (p.soc, p.odometer_km, p.range_km) = (s.soc, s.odometer_km, s.range_km);
    (p.outside_temp_c, p.inside_temp_c) = (s.outside_temp_c, s.inside_temp_c);
}

/// The value of a row's place that goes by `v` is what the row's own became.
fn same_in_place(at: Option<&mut Position>, v: Value, now: Option<Reading>) {
    let Some(p) = at else { return };
    let x = now.map(|r| r.x);
    match v {
        Value::Position => {}
        Value::Odometer => p.odometer_km = p.odometer_km.and(x),
        Value::Soc => p.soc = p.soc.and(x),
        Value::Range => p.range_km = p.range_km.and(x),
    }
}

fn hours(start_ms: u64, end_ms: u64) -> f64 {
    end_ms.saturating_sub(start_ms) as f64 / 3_600_000.0
}

/// Whether no car drives this far (km) in the time.
fn too_far(km: f64, hours: f64) -> bool {
    !(0.0..=5.0 + MAX_FIX_KMH * hours).contains(&km)
}

/// Whether no car has the power, at a drive's highest speed.
fn too_strong(kw: f64, speed_kmh: Option<f64>) -> bool {
    !POWER_KW.contains(&kw) || speed_kmh.is_some_and(|v| kw > most_power_kw(v))
}

fn drive_ends(d: &Drive, v: Value) -> Ends {
    let at = |t_ms: u64, x: Option<f64>| x.map(|x| Reading { t_ms, x, y: 0.0 });
    let place = |t_ms: u64, p: &Option<Position>| p.as_ref().map(|p| Reading { t_ms, x: p.lat, y: p.lon });
    match v {
        Value::Position => [place(d.start_ms, &d.start), place(d.end_ms, &d.end)],
        Value::Odometer => [at(d.start_ms, d.start_odometer_km), at(d.end_ms, d.end_odometer_km)],
        Value::Soc => [at(d.start_ms, d.start_soc), at(d.end_ms, d.end_soc)],
        Value::Range => [at(d.start_ms, d.start_range_km), at(d.end_ms, d.end_range_km)],
    }
}

/// Whether something of an imported drive can't be, or is rare enough to look at its samples ([`settle_drive`]). It
/// reads the row alone, and says nothing is wrong of nearly every one.
pub fn drive_odd(d: &Drive) -> bool {
    let ends = Value::ALL.map(|v| drive_ends(d, v));
    if Value::ALL.into_iter().zip(ends).any(|(v, e)| ends_odd(v, e)) {
        return true;
    }
    let [place, odometer, soc, range] = ends;
    if soc.into_iter().zip(range).any(|(s, r)| s.zip(r).is_some_and(|(s, r)| at_odds(s, r))) {
        return true;
    }
    let km = d.distance_km;
    if km.is_some_and(|km| too_far(km, hours(d.start_ms, d.end_ms))) {
        return true;
    }
    // (more than a long way downhill gives back, or far more gone than the way takes)
    let off = |change: Option<f64>, up: f64, down: f64, per_km: f64| {
        change.is_some_and(|c| c > up || km.is_some_and(|km| -c > down + per_km * km))
    };
    if off(gained(soc), 5.0, 10.0, 0.6) || off(gained(range), 50.0, 50.0, 2.0) {
        return true;
    }
    if let Some(km) = km {
        let line = place[0].zip(place[1]).map(|(a, b)| haversine_km((a.x, a.y), (b.x, b.y)));
        if gained(odometer).is_some_and(|o| (o - km).abs() > 5.0 + 0.1 * km)
            || line.is_some_and(|l| l > 10.0 + 1.05 * km)
        {
            return true;
        }
    }
    d.speed_max_kmh.is_some_and(|v| !SPEED_KMH.contains(&v) || v > TRACK_KMH)
        || d.power_max_kw.is_some_and(|p| too_strong(p, d.speed_max_kmh))
        || d.power_min_kw.is_some_and(|p| !POWER_KW.contains(&p))
        || d.outside_temp_avg_c.is_some_and(|c| !OUTSIDE_C.contains(&c))
        || d.inside_temp_avg_c.is_some_and(|c| !INSIDE_C.contains(&c))
        || place_odd(d.start.as_ref())
        || place_odd(d.end.as_ref())
}

/// Puts right an imported drive that looked odd ([`drive_odd`]) by `samples`, those of its time as [`settle_samples`]
/// left them: a value they can't be beside is theirs, one no car can have is theirs or none, and what was worked out
/// from it goes with it. Everything else stays as the file gave it.
pub fn settle_drive(d: &mut Drive, samples: &[Sample]) {
    let odometer = gained(drive_ends(d, Value::Odometer));
    let mut changed = [false; Value::ALL.len()];
    for (v, changed) in Value::ALL.into_iter().zip(&mut changed) {
        let was = drive_ends(d, v);
        let now = ends_by(v, was, first_and_last(samples.iter().filter_map(|s| v.read(s))));
        if now == was {
            continue;
        }
        *changed = true;
        let [a, b] = now.map(|r| r.map(|r| r.x));
        match v {
            Value::Position => {
                move_place(&mut d.start, was[0], now[0]);
                move_place(&mut d.end, was[1], now[1]);
            }
            Value::Odometer => (d.start_odometer_km, d.end_odometer_km) = (a, b),
            Value::Soc => (d.start_soc, d.end_soc) = (a, b),
            Value::Range => (d.start_range_km, d.end_range_km) = (a, b),
        }
        if was[0] != now[0] {
            same_in_place(d.start.as_mut(), v, now[0]);
        }
        if was[1] != now[1] {
            same_in_place(d.end.as_mut(), v, now[1]);
        }
        if v == Value::Position {
            // (the file's address and place were of where it had the car)
            if was[0] != now[0] {
                (d.start_address, d.start_place) = (None, None);
            }
            if was[1] != now[1] {
                (d.end_address, d.end_place) = (None, None);
            }
        }
    }
    settle_place(&mut d.start);
    settle_place(&mut d.end);
    let [_, odometer_changed, _, range_changed] = changed;
    let long = hours(d.start_ms, d.end_ms);
    let far = d.distance_km.is_some_and(|km| too_far(km, long));
    let of_odometer = d.distance_km.zip(odometer).is_some_and(|(km, o)| (km - o).abs() < 1.0);
    if far || (odometer_changed && of_odometer) {
        d.distance_km = gained(drive_ends(d, Value::Odometer)).filter(|km| !too_far(*km, long));
    }
    // (TeslaMate's energy is worked out from the range that went)
    if range_changed && d.source == Source::Teslamate {
        d.energy_used_kwh = None;
    }
    let fastest = most(samples.iter().filter_map(|s| s.speed_kmh));
    if let Some(v) = d.speed_max_kmh {
        let past = !SPEED_KMH.contains(&v);
        if past || (v > TRACK_KMH && fastest.is_some_and(|f| v > f + SPEED_STEP_KMH)) {
            d.speed_max_kmh = fastest;
        }
    }
    if d.power_max_kw.is_some_and(|p| too_strong(p, d.speed_max_kmh)) {
        d.power_max_kw = most(samples.iter().filter_map(|s| s.battery_power_kw));
    }
    if d.power_min_kw.is_some_and(|p| !POWER_KW.contains(&p)) {
        d.power_min_kw = samples.iter().filter_map(|s| s.battery_power_kw).reduce(f64::min);
    }
    drop_past(&mut d.outside_temp_avg_c, &OUTSIDE_C);
    drop_past(&mut d.inside_temp_avg_c, &INSIDE_C);
}

/// A row's place where the samples have the car (`was`: where the row had it), or none.
fn move_place(at: &mut Option<Position>, was: Option<Reading>, now: Option<Reading>) {
    if was == now {
        return;
    }
    let Some(r) = now else {
        *at = None;
        return;
    };
    if let Some(p) = at {
        (p.lat, p.lon, p.elevation_m) = (r.x, r.y, None);
    }
}

fn charge_ends(ch: &Charge, v: Value) -> Ends {
    let at = |t_ms: u64, x: Option<f64>| x.map(|x| Reading { t_ms, x, y: 0.0 });
    match v {
        Value::Soc => [at(ch.start_ms, ch.start_soc), at(ch.end_ms, ch.end_soc)],
        Value::Range => [at(ch.start_ms, ch.start_range_km), at(ch.end_ms, ch.end_range_km)],
        Value::Position | Value::Odometer => [None, None],
    }
}

/// [`drive_odd`] of an imported charge.
pub fn charge_odd(ch: &Charge) -> bool {
    let (soc, range) = (charge_ends(ch, Value::Soc), charge_ends(ch, Value::Range));
    if ends_odd(Value::Soc, soc)
        || ends_odd(Value::Range, range)
        || soc.into_iter().zip(range).any(|(s, r)| s.zip(r).is_some_and(|(s, r)| at_odds(s, r)))
    {
        return true;
    }
    // (a battery % that went down, or rose by far more or less than the energy it took)
    let by_energy = |gain: f64| {
        let kwh = ch.energy_added_kwh.filter(|_| gain > 10.0);
        kwh.is_some_and(|kwh| !KWH_PER_PCT.contains(&(kwh / gain)))
    };
    gained(soc).is_some_and(|g| g < -5.0 || by_energy(g))
        || gained(range).is_some_and(|g| g < -50.0)
        || ch.power_max_kw.is_some_and(|p| !CHARGER_KW.contains(&p))
        || ch.charger_voltage_max_v.is_some_and(|v| !CHARGER_V.contains(&v))
        || ch.energy_added_kwh.is_some_and(|k| k < 0.0)
        || ch.energy_used_kwh.is_some_and(|k| k < 0.0)
        || ch.outside_temp_avg_c.is_some_and(|c| !OUTSIDE_C.contains(&c))
        || ch.battery_temp_avg_c.is_some_and(|c| !BATTERY_C.contains(&c))
        || place_odd(ch.position.as_ref())
}

/// [`settle_drive`] of an imported charge that looked odd ([`charge_odd`]), by its own `points` as [`settle_points`]
/// left them.
pub fn settle_charge(ch: &mut Charge, points: &[ChargePoint]) {
    let placed = ch.position.is_some();
    settle_place(&mut ch.position);
    if placed && ch.position.is_none() {
        (ch.address, ch.place) = (None, None);
    }
    for v in [Value::Soc, Value::Range] {
        let read = |p: &ChargePoint| if v == Value::Soc { p.soc } else { p.range_km };
        let seen = points.iter().filter_map(|p| Some(Reading { t_ms: p.t_ms, x: read(p)?, y: 0.0 }));
        let was = charge_ends(ch, v);
        let now = ends_by(v, was, first_and_last(seen));
        if now == was {
            continue;
        }
        let ends = (now[0].map(|r| r.x), now[1].map(|r| r.x));
        if v == Value::Soc {
            (ch.start_soc, ch.end_soc) = ends;
        } else {
            (ch.start_range_km, ch.end_range_km) = ends;
        }
        if was[0] != now[0] {
            same_in_place(ch.position.as_mut(), v, now[0]);
        }
    }
    if ch.power_max_kw.is_some_and(|p| !CHARGER_KW.contains(&p)) {
        ch.power_max_kw = most(points.iter().filter_map(|p| p.power_kw));
    }
    if ch.charger_voltage_max_v.is_some_and(|v| !CHARGER_V.contains(&v)) {
        ch.charger_voltage_max_v = None;
    }
    let energy = 0.0..=f64::MAX;
    drop_past(&mut ch.energy_added_kwh, &energy);
    drop_past(&mut ch.energy_used_kwh, &energy);
    drop_past(&mut ch.outside_temp_avg_c, &OUTSIDE_C);
    drop_past(&mut ch.battery_temp_avg_c, &BATTERY_C);
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used, clippy::float_cmp)]
    use super::*;
    use model::{ChargeKind, Inputs};

    // made up, on the open sea
    const T: u64 = 1_700_000_000_000;

    /// The car `s` seconds on, 36 km/h eastwards.
    fn car(s: u64) -> Sample {
        Sample {
            t_ms: T + s * 1000,
            speed_kmh: Some(36.0),
            odometer_km: Some(20_000.0 + s as f64 * 0.01),
            soc: Some(80.0),
            range_km: Some(400.0),
            lat: Some(40.0),
            lon: Some(-20.0 + s as f64 * 0.000_117),
            battery_power_kw: Some(6.0),
            outside_temp_c: Some(12.0),
            ..Sample::default()
        }
    }

    fn place(s: &Sample) -> Option<Position> {
        Some(Position {
            t_ms: s.t_ms,
            lat: s.lat.unwrap(),
            lon: s.lon.unwrap(),
            soc: s.soc,
            odometer_km: s.odometer_km,
            range_km: s.range_km,
            ..Position::default()
        })
    }

    /// A drive of [`car`]'s first 20 minutes, as a file has it.
    fn drive() -> Drive {
        let (a, b) = (car(0), car(1200));
        Drive {
            id: 1,
            car: 1,
            start_ms: a.t_ms,
            end_ms: b.t_ms,
            start: place(&a),
            end: place(&b),
            start_place: None,
            end_place: None,
            start_address: Some("Made-up Street 1".into()),
            end_address: Some("Made-up Street 2".into()),
            start_odometer_km: a.odometer_km,
            end_odometer_km: b.odometer_km,
            distance_km: Some(12.0),
            speed_max_kmh: Some(36.0),
            power_max_kw: Some(6.0),
            power_min_kw: Some(-2.0),
            energy_used_kwh: Some(2.0),
            start_soc: a.soc,
            end_soc: b.soc,
            start_range_km: a.range_km,
            end_range_km: b.range_km,
            outside_temp_avg_c: Some(12.0),
            inside_temp_avg_c: Some(20.0),
            ascent_m: None,
            descent_m: None,
            source: Source::Teslamate,
            inputs: Inputs::NONE,
            rules_version: 0,
        }
    }

    fn charge() -> Charge {
        Charge {
            id: 1,
            car: 1,
            start_ms: T,
            end_ms: T + 3_600_000,
            position: place(&Sample { soc: None, range_km: None, ..car(0) }),
            place: None,
            address: None,
            kind: Some(ChargeKind::Dc),
            charger_phases_max: None,
            charger_voltage_max_v: None,
            energy_added_kwh: Some(7.0),
            energy_used_kwh: None,
            energy_spans: None,
            start_soc: Some(70.0),
            end_soc: Some(80.0),
            start_range_km: Some(350.0),
            end_range_km: Some(400.0),
            power_max_kw: Some(11.0),
            outside_temp_avg_c: None,
            battery_temp_avg_c: None,
            cost: None,
            source: Source::Teslamate,
            inputs: Inputs::NONE,
            rules_version: 0,
        }
    }

    fn curve() -> Vec<ChargePoint> {
        (0..=60)
            .map(|m| ChargePoint {
                t_ms: T + m * 60_000,
                power_kw: Some(7.0),
                soc: Some(70.0 + (m / 6) as f64),
                range_km: Some(350.0 + (m / 6) as f64 * 5.0),
                ..ChargePoint::default()
            })
            .collect()
    }

    #[test]
    fn one_wrong_record_loses_its_wrong_values_alone() {
        let mut v: Vec<Sample> = (0..600).map(car).collect();
        v[300] = Sample { soc: Some(3.0), range_km: Some(-57.0), lat: Some(-20.0), lon: Some(40.0), ..car(300) };
        v[400].odometer_km = Some(12.5);
        v[500].speed_kmh = Some(390.0);
        assert!(jumps_in(&v, T, T + 600_000) && !jumps_in(&v, T, T + 300_000));
        assert!(settle_samples(&mut v) > 0);
        let bad = Sample { soc: None, range_km: None, lat: None, lon: None, ..car(300) };
        assert_eq!(v[300], bad, "its speed, odometer and temperature stay");
        assert_eq!((v[400].odometer_km, v[400].soc), (None, Some(80.0)));
        assert_eq!(v[500].speed_kmh, None);
        let others = |i: &usize| ![300, 400, 500].contains(i);
        assert!((0..600).filter(others).all(|i| v[i] == car(i as u64)), "nothing else changed");
    }

    #[test]
    fn a_right_file_is_not_touched() {
        let same = |v: Vec<Sample>, what: &str| {
            let mut got = v.clone();
            assert_eq!(settle_samples(&mut got), 0, "{what}");
            assert_eq!(got, v, "{what}");
        };
        same((0..3000).map(car).collect(), "a drive");
        // a fast charge read once a minute
        let charged = |m: u64| Sample {
            t_ms: T + m * 60_000,
            soc: Some(10.0 + 5.0 * m as f64),
            range_km: Some(40.0 + 25.0 * m as f64),
            speed_kmh: Some(0.0),
            ..Sample::default()
        };
        same((0..16).map(charged).collect(), "a fast charge");
        // out of a long tunnel, off a ferry, home on a truck: elsewhere, and going on from there
        let jump = |s: u64| Sample { lon: Some(car(s).lon.unwrap() + if s < 300 { 0.0 } else { 0.5 }), ..car(s) };
        same((0..600).map(jump).collect(), "a tunnel");
        // asleep for two weeks in the cold, and the pack worked out again in the middle of a drive
        let slept = |s: u64| {
            let on = if s < 300 { 0 } else { 14 * 86_400_000 };
            let soc = if s < 300 { 80.0 } else { 52.0 };
            Sample { t_ms: car(s).t_ms + on, soc: Some(soc), outside_temp_c: Some(-38.0), ..car(s) }
        };
        same((0..600).map(slept).collect(), "a long sleep");
        same((0..600).map(|s| Sample { soc: Some(if s < 300 { 80.0 } else { 55.0 }), ..car(s) }).collect(), "a pack");
        // east of 134 degrees, over the date line
        let east = |s: u64| {
            let lon = 179.99 + s as f64 * 0.000_117;
            Sample { lon: Some(if lon > 180.0 { lon - 360.0 } else { lon }), ..car(s) }
        };
        same((0..600).map(east).collect(), "the date line");
        same((0..600).map(|s| Sample { lon: Some(150.0 + s as f64 * 0.000_117), ..car(s) }).collect(), "far east");
    }

    #[test]
    fn a_column_tells_what_the_samples_lose() {
        const NAMES: [&str; 7] =
            ["soc", "range_km", "odometer_km", "speed_kmh", "battery_power_kw", "lat", "outside_temp_c"];
        fn read(name: &str, s: &Sample) -> Option<f64> {
            match name {
                "soc" => s.soc,
                "range_km" => s.range_km,
                "odometer_km" => s.odometer_km,
                "speed_kmh" => s.speed_kmh,
                "battery_power_kw" => s.battery_power_kw,
                "lat" => s.lat,
                _ => s.outside_temp_c,
            }
        }
        let good: Vec<Sample> = (0..600).map(car).collect();
        let mut bad = good.clone();
        bad[300] = Sample {
            soc: Some(3.0),
            range_km: Some(-57.0),
            odometer_km: Some(3.0),
            speed_kmh: Some(900.0),
            battery_power_kw: Some(1_400.0),
            lat: Some(-20.0),
            outside_temp_c: Some(-94.0),
            ..car(300)
        };
        let t: Vec<u64> = good.iter().map(|s| s.t_ms).collect();
        let mut judged = bad.clone();
        settle_samples(&mut judged);
        for name in NAMES {
            let col = |v: &[Sample]| v.iter().map(|s| read(name, s)).collect::<Vec<_>>();
            assert!(!column_odd(name, &t, &col(&good)), "{name}");
            let mut got = col(&bad);
            assert!(column_odd(name, &t, &got), "{name}");
            keep_judged(name, &t, &mut got, &judged);
            assert_eq!(got, col(&judged), "{name}: as the whole samples have it");
            assert_eq!(got.iter().filter(|v| v.is_none()).count(), usize::from(name != "battery_power_kw"), "{name}");
        }
        assert!(!column_odd("gear", &[T], &[Some(9.0)]), "not judged");
    }

    #[test]
    fn a_drive_that_looks_right_is_not_looked_at() {
        let d = drive();
        assert!(!drive_odd(&d));
        // (a wrong end, too far down for the way)
        let long = Drive { end_soc: Some(3.0), start_range_km: None, end_range_km: None, ..d.clone() };
        assert!(drive_odd(&long));
        // on a race track, down a long pass, 2 % and a rounded odometer
        assert!(!drive_odd(&Drive { speed_max_kmh: Some(249.0), power_max_kw: Some(700.0), ..d.clone() }));
        assert!(!drive_odd(&Drive { end_soc: Some(84.0), energy_used_kwh: Some(-3.0), ..d.clone() }));
        // one that is odd but true: the samples say the same, so it stays as it is
        let ferry = |s: u64| Sample { lon: Some(car(s).lon.unwrap() + if s < 600 { 0.0 } else { 1.0 }), ..car(s) };
        let v: Vec<Sample> = (0..=1200).map(ferry).collect();
        let d = Drive { end: place(&v[1200]), speed_max_kmh: Some(300.0), ..d };
        let v: Vec<Sample> = v.into_iter().map(|s| Sample { speed_kmh: Some(290.0), ..s }).collect();
        assert!(drive_odd(&d));
        let mut got = d.clone();
        settle_drive(&mut got, &v);
        assert_eq!(got, d);
    }

    #[test]
    fn a_drive_that_began_on_a_wrong_record_is_put_right_by_its_samples() {
        let bad = Sample { soc: Some(3.0), range_km: Some(-57.0), lat: Some(-20.0), lon: Some(40.0), ..car(0) };
        let mut v: Vec<Sample> = (0..=1200).map(car).collect();
        v[0] = bad.clone();
        settle_samples(&mut v);
        let good = drive();
        let mut d = Drive { start: place(&bad), start_soc: bad.soc, start_range_km: bad.range_km, ..good.clone() };
        assert!(drive_odd(&d));
        settle_drive(&mut d, &v);
        assert_eq!((d.start_soc, d.start_range_km), (Some(80.0), Some(400.0)));
        let at = d.start.clone().unwrap();
        assert!((at.lat - 40.0).abs() < 1e-9 && (at.lon + 20.0).abs() < 0.001);
        assert_eq!((at.soc, at.range_km), (Some(80.0), Some(400.0)));
        assert_eq!(d.start_address, None, "it was the wrong place's");
        assert_eq!(d.energy_used_kwh, None, "it was worked out from the wrong range");
        assert_eq!((d.end, d.end_address, d.distance_km), (good.end, good.end_address, good.distance_km));
        // with no samples to tell: neither end of what can't both be, and nothing a car can't have
        let mut d = Drive { start: place(&bad), start_soc: bad.soc, start_range_km: bad.range_km, ..drive() };
        settle_drive(&mut d, &[]);
        assert_eq!((d.start_range_km, d.end_range_km), (None, Some(400.0)));
        assert_eq!((d.start, d.end), (None, None));
    }

    #[test]
    fn a_wrong_odometer_takes_the_distance_worked_out_from_it_along() {
        let v: Vec<Sample> = (0..=1200).map(car).collect();
        let mut d = Drive { end_odometer_km: Some(23_000.0), distance_km: Some(3_000.0), ..drive() };
        assert!(drive_odd(&d));
        settle_drive(&mut d, &v);
        assert_eq!(d.end_odometer_km, Some(20_012.0));
        assert!((d.distance_km.unwrap() - 12.0).abs() < 1e-6);
        // and a power or a speed no sample bears out
        let mut d = Drive { speed_max_kmh: Some(402.0), power_max_kw: Some(1_499.0), ..drive() };
        assert!(drive_odd(&d));
        settle_drive(&mut d, &v);
        assert_eq!((d.speed_max_kmh, d.power_max_kw), (Some(36.0), Some(6.0)));
    }

    #[test]
    fn a_charge_and_its_curve() {
        let good = curve();
        let mut got = good.clone();
        assert_eq!(settle_points(&mut got), 0);
        assert_eq!(got, good);
        assert!(!charge_odd(&charge()));
        got[0].soc = Some(3.0);
        got[30].range_km = Some(-57.0);
        got[40].battery_temp_c = Some(655.0);
        assert_eq!(settle_points(&mut got), 3);
        assert_eq!((got[0].soc, got[0].range_km, got[30].range_km), (None, Some(350.0), None));
        // the row: 3 % at the start cannot be for the energy it took
        let bad = Charge { start_soc: Some(3.0), start_range_km: Some(-57.0), ..charge() };
        assert!(charge_odd(&bad));
        assert!(charge_odd(&Charge { start_soc: Some(3.0), energy_added_kwh: Some(20.0), ..charge() }));
        let mut ch = bad.clone();
        settle_charge(&mut ch, &good);
        assert_eq!(ch, charge());
        let mut ch = bad;
        settle_charge(&mut ch, &[]);
        assert_eq!((ch.start_range_km, ch.end_range_km, ch.end_soc), (None, Some(400.0), Some(80.0)));
    }
}
