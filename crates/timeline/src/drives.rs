//! Drives: the gear leaves P, and the drive ends once it has been back in P (or the inverter silent) for
//! [`Params::park_ms`]. D, R or N held at a stop (a red light, a queue) is the same drive; so is a short gap in the
//! data with the gear out of P on both sides.

use crate::calc::{climb, counters_net_out, gps_km, integrate_kwh, max, mean, min, position, speed_km};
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
/// from it; with no fixes there, the distance is what the odometer has.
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
