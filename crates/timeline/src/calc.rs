//! Small sums over a run of samples: energy from power, distance from GPS or speed, climbs, averages.

use model::{Position, Sample};

/// kW held for a number of milliseconds, in kWh.
fn kwh(kw: f64, ms: u64) -> f64 {
    kw * ms as f64 / 3_600_000.0
}

/// The integral of a power over samples (kWh): each sample's power counts until the next sample that has the power
/// (a second without it says nothing about it), or for that sample's hold time at most across a gap (`max_hold_ms`
/// of the sample's index: a reading from an API stands for longer than one of the car's own seconds). A longer gap
/// is bridged with `bridge(before, after)` when it can say what happened (the pack's lifetime counters), else only
/// the hold time of it counts. The last one counts until `end_ms`. `None` when no sample has the power.
pub(crate) fn integrate_kwh(
    s: &[&Sample],
    end_ms: u64,
    max_hold_ms: impl Fn(usize) -> u64,
    power: impl Fn(&Sample) -> Option<f64>,
    bridge: impl Fn(&Sample, &Sample) -> Option<f64>,
) -> Option<f64> {
    integrate(s, end_ms, max_hold_ms, power, |_| false, bridge, |_, _, _| {})
}

/// One sample's share of an integral ([`integrate_pieces`]): its power over `[from, to)` (kW; over a bridged gap, the
/// bridge's energy spread over the gap).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Piece {
    pub(crate) from: u64,
    pub(crate) to: u64,
    pub(crate) kw: f64,
}

impl Piece {
    pub(crate) fn kwh(&self) -> f64 {
        kwh(self.kw, self.to.saturating_sub(self.from))
    }
}

/// [`integrate_kwh`], and the pieces its sum is made of, by time. A sample that is `off` (it says nothing flows: the
/// car is not charging) ends the hold of the reading before it.
pub(crate) fn integrate_pieces(
    s: &[&Sample],
    end_ms: u64,
    max_hold_ms: impl Fn(usize) -> u64,
    power: impl Fn(&Sample) -> Option<f64>,
    off: impl Fn(&Sample) -> bool,
    bridge: impl Fn(&Sample, &Sample) -> Option<f64>,
) -> Option<(f64, Vec<Piece>)> {
    let mut out = Vec::new();
    let sum = integrate(s, end_ms, max_hold_ms, power, off, bridge, |from, to, e| {
        if to > from {
            out.push(Piece { from, to, kw: e * 3_600_000.0 / (to - from) as f64 });
        }
    })?;
    Some((sum, out))
}

/// Adds `[a, b)` to sorted spans apart from each other (`a` no earlier than the last one's start).
pub(crate) fn add_span(spans: &mut Vec<(u64, u64)>, a: u64, b: u64) {
    if b <= a {
        return;
    }
    match spans.last_mut() {
        Some(last) if a <= last.1 => last.1 = last.1.max(b),
        _ => spans.push((a, b)),
    }
}

/// How much of `[a, b)` sorted spans apart from each other cover (ms).
pub(crate) fn covered_ms(spans: &[(u64, u64)], a: u64, b: u64) -> u64 {
    let i = spans.partition_point(|s| s.1 <= a);
    spans[i..].iter().take_while(|s| s.0 < b).map(|s| s.1.min(b).saturating_sub(s.0.max(a))).sum()
}

fn integrate(
    s: &[&Sample],
    end_ms: u64,
    max_hold_ms: impl Fn(usize) -> u64,
    power: impl Fn(&Sample) -> Option<f64>,
    off: impl Fn(&Sample) -> bool,
    bridge: impl Fn(&Sample, &Sample) -> Option<f64>,
    mut piece: impl FnMut(u64, u64, f64),
) -> Option<f64> {
    let mut sum = 0.0;
    // the sample with the power that is waiting for the next one
    let mut held: Option<(usize, f64)> = None;
    let mut any = false;
    // (`bridged`: the next sample has the power too, so the lifetime counters may say what a long gap held)
    let mut close = |i: usize, p: f64, next: Option<&Sample>, bridged: bool| {
        let x = s[i];
        let hold = max_hold_ms(i);
        let to = next.map_or(end_ms, |n| n.t_ms);
        let dt = to.saturating_sub(x.t_ms);
        let (e, until) = if dt <= hold {
            (kwh(p, dt), to)
        } else if let Some(e) = next.filter(|_| bridged).and_then(|n| bridge(x, n)) {
            (e, to)
        } else {
            (kwh(p, hold), x.t_ms.saturating_add(hold))
        };
        sum += e;
        piece(x.t_ms, until, e);
    };
    for (i, x) in s.iter().enumerate() {
        match power(x) {
            Some(p) => {
                any = true;
                if let Some((j, q)) = held.replace((i, p)) {
                    close(j, q, Some(x), true);
                }
            }
            None if off(x) => {
                if let Some((j, q)) = held.take() {
                    close(j, q, Some(x), false);
                }
            }
            None => {}
        }
    }
    if let Some((j, q)) = held {
        close(j, q, None, false);
    }
    any.then_some(sum)
}

/// Energy out of the pack between two samples by its lifetime counters (discharged less charged), when both have
/// them and they only went up.
pub(crate) fn counters_net_out(a: &Sample, b: &Sample) -> Option<f64> {
    let out = b.total_discharge_kwh? - a.total_discharge_kwh?;
    let into = b.total_charge_kwh? - a.total_charge_kwh?;
    (out >= 0.0 && into >= 0.0).then_some(out - into)
}

/// Energy into the pack between two samples by its lifetime charge counter.
pub(crate) fn counters_in(a: &Sample, b: &Sample) -> Option<f64> {
    let into = b.total_charge_kwh? - a.total_charge_kwh?;
    (into >= 0.0).then_some(into)
}

const EARTH_KM: f64 = 6371.0088;

/// Great-circle distance, km.
pub(crate) fn haversine_km(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (la1, la2) = (a.0.to_radians(), b.0.to_radians());
    let dla = la2 - la1;
    let dlo = (b.1 - a.1).to_radians();
    let h = (dla / 2.0).sin().powi(2) + la1.cos() * la2.cos() * (dlo / 2.0).sin().powi(2);
    2.0 * EARTH_KM * h.sqrt().min(1.0).asin()
}

/// No car moves faster than this between two fixes (km/h): a step that implies more is a bad fix on one side.
pub const MAX_FIX_KMH: f64 = 400.0;

/// Steps this short always pass the speed check (km): a fix's noise, and two inputs' fixes of the same moment
/// that disagree (an API's position lags the car's own by up to its hold time). What is left out is a jump to where
/// the car cannot have been, not a fix a little off.
const FIX_SLACK_KM: f64 = 3.0;

/// How many runs of agreeing fixes back a run looks for one it can follow (keeps a noisy day linear).
const RUN_LOOKBACK: usize = 256;

/// How many runs before the last a fix is compared with the ends of, to tell that it is back from a jump.
const BACK_RUNS: usize = 8;

/// The value a 28-bit signed position field with all but its sign bit clear decodes to (0x04F's lowest raw value,
/// 1e-6 degrees a step): a placeholder, never a real latitude or longitude.
pub const FIX_PLACEHOLDER_DEG: f64 = 134.217728;

/// Whether a latitude, longitude pair can be a real fix: finite, on the globe, not 0,0 and not a placeholder.
pub fn real_fix(lat: f64, lon: f64) -> bool {
    let placeholder = |v: f64| (v.abs() - FIX_PLACEHOLDER_DEG).abs() < 1e-6;
    lat.is_finite()
        && lon.is_finite()
        && (-90.0..=90.0).contains(&lat)
        && (-180.0..=180.0).contains(&lon)
        && !(lat == 0.0 && lon == 0.0)
        && !placeholder(lat)
        && !placeholder(lon)
}

/// Whether going from fix `a` to fix `b` (lat, lon, ms) is possible at `max_kmh`.
fn reachable(a: (f64, f64, u64), b: (f64, f64, u64), max_kmh: f64) -> bool {
    let hours = b.2.abs_diff(a.2) as f64 / 3_600_000.0;
    haversine_km((a.0, a.1), (b.0, b.1)) <= max_kmh * hours + FIX_SLACK_KM
}

/// Takes out the fixes (latitude and longitude, with the accuracy) that cannot be real: a placeholder, or a fix
/// that implies a speed over `max_kmh` from its neighbours. The fixes (in time order) are cut into runs where each
/// step is possible; the runs kept are the chain with the most fixes in which each run can be reached from the one
/// before it, so a few bad fixes (a jump away and back, a stale fix at the start, a stretch decoded wrong) are left
/// out whichever side of them the good ones are. The other values of those samples stay. Returns how many fixes
/// were taken out.
pub fn drop_bad_fixes(s: &mut [Sample], max_kmh: f64) -> u64 {
    let mut dropped = 0u64;
    let mut runs = FixRuns::new(max_kmh);
    // (the samples of the real fixes, in the order given to `runs`)
    let mut at: Vec<usize> = Vec::new();
    for (i, x) in s.iter_mut().enumerate() {
        match runs.push(x) {
            Fix::Real => at.push(i),
            Fix::None => {}
            Fix::Bad => {
                (x.lat, x.lon, x.gps_accuracy_m) = (None, None, None);
                dropped += 1;
            }
        }
    }
    for run in runs.left_out() {
        for &i in &at[run.first..=run.last] {
            let x = &mut s[i];
            (x.lat, x.lon, x.gps_accuracy_m) = (None, None, None);
            dropped += 1;
        }
    }
    dropped
}

/// What a sample's fix is to [`drop_bad_fixes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fix {
    /// None at all.
    None,
    /// Half a fix, or a placeholder: always taken out.
    Bad,
    /// A real one, in a run ([`FixRuns`]).
    Real,
}

/// What `x`'s fix is ([`Fix`]).
pub fn fix_of(x: &Sample) -> Fix {
    match (x.lat, x.lon) {
        (Some(lat), Some(lon)) if real_fix(lat, lon) => Fix::Real,
        (None, None) => Fix::None,
        _ => Fix::Bad,
    }
}

/// A run of real fixes whose every step is possible ([`FixRuns`]): the first and the last (their number among the
/// real fixes given, and their latitude, longitude and time).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FixRun {
    pub first: usize,
    pub last: usize,
    pub from: (f64, f64, u64),
    pub to: (f64, f64, u64),
}

impl FixRun {
    fn size(&self) -> usize {
        self.last - self.first + 1
    }
}

/// [`drop_bad_fixes`]'s runs of fixes, made one sample at a time (in order), so the runs left out can be found over
/// more samples than are held at once: only the runs are kept, never the samples.
#[derive(Debug, Clone)]
pub struct FixRuns {
    max_kmh: f64,
    runs: Vec<FixRun>,
    real: usize,
}

impl FixRuns {
    pub fn new(max_kmh: f64) -> Self {
        FixRuns { max_kmh, runs: Vec::new(), real: 0 }
    }

    /// The next sample: what its fix is, a real one added to the runs.
    pub fn push(&mut self, x: &Sample) -> Fix {
        let kind = fix_of(x);
        if let (Fix::Real, Some(lat), Some(lon)) = (kind, x.lat, x.lon) {
            let f = (lat, lon, x.t_ms);
            let k = self.real;
            self.real += 1;
            let back = self.back_from_a_jump(f);
            match self.runs.last_mut() {
                Some(r) if !back && reachable(r.to, f, self.max_kmh) => (r.last, r.to) = (k, f),
                _ => self.runs.push(FixRun { first: k, last: k, from: f, to: f }),
            }
        }
        kind
    }

    /// Whether the fix `f` is back near where one of the last runs before this one ended, nearer than to this run's
    /// last fix, itself more than the slack away: a run of its own then, though in the time between them (a minute
    /// between two polls, a night) the car could have come from that last fix. Else one stale fix would take every fix
    /// after it into its own run, and with it out of the chain. (A step possible as before stays possible from run to
    /// run, so a cut never makes the chain lose a fix.)
    fn back_from_a_jump(&self, f: (f64, f64, u64)) -> bool {
        let Some((last, before)) = self.runs.split_last() else { return false };
        if before.is_empty() {
            return false;
        }
        let km = |r: &FixRun| haversine_km((r.to.0, r.to.1), (f.0, f.1));
        let step = km(last);
        step > FIX_SLACK_KM
            && before.iter().rev().take(BACK_RUNS).any(|r| km(r) < step && reachable(r.to, f, self.max_kmh))
    }

    /// The runs left out: all but the chain of runs with the most fixes in which each can be reached from the one
    /// before it.
    pub fn left_out(&self) -> Vec<FixRun> {
        let runs = &self.runs;
        if runs.len() < 2 {
            return Vec::new();
        }
        // the chain of runs with the most fixes: best[j] = (fixes in the best chain ending with run j, the run before)
        let mut best: Vec<(usize, Option<usize>)> = Vec::with_capacity(runs.len());
        for j in 0..runs.len() {
            let mut pick = (runs[j].size(), None);
            for i in j.saturating_sub(RUN_LOOKBACK)..j {
                let n = best[i].0 + runs[j].size();
                if n > pick.0 && reachable(runs[i].to, runs[j].from, self.max_kmh) {
                    pick = (n, Some(i));
                }
            }
            best.push(pick);
        }
        let mut keep = vec![false; runs.len()];
        let mut at = best.iter().enumerate().max_by(|a, b| a.1.0.cmp(&b.1.0).then(b.0.cmp(&a.0))).map(|(j, _)| j);
        while let Some(j) = at {
            keep[j] = true;
            at = best[j].1;
        }
        runs.iter().zip(&keep).filter(|(_, k)| !**k).map(|(r, _)| *r).collect()
    }
}

/// A jump between one drive's end and the next drive's start at least this long (km) is no drive that was missed:
/// a parked car does not move, and a jump this far is where positions decoded wrong begin or end ([`far_islands`]).
pub const ISLAND_JUMP_KM: f64 = 300.0;

/// The drives before and after a far island start and end within this (km) of each other: the car came back to
/// where it was, so it never went ([`far_islands`]).
pub const ISLAND_BACK_KM: f64 = 50.0;

/// What [`far_islands`] looks at of a drive: its first and last fix (latitude, longitude), and whether its
/// positions can be wrong as a whole (the Screenmate's own GPS frames, read with a layout: an API's or an import's
/// positions are the car's own figures and never are).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DriveEnds {
    pub start: Option<(f64, f64)>,
    pub end: Option<(f64, f64)>,
    pub own_gps: bool,
}

/// How far (degrees) an island's latitude may be from its anchors', and its longitude offset from a wrong layout's
/// step ([`far_islands`]): the distance the car drove between the anchor and the island's own first or last fix.
pub const ISLAND_SLACK_DEG: f64 = 0.75;

/// The longitude offsets (degrees) a wrong GPS layout gives: one bit of the field read in the wrong place, 2^n steps of
/// 1e-6 degrees (4.19° to 134.2°: smaller ones are no 300 km jump at most latitudes, larger ones leave the globe).
fn layout_steps() -> impl Iterator<Item = f64> {
    (22..=27).map(|n| f64::from(1u32 << n) * 1e-6)
}

/// Whether going from `a` to `b` (latitude, longitude) is the jump a wrong GPS layout makes: the same latitude, the
/// longitude off by a [`layout_steps`] (either way, across the date line too), each within [`ISLAND_SLACK_DEG`].
fn layout_jump(a: (f64, f64), b: (f64, f64)) -> bool {
    let dlon = (b.1 - a.1).abs();
    let dlon = dlon.min(360.0 - dlon);
    (b.0 - a.0).abs() <= ISLAND_SLACK_DEG && layout_steps().any(|step| (dlon - step).abs() <= ISLAND_SLACK_DEG)
}

/// The drives (in time order) whose positions are a far island: a run of drives that agree with each other, reached
/// by a jump of [`ISLAND_JUMP_KM`] or more from the drive before and left by another such jump to a drive that starts
/// within [`ISLAND_BACK_KM`] of where the drive before ended, every one of them from the Screenmate's own GPS, and both
/// jumps the one a wrong GPS layout makes ([`layout_jump`]: the same latitude, the longitude a whole bit of the field
/// off: some 1,400 km at 40° for 2^24 steps). That is a stretch of fixes decoded with the wrong layout, which the speed
/// check of [`drop_bad_fixes`] keeps: inside it every step is possible. A real trip that far has the drives there and
/// back, or a jump of another size (a ferry, a car train, a trip whose drives were not logged), and is kept. The runs
/// are looked at in time order, and a run whose drive before is itself an island is no island (with the car home
/// between two bad stretches, home is not the island). Drives without a fix are passed over.
pub fn far_islands(d: &[DriveEnds]) -> Vec<bool> {
    let mut out = vec![false; d.len()];
    let pos: Vec<usize> = (0..d.len()).filter(|&i| d[i].start.is_some() && d[i].end.is_some()).collect();
    let ends = |i: usize| (d[i].start.unwrap_or_default(), d[i].end.unwrap_or_default());
    // the jumps: after the k-th drive with fixes
    let jumps: Vec<usize> = (0..pos.len().saturating_sub(1))
        .filter(|&k| haversine_km(ends(pos[k]).1, ends(pos[k + 1]).0) >= ISLAND_JUMP_KM)
        .collect();
    for w in jumps.windows(2) {
        let (a, b) = (w[0], w[1]);
        if out[pos[a]] {
            continue;
        }
        let island = &pos[a + 1..=b];
        let (before, after) = (ends(pos[a]).1, ends(pos[b + 1]).0);
        let (first, last) = (ends(pos[a + 1]).0, ends(pos[b]).1);
        let back = haversine_km(before, after) <= ISLAND_BACK_KM;
        if back && layout_jump(before, first) && layout_jump(last, after) && island.iter().all(|&i| d[i].own_gps) {
            for &i in island {
                out[i] = true;
            }
        }
    }
    out
}

/// Fixes in a row that agree with each other but not with the last good one: that one was the bad fix (a stale
/// position at the start), so the track goes on from them.
const REANCHOR_AFTER: usize = 3;

/// A step to a fix where the car says it stands is left out when it is at most this long (ms): the fix wanders at a
/// stop. A longer one (fixes far apart) was mostly driven before the car stopped, and is left out only when the car
/// stood at both ends.
const STANDING_STEP_MS: u64 = 5_000;

fn standing(s: &Sample) -> bool {
    s.speed_kmh.is_some_and(|v| v.abs() <= 0.5)
}

/// The length of the GPS track, km: steps between fixes, leaving out jumps faster than `max_kmh` (a bad fix) and
/// steps while the car says it is standing (the fix wanders at a stop; [`STANDING_STEP_MS`]). `None` with fewer than
/// two fixes.
pub(crate) fn gps_km(s: &[&Sample], max_kmh: f64) -> Option<f64> {
    let (mut total, mut steps) = (0.0, 0);
    gps_walk(s, max_kmh, |km, n| (total, steps) = (km, n));
    (steps > 0).then_some(total)
}

/// [`gps_km`] up to each sample of `s`: the km so far and how many steps they are of (0: fewer than two fixes yet).
/// The km between two samples is the difference, with fixes between them where the steps differ.
pub(crate) fn gps_km_upto(s: &[&Sample], max_kmh: f64) -> Vec<(f64, usize)> {
    let mut out = Vec::with_capacity(s.len());
    gps_walk(s, max_kmh, |km, n| out.push((km, n)));
    out
}

/// Walks the GPS track of `s` as [`gps_km`] measures it, telling `each` the km and steps so far after every sample.
fn gps_walk(s: &[&Sample], max_kmh: f64, mut each: impl FnMut(f64, usize)) {
    let plausible = |a: (f64, f64, u64), b: (f64, f64, u64)| {
        let hours = b.2.saturating_sub(a.2).max(1) as f64 / 3_600_000.0;
        haversine_km((a.0, a.1), (b.0, b.1)) / hours <= max_kmh
    };
    let mut last: Option<(f64, f64, u64)> = None;
    let mut last_standing = false;
    // fixes left out since the last good one, as (the newest, how many in a row agree with each other)
    let mut left_out: Option<((f64, f64, u64), usize)> = None;
    let mut total = 0.0;
    let mut steps = 0;
    for x in s {
        let (Some(lat), Some(lon)) = (x.lat, x.lon) else {
            each(total, steps);
            continue;
        };
        let here = (lat, lon, x.t_ms);
        if let Some((la, lo, t)) = last {
            let d = haversine_km((la, lo), (lat, lon));
            if !plausible((la, lo, t), here) {
                // keep measuring from the last good fix, unless the fixes left out agree with each other
                let run = match left_out {
                    Some((prev, n)) if plausible(prev, here) => n + 1,
                    _ => 1,
                };
                left_out = Some((here, run));
                if run >= REANCHOR_AFTER {
                    last = Some(here);
                    last_standing = standing(x);
                    left_out = None;
                }
                each(total, steps);
                continue;
            }
            left_out = None;
            let short = x.t_ms.saturating_sub(t) <= STANDING_STEP_MS;
            if !standing(x) || !(short || last_standing) {
                total += d;
            }
            steps += 1;
        }
        last = Some((lat, lon, x.t_ms));
        last_standing = standing(x);
        each(total, steps);
    }
}

/// Distance from the speed alone, km (only to judge whether a drive moved at all).
pub(crate) fn speed_km(s: &[&Sample], end_ms: u64, max_hold_ms: u64) -> Option<f64> {
    integrate_kwh(s, end_ms, |_| max_hold_ms, |x| x.speed_kmh.map(f64::abs), |_, _| None)
}

/// Elevation changes smaller than this are noise (Elevation3D8 has 1 m steps), m.
const CLIMB_STEP_M: f64 = 2.0;

/// Metres climbed and descended, counted in steps of at least [`CLIMB_STEP_M`].
pub(crate) fn climb(s: &[&Sample]) -> (Option<f64>, Option<f64>) {
    let mut reference: Option<f64> = None;
    let (mut up, mut down) = (0.0, 0.0);
    for e in s.iter().filter_map(|x| x.elevation_m) {
        match reference {
            None => reference = Some(e),
            Some(r) if e - r >= CLIMB_STEP_M => {
                up += e - r;
                reference = Some(e);
            }
            Some(r) if r - e >= CLIMB_STEP_M => {
                down += r - e;
                reference = Some(e);
            }
            Some(_) => {}
        }
    }
    if reference.is_some() { (Some(up), Some(down)) } else { (None, None) }
}

pub(crate) fn mean(values: impl Iterator<Item = f64>) -> Option<f64> {
    let (sum, n) = values.fold((0.0, 0u64), |(s, n), v| (s + v, n + 1));
    (n > 0).then_some(sum / n as f64)
}

pub(crate) fn max(values: impl Iterator<Item = f64>) -> Option<f64> {
    values.fold(None, |m, v| Some(m.map_or(v, |m: f64| m.max(v))))
}

pub(crate) fn min(values: impl Iterator<Item = f64>) -> Option<f64> {
    values.fold(None, |m, v| Some(m.map_or(v, |m: f64| m.min(v))))
}

/// A sample as a position, when it has one.
pub fn position(x: &Sample) -> Option<Position> {
    Some(Position {
        t_ms: x.t_ms,
        lat: x.lat?,
        lon: x.lon?,
        elevation_m: x.elevation_m,
        speed_kmh: x.speed_kmh,
        power_kw: x.battery_power_kw,
        soc: x.car_soc(),
        odometer_km: x.odometer_km,
        range_km: x.range_km,
        outside_temp_c: x.outside_temp_c,
        inside_temp_c: x.inside_temp_c,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
    use super::*;

    fn s(t: u64, p: Option<f64>) -> Sample {
        Sample { t_ms: t, battery_power_kw: p, ..Sample::default() }
    }

    #[test]
    fn power_integrates_with_holds_and_bridges() {
        let v = [s(0, Some(36.0)), s(1000, Some(36.0)), s(2000, None), s(3000, Some(-36.0))];
        let r: Vec<&Sample> = v.iter().collect();
        // 36 kW for 1 s, then for 2 s (held across the sample without power: it says nothing about it), −36 kW for
        // its 1 s: 0.02 kWh
        let e = integrate_kwh(&r, 4000, |_| 10_000, |x| x.battery_power_kw, |_, _| None).unwrap();
        assert!((e - 0.02).abs() < 1e-12, "{e}");
        // held for the hold time at most, however many samples without the power lie in between
        let v = [s(0, Some(36.0)), s(1000, None), s(30_000, None), s(60_000, Some(36.0))];
        let r: Vec<&Sample> = v.iter().collect();
        let e = integrate_kwh(&r, 61_000, |_| 10_000, |x| x.battery_power_kw, |_, _| None).unwrap();
        assert!((e - 0.11).abs() < 1e-12, "{e}");
        // each sample has its own hold time
        let e = integrate_kwh(&r, 61_000, |i| if i == 0 { 20_000 } else { 500 }, |x| x.battery_power_kw, |_, _| None);
        assert!((e.unwrap() - 0.205).abs() < 1e-12, "{e:?}");
        // a 60 s gap: 10 s of it counts, or what the bridge says
        let v = [s(0, Some(36.0)), s(60_000, Some(36.0))];
        let r: Vec<&Sample> = v.iter().collect();
        let held = integrate_kwh(&r, 61_000, |_| 10_000, |x| x.battery_power_kw, |_, _| None).unwrap();
        assert!((held - 0.11).abs() < 1e-12, "{held}");
        let bridged = integrate_kwh(&r, 61_000, |_| 10_000, |x| x.battery_power_kw, |_, _| Some(0.5)).unwrap();
        assert!((bridged - 0.51).abs() < 1e-12);
        assert!(integrate_kwh(&[], 0, |_| 1, |x| x.battery_power_kw, |_, _| None).is_none());
    }

    #[test]
    fn distances() {
        // one degree of latitude is about 111.2 km
        let d = haversine_km((10.0, 20.0), (11.0, 20.0));
        assert!((d - 111.195).abs() < 0.01, "{d}");
        let pts = [(0.0, 0.0001), (0.0, 0.0002), (5.0, 5.0), (0.0, 0.0003)];
        let v: Vec<Sample> = pts
            .iter()
            .enumerate()
            .map(|(i, &(la, lo))| Sample { t_ms: i as u64 * 1000, lat: Some(la), lon: Some(lo), ..Sample::default() })
            .collect();
        let r: Vec<&Sample> = v.iter().collect();
        let km = gps_km(&r, 300.0).unwrap();
        // the jump to 5,5 and back is left out: 0.0002° of longitude at the equator
        assert!((km - 0.0222).abs() < 0.0005, "{km}");
    }

    #[test]
    fn a_bad_first_fix_does_not_hold_the_track_back() {
        // a stale fix 2 km south, then the car driving north at 36 km/h (10 m a second) for a minute
        let mut v = vec![Sample { t_ms: 0, lat: Some(-0.018), lon: Some(0.0), ..Sample::default() }];
        for i in 1..=60u64 {
            let lat = (i as f64 * 0.01) / 111.195;
            v.push(Sample { t_ms: i * 1000, lat: Some(lat), lon: Some(0.0), ..Sample::default() });
        }
        let r: Vec<&Sample> = v.iter().collect();
        let km = gps_km(&r, 300.0).unwrap();
        // the drive's 0.6 km, less the first steps the track waited out; not the 2 km jump from the stale fix
        assert!((0.55..=0.6).contains(&km), "{km}");
    }

    /// A made-up drive due east at about 72 km/h (20 m a second), one fix a second, from 40 N 100 W.
    fn eastward(n: u64) -> Vec<Sample> {
        let step = 0.02 / (111.195 * 40f64.to_radians().cos());
        (0..n)
            .map(|i| Sample {
                t_ms: i * 1000,
                lat: Some(40.0),
                lon: Some(-100.0 + i as f64 * step),
                gps_accuracy_m: Some(3.0),
                speed_kmh: Some(72.0),
                ..Sample::default()
            })
            .collect()
    }

    #[test]
    fn a_run_of_drives_a_whole_bit_away_that_comes_back_is_a_far_island() {
        // a made-up town at 40° N, 20° W (the open sea); the wrong layout puts the longitude 2^24 steps off
        let home = (40.0, -20.0);
        let off = |p: (f64, f64)| (p.0, p.1 - 16.777_216);
        let near = |p: (f64, f64), k: f64| (p.0 + 0.01 * k, p.1 + 0.01 * k);
        let drive = |a: (f64, f64), b: (f64, f64), own: bool| DriveEnds { start: Some(a), end: Some(b), own_gps: own };
        let mut d = vec![drive(home, near(home, 1.0), true), drive(near(home, 1.0), home, true)];
        // three drives decoded with the wrong layout, agreeing with each other
        d.push(drive(off(home), off(near(home, 2.0)), true));
        d.push(drive(off(near(home, 2.0)), off(near(home, 3.0)), true));
        d.push(DriveEnds { start: None, end: None, own_gps: true });
        d.push(drive(off(near(home, 3.0)), off(home), true));
        // and back home
        d.push(drive(near(home, 0.5), home, true));
        let got = far_islands(&d);
        assert_eq!(got, vec![false, false, true, true, false, true, false]);
        // the same far away from an API's positions: kept (the car's own figures)
        let mut api = d.clone();
        api[3].own_gps = false;
        assert!(far_islands(&api).iter().all(|x| !x));
        // a real trip there that ends there: no jump back, kept
        assert!(far_islands(&d[..6]).iter().all(|x| !x));
        // a trip far away and back with the drives there: no jump, kept
        let far = (40.0, -30.0);
        let trip = vec![
            drive(home, near(home, 1.0), true),
            drive(near(home, 1.0), (40.0, -25.0), true),
            drive((40.0, -25.0), far, true),
            drive(far, (40.0, -25.0), true),
            drive((40.0, -25.0), home, true),
        ];
        assert!(far_islands(&trip).iter().all(|x| !x));
    }

    #[test]
    fn home_between_two_bad_stretches_is_no_island_and_real_far_trips_are_kept() {
        let home = (40.0, -20.0);
        let off = |p: (f64, f64)| (p.0, p.1 - 16.777_216);
        let near = |p: (f64, f64), k: f64| (p.0 + 0.01 * k, p.1 + 0.01 * k);
        let drive = |a: (f64, f64), b: (f64, f64)| DriveEnds { start: Some(a), end: Some(b), own_gps: true };
        // home, a bad stretch, home, a bad stretch, home: the wrong layout puts home at the same far spot each time
        let d = vec![
            drive(home, near(home, 1.0)),
            drive(off(near(home, 1.0)), off(home)),
            drive(home, near(home, 1.0)),
            drive(off(near(home, 1.0)), off(home)),
            drive(home, near(home, 1.0)),
        ];
        assert_eq!(far_islands(&d), vec![false, true, false, true, false]);
        // a real trip 10° west whose drives there and back were not logged (no wrong layout's step): kept
        let far = (40.0, -30.0);
        let lost = vec![drive(home, near(home, 1.0)), drive(far, near(far, 1.0)), drive(near(home, 1.0), home)];
        assert!(far_islands(&lost).iter().all(|x| !x));
        // a ferry or car-train holiday: another latitude, kept even a whole bit west
        let ferry = (43.5, -20.0 - 16.777_216);
        let hol = vec![drive(home, near(home, 1.0)), drive(ferry, near(ferry, 1.0)), drive(near(home, 1.0), home)];
        assert!(far_islands(&hol).iter().all(|x| !x));
    }

    #[test]
    fn a_stretch_of_fixes_far_away_at_the_same_latitude_is_left_out() {
        // 120 s of driving; seconds 60 to 69 have a longitude 16.78 degrees east (one bit of the field off): a
        // straight line 1400 km east and a small hook there, at the same latitude
        let mut v = eastward(120);
        for x in &mut v[60..70] {
            x.lon = x.lon.map(|l| l + 16.777216);
        }
        let dropped = drop_bad_fixes(&mut v, MAX_FIX_KMH);
        assert_eq!(dropped, 10);
        assert!(v[60..70].iter().all(|x| x.lat.is_none() && x.lon.is_none() && x.gps_accuracy_m.is_none()));
        assert!(v[60..70].iter().all(|x| x.speed_kmh == Some(72.0)), "the other values stay");
        assert!(v[..60].iter().chain(&v[70..]).all(|x| x.lat == Some(40.0)));
        let r: Vec<&Sample> = v.iter().collect();
        let km = gps_km(&r, 300.0).unwrap();
        assert!((km - 2.38).abs() < 0.05, "{km}");
    }

    #[test]
    fn bad_fixes_at_the_start_or_end_and_placeholders_are_left_out() {
        let mut v = eastward(60);
        v[0].lon = Some(-80.0); // a stale fix from elsewhere
        v[59].lon = Some(-80.0);
        v[30].lon = Some(-FIX_PLACEHOLDER_DEG);
        v[31].lon = None; // half a fix
        assert_eq!(drop_bad_fixes(&mut v, MAX_FIX_KMH), 4);
        assert_eq!(v.iter().filter(|x| x.lat.is_some()).count(), 56);
        // a good drive loses nothing, and a long time between two fixes far apart is no jump
        let mut v = eastward(60);
        v.push(Sample { t_ms: 10 * 3_600_000, lat: Some(40.0), lon: Some(-90.0), ..Sample::default() });
        assert_eq!(drop_bad_fixes(&mut v, MAX_FIX_KMH), 0);
        assert!(real_fix(40.0, -100.0) && !real_fix(0.0, 0.0) && !real_fix(91.0, 0.0) && !real_fix(f64::NAN, 1.0));
    }

    #[test]
    fn a_stale_fix_never_takes_the_fixes_after_it_with_it() {
        // a minute of driving, a stale fix 8 km north a second later, then 20 fixes where the car is: a minute on, or
        // the next morning (from the stale fix the car could have come there in that time)
        for later in [60_000, 10 * 3_600_000] {
            let mut v = eastward(60);
            let last = v[59].clone();
            v.push(Sample { t_ms: 60_000, lat: Some(40.072), ..last.clone() });
            v.extend((0..20).map(|i| Sample { t_ms: 60_000 + later + i * 1000, ..last.clone() }));
            assert_eq!(drop_bad_fixes(&mut v, MAX_FIX_KMH), 1, "{later} ms later");
            assert!(v[60].lat.is_none() && v[61..].iter().all(|x| x.lat == Some(40.0)), "{later} ms later");
        }
        // a stretch decoded wrong, going on far away the next morning, stays left out whole
        let mut v = eastward(80);
        for (i, x) in v.iter_mut().enumerate().skip(60) {
            x.lon = x.lon.map(|l| l + 16.777216);
            if i >= 70 {
                x.t_ms += 10 * 3_600_000;
            }
        }
        assert_eq!(drop_bad_fixes(&mut v, MAX_FIX_KMH), 20);
        assert!(v[60..].iter().all(|x| x.lat.is_none()));
    }

    #[test]
    fn climbs_ignore_small_wobbles() {
        let v: Vec<Sample> = [100.0, 101.0, 100.0, 103.0, 110.0, 109.0, 104.0]
            .iter()
            .map(|&e| Sample { elevation_m: Some(e), ..Sample::default() })
            .collect();
        let r: Vec<&Sample> = v.iter().collect();
        assert_eq!(climb(&r), (Some(10.0), Some(6.0)));
        assert_eq!(climb(&[]), (None, None));
    }
}
