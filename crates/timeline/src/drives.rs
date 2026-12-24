//! Drives: the gear leaves P, and the drive ends once it has been back in P (or the inverter silent) for
//! [`Params::park_ms`]. D, R or N held at a stop (a red light, a queue) is the same drive; so is a short gap in the
//! data with the gear out of P on both sides.

use crate::calc::{climb, counters_net_out, gps_km, gps_km_upto, integrate_kwh, max, mean, min, position, speed_km};
use crate::timeline::{Params, RULES_VERSION, drive_id};
use model::{CarId, Drive, Gear, Sample, Source};

pub(crate) fn moving(s: &Sample) -> bool {
    matches!(s.gear, Some(Gear::D | Gear::R | Gear::N))
}

/// The drives of a run of samples (sorted, nothing settled in between) as index ranges `[first, last]`: from the
/// first second out of P to the last.
/// `api[i]`: the second came from the Tesla API alone (its samples are far apart: a drive waits
/// [`Params::api_park_ms`] for it to end there); empty when none did.
pub(crate) fn find(seg: &[&Sample], api: &[bool], params: &Params) -> Vec<(usize, usize)> {
    let sparse = |i: usize| api.get(i).copied().unwrap_or(false);
    let mut out = Vec::new();
    let mut open: Option<(usize, usize)> = None;
    for (i, s) in seg.iter().enumerate() {
        match open.as_mut() {
            None if moving(s) => open = Some((i, i)),
            None => {}
            Some((_, last)) if moving(s) => *last = i,
            Some((first, last)) => {
                let parked_since = seg[*last].t_ms + 1000;
                let park =
                    if sparse(*last) || sparse(i) { params.park_ms.max(params.api_park_ms) } else { params.park_ms };
                if s.t_ms.saturating_sub(parked_since) >= park {
                    out.push((*first, *last));
                    open = None;
                }
            }
        }
    }
    out.extend(open);
    out
}

/// Odometer readings this much further apart than the fastest a car drives ([`Params::max_gps_kmh`]) in the time
/// between them are not both right (km): the slack covers an odometer read in steps.
const ODOMETER_SLACK_KM: f64 = 1.0;

/// How much further an odometer may read than the GPS track over the same stretch (an odometer reads a few % more
/// than the GPS, which cuts corners between fixes): a drive's replacement for a wrong end odometer, and the engine's
/// odometer series (each reading's step past the km the drives logged in between), allow this much.
pub const ODOMETER_OVER_GPS: f64 = 1.25;

/// A drive from its samples (`s[0]` the first second out of P, the last the last one), or `None` when it is too
/// short or didn't move. `prev` is the sample just before it, when there is one: where the drive started from (its
/// odometer and position before the first second moved them). `next` is the sample just after it, given only where
/// the readings are far apart (an API's): the car was seen parked there, so the drive runs up to it and ends at its
/// odometer and position. `holds`: how long each of `s` counts across a gap in the energy sum (ms; empty:
/// [`Params::max_hold_ms`] for all).
///
/// The distance is the odometer's difference. A last reading further from the first than the car can have driven in
/// the time between them (one bad value) is passed over for the one before it. Where the odometer was first read
/// later than the hold time after the start, or last read earlier than that before the end (lost frames, an input
/// that sends it late), the GPS distance of the stretch it missed is added and the odometer at that end is worked out
/// from it; with no fixes there, the distance is what the odometer has. Of an end odometer more than
/// [`ODOMETER_SLACK_KM`] below the drive's own start and that start, the one the readings in between show wrong is
/// not stored.
pub(crate) fn make(
    car: CarId,
    s: &[&Sample],
    prev: Option<&Sample>,
    next: Option<&Sample>,
    params: &Params,
    holds: &[u64],
) -> Option<Drive> {
    let (first, last) = (s.first()?, s.last()?);
    let next = next.filter(|n| n.t_ms > last.t_ms && n.t_ms - last.t_ms <= params.max_hold_ms);
    let (start_ms, end_ms) = (first.t_ms, next.map_or(last.t_ms + 1000, |n| n.t_ms));
    let prev = prev.filter(|p| start_ms.saturating_sub(p.t_ms) <= params.max_hold_ms);
    let track: Vec<&Sample> = prev.into_iter().chain(s.iter().copied()).chain(next).collect();
    let first_read = track.iter().position(|x| x.odometer_km.is_some());
    let plausible = |j: usize| {
        let (Some(i), Some(b)) = (first_read, track[j].odometer_km) else { return false };
        let a = track[i].odometer_km.unwrap_or(b);
        let hours = track[j].t_ms.saturating_sub(track[i].t_ms) as f64 / 3_600_000.0;
        b - a <= params.max_gps_kmh * hours + ODOMETER_SLACK_KM
    };
    let newest = track.iter().rposition(|x| x.odometer_km.is_some());
    // (a last reading that cannot be right gives way to the last one that can; when only the first can, the
    // odometer says nothing of the drive)
    let last_read = newest
        .and_then(|j| (0..=j).rev().find(|&k| track[k].odometer_km.is_some() && plausible(k)))
        .filter(|&k| Some(k) != first_read || newest == first_read)
        .filter(|&i| i > 0 || prev.is_none());
    let mut start_odometer_km = first_read.and_then(|i| track[i].odometer_km);
    let mut end_odometer_km = last_read.and_then(|i| track[i].odometer_km);
    let mut by_odometer = start_odometer_km.zip(end_odometer_km).map(|(a, b)| b - a).filter(|d| *d >= 0.0);
    if let (Some(km), Some(i), Some(j)) = (by_odometer.as_mut(), first_read, last_read) {
        // what the odometer missed at each end, by GPS
        if track[i].t_ms.saturating_sub(start_ms) > params.max_hold_ms
            && let Some(head) = gps_km(&track[..=i], params.max_gps_kmh)
        {
            *km += head;
            start_odometer_km = start_odometer_km.map(|o| o - head);
        }
        if end_ms.saturating_sub(track[j].t_ms + 1000) > params.max_hold_ms
            && let Some(tail) = gps_km(&track[j..], params.max_gps_kmh)
        {
            *km += tail;
            end_odometer_km = end_odometer_km.map(|o| o + tail);
        }
    }
    // an end more than the slack below the drive's own start: one of the two cannot be right (an API's parked reading
    // of a moment before read as the end, a start read high from a stale sample or another input). The drive's
    // readings in between tell which: below the start, the start is wrong; above the end, the end is. The wrong one
    // is not stored but gives way to the drive's reading in between nearest to it that the other end reaches: each
    // reading from the trusted end on, one by one, never going back by more than the slack and no further on than
    // `ODOMETER_OVER_GPS` times what the GPS says the car went since the one before it (plus the slack; only with no
    // fixes between them, as far as the car could have driven in that time), a stray reading among them, too high or
    // too low, passed over and not reached through. The reading it gives way to must then read within the slack of the trusted end's own reading,
    // past `ODOMETER_OVER_GPS` times the GPS distance from the last fix at or before the earlier of the two samples
    // (with none, the first fix from it on) to the first fix at or after the later one (with none, the last fix up to
    // it): with fewer than two such fixes it is never taken, however the chain reached it (readings minutes apart, an
    // API's, carry each other no further from the trusted end than a km past 1.25 times what the GPS shows the car
    // went, and each step of the chain may also be 1.25 times its GPS distance plus a km). So a wrong end gives way to the last
    // reading the start reaches, a wrong start to the first reading the end reaches back, and the car's odometer
    // series never has to pass over the wrong one while the drive keeps both ends. With nothing in between to tell, no
    // reading in between the trusted end reaches, or the one reached too far from it, both are stored as read (the
    // series weighs them against the car's other readings)
    if let (Some(a), Some(b), Some(i), Some(j)) = (start_odometer_km, end_odometer_km, first_read, last_read)
        && b < a - ODOMETER_SLACK_KM
    {
        let between = || track[i + 1..j].iter().filter_map(|x| x.odometer_km);
        let start_wrong = between().filter(|&o| o < a - ODOMETER_SLACK_KM).count();
        let end_wrong = between().filter(|&o| o > b + ODOMETER_SLACK_KM).count();
        // the GPS distance between the samples `k` and `l` (k < l), when there are fixes between them (the track
        // measured once, as the drive's own GPS distance is)
        let upto = gps_km_upto(&track, params.max_gps_kmh);
        let gps = |k: usize, l: usize| (upto[l].1 > upto[k].1).then(|| upto[l].0 - upto[k].0);
        // whether the reading `later` (its sample, km) can follow `earlier` on one odometer
        let follows = |(k, e_km): (usize, f64), (l, l_km): (usize, f64)| {
            let hours = track[l].t_ms.saturating_sub(track[k].t_ms) as f64 / 3_600_000.0;
            let on = gps(k, l).unwrap_or(params.max_gps_kmh * hours);
            l_km >= e_km - ODOMETER_SLACK_KM && l_km - e_km <= ODOMETER_OVER_GPS * on + ODOMETER_SLACK_KM
        };
        // whether the reading `found` (its sample, km) reads within the slack of the trusted end's own reading, past
        // [`ODOMETER_OVER_GPS`] times the GPS distance from the last fix at or before the earlier of the two (none:
        // the first fix from it on) to the first fix at or after the later one (none: the last fix up to it); never
        // with fewer than two fixes there
        let fix = |k: usize| track[k].lat.is_some() && track[k].lon.is_some();
        let agrees = |trusted: usize, (f, km): (usize, f64)| {
            let (Some(t_km), lo, hi) = (track[trusted].odometer_km, trusted.min(f), trusted.max(f)) else {
                return false;
            };
            let k = (0..=lo).rev().find(|&k| fix(k)).or_else(|| (lo..=hi).find(|&k| fix(k)));
            let l = (hi..track.len()).find(|&l| fix(l)).or_else(|| (lo..=hi).rev().find(|&l| fix(l)));
            let (Some(k), Some(l)) = (k, l) else { return false };
            k < l && (km - t_km).abs() <= ODOMETER_SLACK_KM + ODOMETER_OVER_GPS * (upto[l].0 - upto[k].0)
        };
        let read = |k: usize| track[k].odometer_km.map(|o| (k, o));
        if start_wrong > end_wrong {
            // back from the end: the oldest reading it reaches, below the start
            let mut tip = (j, b);
            let mut found = None;
            for r in (i + 1..j).rev().filter_map(read) {
                if follows(r, tip) {
                    if r.1 < a - ODOMETER_SLACK_KM {
                        found = Some(r);
                    }
                    tip = (r.0, r.1.min(tip.1));
                }
            }
            if let Some(r) = found.filter(|&r| agrees(j, r)) {
                start_odometer_km = Some(r.1);
            }
        } else if end_wrong > start_wrong {
            // on from the start: the newest reading it reaches, above the end
            let mut tip = (i, a);
            let mut found = None;
            for r in (i + 1..j).filter_map(read) {
                if follows(tip, r) {
                    if r.1 > b + ODOMETER_SLACK_KM {
                        found = Some(r);
                    }
                    tip = (r.0, r.1.max(tip.1));
                }
            }
            if let Some(r) = found.filter(|&r| agrees(i, r)) {
                end_odometer_km = Some(r.1);
            }
        }
    }
    let distance_km = by_odometer.or_else(|| gps_km(&track, params.max_gps_kmh));
    if end_ms - start_ms < params.min_drive_ms {
        return None;
    }
    // with no odometer or GPS, the speed says whether it moved at all
    if distance_km.or_else(|| speed_km(s, end_ms, params.max_hold_ms)).is_some_and(|d| d < params.min_drive_km) {
        return None;
    }
    let (ascent_m, descent_m) = climb(s);
    let start = track.iter().find_map(|x| position(x));
    let end = next.and_then(position).or_else(|| s.iter().rev().find_map(|x| position(x)));
    Some(Drive {
        id: drive_id(car, start_ms),
        car,
        start_ms,
        end_ms,
        start,
        end,
        start_place: None,
        end_place: None,
        start_address: None,
        end_address: None,
        start_odometer_km,
        end_odometer_km,
        distance_km,
        speed_max_kmh: max(s.iter().filter_map(|x| x.speed_kmh)),
        power_max_kw: max(s.iter().filter_map(|x| x.battery_power_kw)),
        power_min_kw: min(s.iter().filter_map(|x| x.battery_power_kw)),
        // regenerated energy is negative power, so it comes off by itself
        energy_used_kwh: integrate_kwh(
            s,
            end_ms,
            |i| holds.get(i).copied().unwrap_or(params.max_hold_ms),
            |x| x.battery_power_kw,
            counters_net_out,
        ),
        // the car's own figure (never Sentry Mate's estimate): what the lists, the timeline and MQTT show
        start_soc: s.iter().find_map(|x| x.car_soc()),
        end_soc: s.iter().rev().find_map(|x| x.car_soc()),
        start_range_km: s.iter().find_map(|x| x.range_km),
        end_range_km: s.iter().rev().find_map(|x| x.range_km),
        outside_temp_avg_c: mean(s.iter().filter_map(|x| x.outside_temp_c)),
        inside_temp_avg_c: mean(s.iter().filter_map(|x| x.inside_temp_c)),
        ascent_m,
        descent_m,
        source: Source::Live,
        inputs: model::Inputs::SMO,
        rules_version: RULES_VERSION,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use model::Gear;

    /// Ten minutes of driving north at 36 km/h, a sample every 10 s, the odometer read at each.
    fn drive(odometer: impl Fn(usize) -> f64) -> Vec<Sample> {
        (0..=60)
            .map(|i| Sample {
                t_ms: 1_000_000 + i as u64 * 10_000,
                lat: Some(10.0 + i as f64 * 0.1 / 111.32),
                lon: Some(-30.0),
                speed_kmh: Some(36.0),
                gear: Some(Gear::D),
                odometer_km: Some(odometer(i)),
                ..Sample::default()
            })
            .collect()
    }

    #[test]
    fn an_end_odometer_below_the_drives_own_start_gives_way_to_its_last_true_reading() {
        let params = Params::default();
        // the last reading 10 km below the start (a parked reading of before, read as the end)
        let s = drive(|i| if i == 60 { 990.0 } else { 1000.0 + i as f64 * 0.1 });
        let refs: Vec<&Sample> = s.iter().collect();
        let d = make(1, &refs, None, None, &params, &[]).unwrap();
        assert_eq!(d.start_odometer_km, Some(1000.0));
        // the last reading before it, the drive's true end
        assert!(d.end_odometer_km.is_some_and(|o| (o - 1005.9).abs() < 1e-9), "{:?}", d.end_odometer_km);
        // within the slack it is kept (an odometer read in steps)
        let s = drive(|i| if i == 60 { 999.5 } else { 1000.0 + i as f64 * 0.001 });
        let refs: Vec<&Sample> = s.iter().collect();
        let d = make(1, &refs, None, None, &params, &[]).unwrap();
        assert_eq!(d.end_odometer_km, Some(999.5));
    }

    #[test]
    fn a_start_odometer_above_the_drives_own_readings_gives_way_to_its_first_true_reading() {
        let params = Params::default();
        let s = drive(|i| 1000.0 + i as f64 * 0.1);
        // the sample just before it read 20 km high (a stale value, another input's): the true end is kept, and the
        // start is the first reading after it (the drive's true start)
        let prev = Sample { t_ms: s[0].t_ms - 5_000, odometer_km: Some(1020.0), gear: Some(Gear::P), ..s[0].clone() };
        let refs: Vec<&Sample> = s.iter().collect();
        let d = make(1, &refs, Some(&prev), None, &params, &[]).unwrap();
        assert_eq!(d.start_odometer_km, Some(1000.0));
        assert!(d.end_odometer_km.is_some_and(|o| (o - 1006.0).abs() < 1e-9), "{:?}", d.end_odometer_km);
        // with nothing in between to tell, both are kept
        let mut two = [s[0].clone(), s[60].clone()];
        two[0].odometer_km = None;
        let refs: Vec<&Sample> = two.iter().collect();
        let d = make(1, &refs, Some(&prev), None, &params, &[]).unwrap();
        assert_eq!(d.start_odometer_km, Some(1020.0));
        assert!(d.end_odometer_km.is_some_and(|o| (o - 1006.0).abs() < 1e-9), "{:?}", d.end_odometer_km);
    }

    #[test]
    fn a_stray_reading_in_between_is_never_taken_for_a_drives_wrong_end() {
        let params = Params::default();
        // a stale 1,020 km just before an end read 10 km below the start: the end gives way to the last reading the
        // start reaches (1,005.8), never to the stray one (20 km on in a drive of 6)
        let s = drive(|i| match i {
            59 => 1020.0,
            60 => 990.0,
            _ => 1000.0 + i as f64 * 0.1,
        });
        let refs: Vec<&Sample> = s.iter().collect();
        let d = make(1, &refs, None, None, &params, &[]).unwrap();
        assert_eq!(d.start_odometer_km, Some(1000.0));
        assert!(d.end_odometer_km.is_some_and(|o| (o - 1005.8).abs() < 1e-9), "{:?}", d.end_odometer_km);
        // two stray readings in a row are passed over too
        let s = drive(|i| match i {
            58 | 59 => 1020.0,
            60 => 990.0,
            _ => 1000.0 + i as f64 * 0.1,
        });
        let refs: Vec<&Sample> = s.iter().collect();
        let d = make(1, &refs, None, None, &params, &[]).unwrap();
        assert!(d.end_odometer_km.is_some_and(|o| (o - 1005.7).abs() < 1e-9), "{:?}", d.end_odometer_km);
        // a stale 0 just after a start read 20 km high: the start gives way to the first reading the end reaches
        // back (1,000.1), never to the 0
        let s = drive(|i| if i == 0 { 0.0 } else { 1000.0 + i as f64 * 0.1 });
        let prev = Sample { t_ms: s[0].t_ms - 5_000, odometer_km: Some(1020.0), gear: Some(Gear::P), ..s[0].clone() };
        let refs: Vec<&Sample> = s.iter().collect();
        let d = make(1, &refs, Some(&prev), None, &params, &[]).unwrap();
        assert!(d.start_odometer_km.is_some_and(|o| (o - 1000.1).abs() < 1e-9), "{:?}", d.start_odometer_km);
        assert!(d.end_odometer_km.is_some_and(|o| (o - 1006.0).abs() < 1e-9), "{:?}", d.end_odometer_km);
        // when no reading in between is reached from the trusted end, both ends are kept as read
        let s = drive(|i| match i {
            0 => 1000.0,
            60 => 990.0,
            _ => 1500.0,
        });
        let refs: Vec<&Sample> = s.iter().collect();
        let d = make(1, &refs, None, None, &params, &[]).unwrap();
        assert_eq!((d.start_odometer_km, d.end_odometer_km), (Some(1000.0), Some(990.0)));
        // readings five minutes apart (an API's), the GPS 0.1 km on at each: a stray reading in between is not
        // reached by a step the GPS cannot cover, so both ends are stored as read
        let sparse = |km: [f64; 4], gps_step_km: f64| -> Drive {
            let s: Vec<Sample> = (0..4)
                .map(|i| Sample {
                    t_ms: 1_000_000 + i as u64 * 300_000,
                    lat: Some(10.0 + i as f64 * gps_step_km / 111.32),
                    lon: Some(-30.0),
                    speed_kmh: Some(36.0),
                    gear: Some(Gear::D),
                    odometer_km: Some(km[i]),
                    ..Sample::default()
                })
                .collect();
            let refs: Vec<&Sample> = s.iter().collect();
            make(1, &refs, None, None, &params, &[]).unwrap()
        };
        // a start read high and a stray 985 after it: never stored as the start (25 km for a drive of about 10)
        let d = sparse([1020.0, 985.0, 1005.0, 1010.0], 0.1);
        assert_eq!((d.start_odometer_km, d.end_odometer_km), (Some(1020.0), Some(1010.0)));
        // an end read low and a stray 1,030 before it: never stored as the end (30 km for a drive of about 5)
        let d = sparse([1000.0, 1004.0, 1030.0, 990.0], 0.1);
        assert_eq!((d.start_odometer_km, d.end_odometer_km), (Some(1000.0), Some(990.0)));
        // where the GPS covers the steps (3 km each), the wrong end still gives way to the last true reading
        let d = sparse([1000.0, 1003.0, 1006.0, 990.0], 3.0);
        assert_eq!((d.start_odometer_km, d.end_odometer_km), (Some(1000.0), Some(1006.0)));
        // with no fixes at all, the car's top speed lets a step of minutes reach anything, so a reading far from the
        // one before it in the chain is never taken: both ends are stored as read
        let s: Vec<Sample> = [1000.0, 1004.0, 990.0]
            .iter()
            .enumerate()
            .map(|(i, &km)| Sample {
                t_ms: 1_000_000 + i as u64 * 300_000,
                gear: Some(Gear::D),
                odometer_km: Some(km),
                ..Sample::default()
            })
            .collect();
        let refs: Vec<&Sample> = s.iter().collect();
        let d = make(1, &refs, None, None, &params, &[]).unwrap();
        assert_eq!((d.start_odometer_km, d.end_odometer_km), (Some(1000.0), Some(990.0)));
        // (km, whether the sample has a GPS fix) per sample, `step_ms` apart, the GPS 0.1 km on at each sample
        let ends = |km: &[(f64, bool)], step_ms: u64| -> (Option<f64>, Option<f64>) {
            let s: Vec<Sample> = km
                .iter()
                .enumerate()
                .map(|(i, &(o, fix))| Sample {
                    t_ms: 1_000_000 + i as u64 * step_ms,
                    lat: fix.then_some(10.0 + i as f64 * 0.1 / 111.32),
                    lon: fix.then_some(-30.0),
                    speed_kmh: Some(36.0),
                    gear: Some(Gear::D),
                    odometer_km: Some(o),
                    ..Sample::default()
                })
                .collect();
            let refs: Vec<&Sample> = s.iter().collect();
            let d = make(1, &refs, None, None, &params, &[]).unwrap();
            (d.start_odometer_km, d.end_odometer_km)
        };
        let no_fix = |v: &[f64]| v.iter().map(|&o| (o, false)).collect::<Vec<_>>();
        // two stray readings in a row five minutes apart with no fixes carry each other along the chain, but the one
        // reached is 29.5 km from the trusted start with no GPS to cover it: never taken (an end read low)
        assert_eq!(ends(&no_fix(&[1000.0, 1004.0, 1029.0, 1029.5, 990.0]), 300_000), (Some(1000.0), Some(990.0)));
        // the same for a start read high: the 985 reached back from the end is never taken
        assert_eq!(ends(&no_fix(&[1020.0, 985.0, 985.5, 1005.0, 1010.0]), 300_000), (Some(1020.0), Some(1010.0)));
        // fixes on the true samples, none on the two strays: the GPS says 0.4 km from the start to the next fix after
        // the stray, so a reading 25.5 km on is never taken
        assert_eq!(
            ends(&[(1000.0, true), (1000.1, true), (1025.0, false), (1025.5, false), (990.0, true)], 300_000),
            (Some(1000.0), Some(990.0))
        );
        // readings 10 s apart, the strays without fixes: the chain reaches 1,005.5, 0.5 km of GPS from the start
        let d = ends(
            &[(1000.0, true), (1000.1, true), (1001.9, false), (1003.7, false), (1005.5, false), (990.0, true)],
            10_000,
        );
        assert_eq!(d, (Some(1000.0), Some(990.0)));
        // `n + 1` samples `step_ms` apart, sample `i` reading `odo(i)` and, where `fix(i)`, a fix `gps_km` per sample
        // north
        let track = |n: usize, step_ms: u64, gps_km: f64, odo: &dyn Fn(usize) -> f64, fix: &dyn Fn(usize) -> bool| {
            let s: Vec<Sample> = (0..=n)
                .map(|i| Sample {
                    t_ms: 1_000_000 + i as u64 * step_ms,
                    lat: fix(i).then_some(10.0 + i as f64 * gps_km / 111.32),
                    lon: fix(i).then_some(-30.0),
                    speed_kmh: Some(60.0),
                    gear: Some(Gear::D),
                    odometer_km: Some(odo(i)),
                    ..Sample::default()
                })
                .collect();
            let refs: Vec<&Sample> = s.iter().collect();
            let d = make(1, &refs, None, None, &params, &[]).unwrap();
            (d.start_odometer_km, d.end_odometer_km)
        };
        let near = |o: Option<f64>, want: f64| o.is_some_and(|o| (o - want).abs() < 1e-6);
        // a 100-minute drive of 10 s samples, the odometer 0.3 km on at each and the GPS 0.29 (3 % under), the end
        // read 10 km below the start: the true end is taken, 179.7 km on for 173.7 km of GPS
        let (a, b) = track(600, 10_000, 0.29, &|i| if i == 600 { 990.0 } else { 1000.0 + i as f64 * 0.3 }, &|_| true);
        assert_eq!(a, Some(1000.0));
        assert!(near(b, 1179.7), "{b:?}");
        // a 40 km drive of 10 s samples, the GPS 0.97 km per km of odometer: the true end is taken
        let (a, b) =
            track(240, 10_000, 0.97 / 6.0, &|i| if i == 240 { 990.0 } else { 1000.0 + i as f64 / 6.0 }, &|_| true);
        assert_eq!(a, Some(1000.0));
        assert!(near(b, 1000.0 + 239.0 / 6.0), "{b:?}");
        // the GPS without a fix for the first three samples (a cold start): measured from the first fix, the true end
        // is still taken
        let (a, b) = track(60, 10_000, 0.1, &|i| if i == 60 { 990.0 } else { 1000.0 + i as f64 * 0.1 }, &|i| i >= 3);
        assert_eq!(a, Some(1000.0));
        assert!(near(b, 1005.9), "{b:?}");
        // readings five minutes apart, three strays in a row without fixes: the chain reaches 1,021, 21 km from the
        // start for 0.5 km of GPS, never taken
        let odo = [1000.0, 1000.1, 1020.0, 1020.5, 1021.0, 990.0];
        assert_eq!(track(5, 300_000, 0.1, &|i| odo[i], &|i| i < 2 || i == 5), (Some(1000.0), Some(990.0)));
        // API readings five minutes apart, an hour at 60 km/h, the GPS 3 % under except one winding step (the sixth)
        // 30 % under: the chain's step over it is 1.25 times its GPS distance plus a km, so the true end is taken
        let api = params.for_api();
        let apiends = |n: usize, step_ms: u64, per: f64, winding: usize, under: f64| {
            let gps =
                |i: usize| (1..=i).map(|k| if k == winding { per * (1.0 - under) } else { per * 0.97 }).sum::<f64>();
            let s: Vec<Sample> = (0..=n)
                .map(|i| Sample {
                    t_ms: 1_000_000 + i as u64 * step_ms,
                    lat: Some(10.0 + gps(i) / 111.32),
                    lon: Some(-30.0),
                    speed_kmh: Some(60.0),
                    gear: Some(Gear::D),
                    odometer_km: Some(if i == n { 990.0 } else { 1000.0 + i as f64 * per }),
                    ..Sample::default()
                })
                .collect();
            let refs: Vec<&Sample> = s.iter().collect();
            let d = make(1, &refs, None, None, &api, &[]).unwrap();
            (d.start_odometer_km, d.end_odometer_km)
        };
        assert_eq!(apiends(12, 300_000, 5.0, 6, 0.30), (Some(1000.0), Some(1055.0)));
        // the same at two-minute samples (90 km/h), one winding step (the fifteenth) 40 % under
        assert_eq!(apiends(30, 120_000, 3.0, 15, 0.40), (Some(1000.0), Some(1087.0)));
    }
}
