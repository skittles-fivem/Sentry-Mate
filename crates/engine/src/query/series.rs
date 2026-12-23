//! `/cars/{car}/series`: the car's samples as columns, bucketed so a chart gets at most `max_points`, with minima and
//! maxima kept, the state that took most of each bucket, and how much of it has data.

use super::{QResult, QueryError, Scoped, car_of, r, scoped};
use crate::Engine;
use crate::pipeline::all_rows;
use db::StateRow;
use model::{CarId, Sample, State};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The fields a series can have, and how each is read from a sample.
pub const FIELDS: &[&str] = &[
    "soc_pct",
    "soc_bms_pct",
    "usable_soc_pct",
    "range_km",
    "ideal_range_km",
    "energy_remaining_kwh",
    "speed_kph",
    "power_kw",
    "odometer_km",
    "outside_c",
    "cabin_c",
    "battery_c",
    "setpoint_left_c",
    "setpoint_right_c",
    "elevation_m",
    "tyre_fl_kpa",
    "tyre_fr_kpa",
    "tyre_rl_kpa",
    "tyre_rr_kpa",
    "lat",
    "lon",
    "accuracy_m",
    "lv_v",
    "pack_v",
    "pack_a",
    "charge_power_kw",
    "battery_heat_kw",
    "fan_level",
    "climate",
    "heading_deg",
    "full_pack_kwh",
    "bms_state",
    "bms_hv_state",
    "ptc_kw",
];

/// A field's value in a sample. The fields the samples do not hold yet (`usable_soc_pct`, the set points,
/// `battery_heat_kw`, `fan_level`, `heading_deg`, and `climate`, whose column will be text) are null columns.
///
/// A battery %, range or energy of exactly 0 that another figure of the sample says is no reading is null
/// ([`timeline::sample::drop_false_zeros`]: samples stored before it, and the imports' and APIs'), so a chart never
/// draws the car empty where it was not.
fn get(s: &Sample, f: &str) -> Option<f64> {
    let v = get_raw(s, f);
    if v == Some(0.0) && matches!(f, "soc_pct" | "soc_bms_pct" | "range_km" | "ideal_range_km" | "energy_remaining_kwh")
    {
        let mut c = s.clone();
        timeline::sample::drop_false_zeros(&mut c);
        return get_raw(&c, f);
    }
    v
}

/// The lowest voltage (V) a whole pack can have: well under an empty 400 V pack's.
pub(crate) const PACK_MIN_V: f64 = 100.0;

/// The high-voltage pack's voltage; none under [`PACK_MIN_V`]: with its contactors open the reading (a few volts) is
/// not the battery's.
pub(crate) fn pack_volts(s: &Sample) -> Option<f64> {
    s.battery_voltage_v.filter(|v| *v >= PACK_MIN_V)
}

fn get_raw(s: &Sample, f: &str) -> Option<f64> {
    match f {
        // the car's own figure alone (the screen's, else an API's `battery_level`, as the live inputs are fused):
        // never Sentry Mate's estimate from the pack's energy or the rated range
        "soc_pct" => s.car_soc(),
        "soc_bms_pct" => s.soc_bms,
        "range_km" => s.range_km,
        "ideal_range_km" => s.ideal_range_km,
        "energy_remaining_kwh" => s.energy_remaining_kwh,
        "speed_kph" => s.speed_kmh,
        "power_kw" => s.battery_power_kw,
        "odometer_km" => s.odometer_km,
        "outside_c" => s.outside_temp_c,
        "cabin_c" => s.inside_temp_c,
        "battery_c" => s.battery_temp_c,
        "elevation_m" => s.elevation_m,
        "tyre_fl_kpa" => s.tpms_bar[0].map(|b| b * 100.0),
        "tyre_fr_kpa" => s.tpms_bar[1].map(|b| b * 100.0),
        "tyre_rl_kpa" => s.tpms_bar[2].map(|b| b * 100.0),
        "tyre_rr_kpa" => s.tpms_bar[3].map(|b| b * 100.0),
        "lat" => s.lat,
        "lon" => s.lon,
        "accuracy_m" => s.gps_accuracy_m,
        "lv_v" => s.lv_voltage_v,
        // the high-voltage pack's own voltage and current (the BMS on the CAN bus), the current as the Now's
        // `pack_a`: positive into the pack (charging, regenerating), negative out of it
        "pack_v" => pack_volts(s),
        "pack_a" => s.battery_current_a.map(|a| -a + 0.0),
        "charge_power_kw" => s.charge_power_kw,
        "full_pack_kwh" => s.extra.full_pack_kwh,
        "bms_state" => s.extra.bms_state.map(f64::from),
        "bms_hv_state" => s.extra.bms_hv_state.map(f64::from),
        "ptc_kw" => s.extra.ptc_kw,
        _ => None,
    }
}

/// The sample field a series field is read from (for what an import filled: [`timeline::gapfill::slot_bit`]).
fn sample_field(f: &str) -> &str {
    match f {
        "soc_pct" => "soc",
        "soc_bms_pct" => "soc_bms",
        "speed_kph" => "speed_kmh",
        "power_kw" => "battery_power_kw",
        "outside_c" => "outside_temp_c",
        "cabin_c" => "inside_temp_c",
        "battery_c" => "battery_temp_c",
        "tyre_fl_kpa" => "tpms_bar",
        "tyre_fr_kpa" => "tpms_bar",
        "tyre_rl_kpa" => "tpms_bar",
        "tyre_rr_kpa" => "tpms_bar",
        "accuracy_m" => "gps_accuracy_m",
        "lv_v" => "lv_voltage_v",
        "pack_v" => "battery_voltage_v",
        "pack_a" => "battery_current_a",
        other => other,
    }
}

/// Live seconds this far apart at most are live coverage for a series: inside it an import only fills values the
/// live second lacks; outside it the import's seconds are shown (the Tesla API alone polls every minute or so), less
/// the values a live one still holds then ([`timeline::gapfill::fill`]).
pub const SERIES_COVER_MS: u64 = 90_000;

/// Where a sample's values came from: the live inputs (SMO, the Tesla API, TeslaFi's API) and per import site the mask of
/// the values it gave (all bits: the import's own second).
#[derive(Debug, Clone, Copy, Default)]
struct Tag {
    /// The live inputs of the point (none for an import's own second).
    live: model::Inputs,
    imported: [u64; SITES],
}

/// One mask per import site ([`model::ImportSite::index`]).
const SITES: usize = model::ImportSite::ALL.len();

impl Tag {
    fn of_stream(s: model::Stream) -> Tag {
        match s.origin() {
            model::Origin::Smo => Tag { live: model::Inputs::SMO, ..Tag::default() },
            model::Origin::TeslaApi => Tag { live: model::Inputs::TESLA_API, ..Tag::default() },
            model::Origin::TeslafiApi => Tag { live: model::Inputs::TESLAFI_API, ..Tag::default() },
            model::Origin::TeslamateLocal => Tag { live: model::Inputs::TESLAMATE_LOCAL, ..Tag::default() },
            // no car's stream (the live stream is never stored)
            model::Origin::WallConnector | model::Origin::SmoLive => Tag::default(),
            model::Origin::Import(site) => {
                let mut t = Tag::default();
                t.imported[site.index()] = u64::MAX;
                t
            }
        }
    }

    /// The origins of a value with this mask bit.
    fn origins(&self, bit: u64, out: &mut std::collections::BTreeSet<model::Origin>) {
        let own: Vec<usize> = (0..SITES).filter(|&i| self.imported[i] == u64::MAX).collect();
        let by: Vec<usize> =
            if own.is_empty() { (0..SITES).filter(|&i| self.imported[i] & bit != 0).collect() } else { own };
        if by.is_empty() {
            out.extend(self.live.iter().map(|i| model::Stream::from(i).origin()));
        }
        for i in by {
            out.insert(model::Origin::Import(model::ImportSite::ALL[i]));
        }
    }
}

impl Tag {
    /// The origins of the point itself: the import of one of its own seconds, else the live inputs and the imports
    /// that filled one of the fields asked for (`bits`).
    fn gave(&self, bits: u64, out: &mut std::collections::BTreeSet<model::Origin>) {
        let own = self.imported.contains(&u64::MAX);
        if !own {
            self.origins(0, out);
        }
        for (i, m) in self.imported.iter().enumerate() {
            if *m == u64::MAX || m & bits != 0 {
                out.insert(model::Origin::Import(model::ImportSite::ALL[i]));
            }
        }
    }
}

/// Fields whose plain column is the bucket's last value, not its mean (`climate` is text: only its last value means
/// anything).
fn last_by_default(f: &str) -> bool {
    matches!(f, "lat" | "lon" | "accuracy_m" | "odometer_km" | "heading_deg" | "climate")
}

const BUCKETS: &[u64] = &[
    1_000,
    2_000,
    5_000,
    10_000,
    15_000,
    30_000,
    60_000,
    120_000,
    300_000,
    600_000,
    900_000,
    1_800_000,
    3_600_000,
    7_200_000,
    10_800_000,
    21_600_000,
    43_200_000,
    86_400_000,
    172_800_000,
    604_800_000,
];

/// The smallest bucket that fits `[a, b)` in `max` buckets (aligned to UTC; the first holds `a`).
pub fn bucket_for(a: u64, b: u64, max: u64) -> u64 {
    let fits = |w: u64| (b.saturating_sub(1) / w).saturating_sub(a / w) < max;
    for &w in BUCKETS {
        if fits(w) {
            return w;
        }
    }
    let mut days = 8u64;
    while !fits(days * 86_400_000) {
        days = days.saturating_mul(2);
    }
    days * 86_400_000
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Columns {
    /// The fields asked for, in their order.
    pub fields: Vec<String>,
    pub t_ms: Vec<u64>,
    pub values: BTreeMap<String, Vec<Option<f64>>>,
    pub bucket_ms: u64,
    pub coverage_pct: Vec<f64>,
    pub state: Vec<Option<&'static str>>,
    /// The inputs and imports that gave the points (empty when there were none).
    pub sources: Vec<super::SourceRef>,
    pub source_label: String,
    /// Per field asked for, where its values came from (an import that filled what live history lacked is named
    /// here; empty when the field had no value).
    pub value_sources: BTreeMap<String, Vec<super::SourceRef>>,
}

/// `/series` options.
#[derive(Debug, Clone, Default)]
pub struct SeriesQuery {
    pub fields: Vec<String>,
    pub from_ms: Option<u64>,
    pub to_ms: Option<u64>,
    pub max_points: Option<u64>,
    /// `last`, `min`, `max`, `mean`, `p15`, `p85`.
    pub agg: Vec<String>,
    pub source: Option<String>,
}

const DAY: u64 = 86_400_000;

/// One field's values in one bucket, as they stream past: last, min, max and sum exactly; for quantiles the values
/// themselves up to `keep`, then every second one (and so on), evenly over the bucket.
#[derive(Debug, Clone, Default)]
struct Acc {
    n: u64,
    sum: f64,
    min: Option<f64>,
    max: Option<f64>,
    last: Option<f64>,
    kept: Vec<f64>,
    stride: u64,
}

/// One field's values over a stretch of time: `(count, sum, min, max, last)`.
type Sums = (u64, f64, f64, f64, f64);

impl Acc {
    fn add(&mut self, v: f64, keep: usize) {
        if keep > 0 {
            let stride = self.stride.max(1);
            if self.n.is_multiple_of(stride) {
                self.kept.push(v);
                if self.kept.len() >= keep {
                    let mut i = 0;
                    self.kept.retain(|_| {
                        i += 1;
                        i % 2 == 1
                    });
                    self.stride = stride * 2;
                }
            }
        }
        self.n += 1;
        self.sum += v;
        self.min = Some(self.min.map_or(v, |m| m.min(v)));
        self.max = Some(self.max.map_or(v, |m| m.max(v)));
        self.last = Some(v);
    }

    /// The values of a kept hour ([`SlotAcc`]) or short bucket ([`FineAcc`]), after those before it.
    fn merge(&mut self, (n, sum, lo, hi, last): Sums) {
        self.n += n;
        self.sum += sum;
        self.min = Some(self.min.map_or(lo, |m| m.min(lo)));
        self.max = Some(self.max.map_or(hi, |m| m.max(hi)));
        self.last = Some(last);
    }

    /// What [`Self::merge`] takes, when there are values.
    fn sums(&self) -> Option<Sums> {
        match (self.min, self.max, self.last) {
            (Some(lo), Some(hi), Some(last)) => Some((self.n, self.sum, lo, hi, last)),
            _ => None,
        }
    }

    fn get(&mut self, how: &str) -> Option<f64> {
        if self.n == 0 {
            return None;
        }
        match how {
            "last" => self.last,
            "min" => self.min,
            "max" => self.max,
            "mean" => Some(self.sum / self.n as f64),
            "p15" | "p85" => {
                self.kept.sort_by(f64::total_cmp);
                let q = if how == "p15" { 0.15 } else { 0.85 };
                let i = ((self.kept.len().max(1) - 1) as f64 * q).round() as usize;
                self.kept.get(i).copied()
            }
            _ => None,
        }
    }
}

/// `/cars/{car}/series` (default the last 24 hours, 1000 points).
pub fn series(e: &Engine, car: CarId, q: &SeriesQuery, now_ms: u64) -> QResult<Scoped<Columns>> {
    let c = car_of(e, car)?;
    let (a, b) = super::Period::new(q.from_ms, q.to_ms).window(86_400_000, now_ms)?;
    let max = q.max_points.unwrap_or(1000);
    if !(2..=20_000).contains(&max) {
        return Err(QueryError::bad("max_points", "2 to 20000"));
    }
    // the fields once each, in their order; none named: the battery level and the range
    let mut fields: Vec<String> = Vec::new();
    for f in &q.fields {
        if !fields.contains(f) {
            fields.push(f.clone());
        }
    }
    if fields.is_empty() {
        fields = vec!["soc_pct".into(), "range_km".into()];
    }
    let q = &SeriesQuery { fields, ..q.clone() };
    if let Some(bad) = q.fields.iter().find(|f| !FIELDS.contains(&f.as_str())) {
        return Err(QueryError::bad("fields", &format!("{bad} is not a series field")));
    }
    let aggs: Vec<&str> = q.agg.iter().map(String::as_str).collect();
    if let Some(bad) = aggs.iter().find(|x| !["last", "min", "max", "mean", "p15", "p85"].contains(x)) {
        return Err(QueryError::bad("agg", &format!("{bad}: last, min, max, mean, p15 or p85")));
    }
    let source = super::parse_source(q.source.as_deref())?;
    let w = bucket_for(a, b, max);
    let first = a / w * w;
    let n = usize::try_from((b.saturating_sub(1) / w).saturating_sub(a / w) + 1).unwrap_or(0).min(max as usize);
    // the plain column and the extra ones of each field, and how each is worked out
    let mut cols: Vec<(String, usize, &str)> = Vec::new();
    for (fi, f) in q.fields.iter().enumerate() {
        if aggs.is_empty() {
            let plain = if last_by_default(f) { "last" } else { "mean" };
            cols.push((f.clone(), fi, plain));
            if w > 1000 && !last_by_default(f) {
                cols.push((format!("{f}.min"), fi, "min"));
                cols.push((format!("{f}.max"), fi, "max"));
            }
        } else {
            cols.push((f.clone(), fi, aggs[0]));
            if aggs.len() > 1 {
                cols.extend(aggs.iter().map(|x| (format!("{f}.{x}"), fi, *x)));
            }
        }
    }
    let quantiles = cols.iter().any(|(_, _, how)| matches!(*how, "p15" | "p85"));
    // values kept per bucket for quantiles: all of them up to a budget for the whole answer, then an even thinning
    let keep = if quantiles { (4_000_000 / (n.max(1) * q.fields.len())).clamp(16, 4096) } else { 0 };
    let mut accs: Vec<Vec<Acc>> = vec![vec![Acc::default(); n]; q.fields.len()];
    let streams: Vec<model::Stream> = match source {
        None => model::Stream::ALL.to_vec(),
        Some(super::SourceFilter::Live) => model::Stream::LIVE.to_vec(),
        Some(f) => f.streams(),
    };
    // where both imports cover the same time, only the chosen site's points (with `source=all` and `source=import`)
    let sites = match source {
        Some(super::SourceFilter::Import(None)) => super::system::Sites::new(e, car)?,
        _ => super::system::Sites::default(),
    };
    // with `source=all`: the live seconds, with what the chosen import fills; the import's own seconds where there is
    // no live history (and in the spans flipped to the imported side)
    let flipped = if source.is_none() { super::system::flipped_spans(e, car)? } else { Vec::new() };
    let ctx = DayCtx { source, streams, sites, flipped };
    // the streams that gave a point to the answer
    let mut gave = std::collections::BTreeSet::new();
    let mut by_field: Vec<std::collections::BTreeSet<model::Origin>> = vec![Default::default(); q.fields.len()];
    let bits: Vec<u64> = q.fields.iter().map(|f| timeline::gapfill::slot_bit(sample_field(f))).collect();
    let any_bit = bits.iter().fold(0, |a, b| a | b);
    let stamps = super::dayparts::Stamps::of(e, car)?;
    // a day at a time, only the days that have samples: the whole history never sits in memory at once
    let days = stamps.days(&ctx.streams, a, b);
    let gaps = super::gapfill::Gaps::new(e, car, source)?;
    if w.is_multiple_of(SLOT) && !quantiles {
        // buckets of whole hours: each day's sums per hour, kept for the days the window holds whole (made again when
        // the day's files, or those of the days beside it, change)
        // (kept for `source=all`, what the pages ask for; one source's are worked out each time)
        let whole: Vec<u64> =
            days.iter().copied().filter(|&d| source.is_none() && d >= a && d.saturating_add(DAY) <= b).collect();
        let kept = hour_parts(e, car, &ctx, &stamps, &whole)?;
        let mut kept = kept.into_iter().zip(whole).peekable();
        for day in days {
            let part = match kept.peek() {
                Some((_, d)) if *d == day => kept.next().map(|x| x.0),
                _ => None,
            };
            let part = match part {
                Some(p) => p,
                None => {
                    // (a day of whole samples too: in a place, as the days kept are; a cancelled query ends here)
                    let _place = super::workers::here()?;
                    let (x, y) = (day.max(a), day.saturating_add(DAY).min(b));
                    std::sync::Arc::new(day_part(&day_chunk(e, car, &ctx, &gaps, x, y)?, day))
                }
            };
            for (fi, f) in q.fields.iter().enumerate() {
                if let Some(slots) = part.fields.get(f.as_str()) {
                    for s in slots {
                        let t = day + u64::from(s.0) * SLOT;
                        let Some(i) = t.checked_sub(first).and_then(|d| usize::try_from(d / w).ok()).filter(|&i| i < n)
                        else {
                            continue;
                        };
                        let SlotAcc(_, n, sum, lo, hi, last) = *s;
                        accs[fi][i].merge((n, sum, lo, hi, last));
                    }
                }
                if let Some(o) = part.origins.get(f.as_str()) {
                    by_field[fi].extend(o.iter().filter_map(|w| origin_of_word(w)));
                }
            }
            gave.extend(part.gave.iter().filter_map(|w| origin_of_word(w)));
            for (word, mask) in &part.filled {
                if mask & any_bit != 0
                    && let Some(o) = origin_of_word(word)
                {
                    gave.insert(o);
                }
            }
        }
    } else {
        // buckets of 5 minutes to half an hour (a chart of a few days to some weeks): the days the window holds whole
        // are kept in memory, for the fields asked for; the days at its ends are read each time
        let fine = source.is_none()
            && !quantiles
            && (FINE_FROM..SLOT).contains(&w)
            && DAY.is_multiple_of(w)
            && q.fields.len() <= FINE_FIELDS
            && keeps_fine_days();
        let kept: Vec<(u64, std::sync::Arc<FineDay>)> = if fine {
            let key_now = || -> QResult<u64> {
                Ok(super::dayparts::key_of(&[&"series-fine 1", &day_key(e, car, &ctx, HOURS_RULES)?]))
            };
            let key = key_now()?;
            let sites = super::system::Sites::new(e, car)?;
            let holds =
                || key_now().is_ok_and(|k| k == key) && super::system::Sites::new(e, car).is_ok_and(|s| s == sites);
            let (before, after) = read_around(e);
            let whole: Vec<u64> = days.iter().copied().filter(|&d| d >= a && d.saturating_add(DAY) <= b).collect();
            let want: Vec<(u64, u64)> = whole
                .iter()
                .map(|&d| {
                    let stamp = day_stamp(&stamps, &sites, d, (before, after), key);
                    (super::dayparts::key_of(&[&d, &w, &q.fields]), stamp)
                })
                .collect();
            let day_of: std::collections::HashMap<u64, u64> =
                want.iter().map(|x| x.0).zip(whole.iter().copied()).collect();
            let parts = super::dayparts::parts(
                e,
                car,
                "series-fine",
                super::dayparts::Keep::Memory(FineDay::bytes, &holds),
                &want,
                || Ok(super::gapfill::Gaps::new(e, car, source)?.for_days_apart()),
                |gaps, k| {
                    let d = day_of[&k];
                    Ok(fine_day(&whole_day(e, car, &ctx, gaps, d)?, d, w, &q.fields, &bits))
                },
            )?;
            whole.into_iter().zip(parts).collect()
        } else {
            Vec::new()
        };
        let mut kept = kept.into_iter().peekable();
        for day in days {
            // (the days in their order, kept or read)
            if let Some((_, part)) = kept.next_if(|(d, _)| *d == day) {
                super::decoding::go_on()?;
                for (fi, (buckets, from)) in part.fields.iter().enumerate() {
                    for FineAcc(slot, sums) in buckets {
                        let t = day + u64::from(*slot) * w;
                        let Some(i) = t.checked_sub(first).and_then(|d| usize::try_from(d / w).ok()).filter(|&i| i < n)
                        else {
                            continue;
                        };
                        accs[fi][i].merge(*sums);
                    }
                    by_field[fi].extend(from.iter().filter_map(|w| origin_of_word(w)));
                }
                gave.extend(part.gave.iter().filter_map(|w| origin_of_word(w)));
                continue;
            }
            // (a day at a time in a place of the process's few; a cancelled query ends here)
            let _place = super::workers::here()?;
            let (x, y) = (day.max(a), day.saturating_add(DAY).min(b));
            let chunk = day_chunk(e, car, &ctx, &gaps, x, y)?;
            for (s, tag) in &chunk {
                let Some(i) = s.t_ms.checked_sub(first).and_then(|d| usize::try_from(d / w).ok()).filter(|&i| i < n)
                else {
                    continue;
                };
                for (fi, f) in q.fields.iter().enumerate() {
                    if let Some(v) = get(s, f).filter(|v| v.is_finite()) {
                        accs[fi][i].add(v, keep);
                        tag.origins(bits[fi], &mut by_field[fi]);
                    }
                }
                // the inputs and imports that gave the answer a point
                tag.gave(any_bit, &mut gave);
            }
        }
    }
    // (a day or less with nothing but damage: an error, as an empty chart would say that the car sent nothing)
    if gave.is_empty() && b.saturating_sub(a) <= DAY && e.db().damage_key(car) != 0 {
        for &s in &ctx.streams {
            e.db().read_fields::<Sample>(car, s, a, b, &[])?;
        }
    }
    let t_ms: Vec<u64> = (0..n as u64).map(|i| first + i * w).collect();
    let mut values: BTreeMap<String, Vec<Option<f64>>> = BTreeMap::new();
    for (name, fi, how) in &cols {
        values.insert(name.clone(), accs[*fi].iter_mut().map(|acc| r(acc.get(how), 4)).collect());
    }
    let (coverage, state) = coverage_and_state(e, car, &t_ms, w, b, source)?;
    let gave: Vec<model::Origin> = gave.into_iter().collect();
    let value_sources = q
        .fields
        .iter()
        .zip(by_field)
        .map(|(f, o)| (f.clone(), super::source_refs(&o.into_iter().collect::<Vec<_>>())))
        .collect();
    Ok(scoped(
        &c,
        Columns {
            fields: q.fields.clone(),
            t_ms,
            values,
            bucket_ms: w,
            coverage_pct: coverage,
            state,
            sources: super::source_refs(&gave),
            source_label: model::Origin::label_of(&gave),
            value_sources,
        },
    ))
}

/// Hours: what a long period's buckets are summed from (a bucket of whole hours holds whole slots, so its sums,
/// minima, maxima and last values are those of its slots).
const SLOT: u64 = 3_600_000;

/// The shortest buckets whose days are kept ([`FineDay`]): a day in shorter ones takes too much memory for what it
/// saves (a period of so few days is mostly the days at its ends).
const FINE_FROM: u64 = 300_000;

/// The most fields asked for at once whose days are kept in short buckets.
const FINE_FIELDS: usize = 8;

#[cfg(test)]
thread_local! {
    static EVERY_DAY_READ: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f`, whose series in short buckets keep no day and take none kept: every day is read (tests: what the kept
/// days must give).
#[cfg(test)]
pub(crate) fn every_day_read<R>(f: impl FnOnce() -> R) -> R {
    let before = EVERY_DAY_READ.replace(true);
    let r = f();
    EVERY_DAY_READ.set(before);
    r
}

#[cfg(test)]
fn keeps_fine_days() -> bool {
    !EVERY_DAY_READ.get()
}

#[cfg(not(test))]
fn keeps_fine_days() -> bool {
    true
}

/// What a day of a series is read with: the source asked for and what it shows.
struct DayCtx {
    source: Option<super::SourceFilter>,
    streams: Vec<model::Stream>,
    sites: super::system::Sites,
    flipped: Vec<(u64, u64)>,
}

/// The name a day's hours are kept under.
const HOURS: &str = "series-day";

/// The make-up of a day's hours: a change to how a day is read or summed, or to what its stamp stands for, takes a
/// new number, and the one before becomes [`HOURS_BEFORE`] (with a new [`super::dayparts::made_again`]).
const HOURS_RULES: &str = "series-day 6";

/// The one before (of those released): its pack voltage took in the few volts read with the contactors open
/// ([`pack_volts`]), and its other values what can't be right ([`without_impossible`]).
const HOURS_BEFORE: &str = "series-day 4";

/// How far before and after a day's start (whole days) the files lie that the day is read with: the days its samples
/// are filled from, and those before it the local TeslaMate's carried battery % is looked for in.
fn read_around(e: &Engine) -> (u64, u64) {
    let fuse = &e.inner.opts.fuse;
    let margin = fuse.lower_margin_ms().max(fuse.margin_ms() + SERIES_COVER_MS);
    let before = (margin + crate::tesla_in::TESLAMATE_LOOK_BACK_MS).div_ceil(DAY) * DAY;
    (before, margin.div_ceil(DAY).max(1) * DAY)
}

/// The stamp of what is kept of the day `d` for `source=all`, read with the files `around` it ([`read_around`]) and
/// `key` ([`day_key`]): with the lone rows there ([`super::lone`]), so that one makes no other day again.
fn day_stamp(
    stamps: &super::dayparts::Stamps,
    sites: &super::system::Sites,
    d: u64,
    around: (u64, u64),
    key: u64,
) -> u64 {
    let (from, to) = (d.saturating_sub(around.0), d.saturating_add(around.1));
    let stamp = stamps.of_days(from, to, key);
    let near = sites.over(from, to.saturating_add(DAY));
    if near.has_lone() { super::dayparts::key_of(&[&stamp, &near]) } else { stamp }
}

/// The hours of each of `days` (whole ones), kept, else made and kept.
fn hour_parts(
    e: &Engine,
    car: CarId,
    ctx: &DayCtx,
    stamps: &super::dayparts::Stamps,
    days: &[u64],
) -> QResult<Vec<std::sync::Arc<DayPart>>> {
    if days.is_empty() {
        return Ok(Vec::new());
    }
    let key = day_key(e, car, ctx, HOURS_RULES)?;
    let sites = super::system::Sites::new(e, car)?;
    let holds = || {
        day_key(e, car, ctx, HOURS_RULES).is_ok_and(|k| k == key)
            && super::system::Sites::new(e, car).is_ok_and(|s| s == sites)
    };
    let (before, after) = read_around(e);
    let want: Vec<(u64, u64)> = days.iter().map(|&d| (d, day_stamp(stamps, &sites, d, (before, after), key))).collect();
    let old_key = day_key(e, car, ctx, HOURS_BEFORE)?;
    let old = |d: u64| stamps.of_days(d.saturating_sub(before), d.saturating_add(after), old_key);
    let parts = super::dayparts::parts(
        e,
        car,
        HOURS,
        super::dayparts::Keep::StoredWhile { holds: &holds, old: Some(&old) },
        &want,
        || Ok(super::gapfill::Gaps::new(e, car, ctx.source)?.for_days_apart()),
        |gaps, d| Ok(day_part(&whole_day(e, car, ctx, gaps, d)?, d)),
    )?;
    Ok(parts.into_iter().map(without_impossible).collect())
}

/// Whether a car can have the value `v` of the series' field `field` ([`timeline::guard::possible`]).
fn can_be(field: &str, v: f64) -> bool {
    let (of, v) = if field.starts_with("tyre_") { ("tpms_fl_bar", v / 100.0) } else { (sample_field(field), v) };
    timeline::guard::possible(of, Some(v)).is_some()
}

/// A day's hours without those a value no car can have went into: the ones an earlier version kept, which a page is
/// given until they are made again, may have some; those made now have none.
fn without_impossible(part: std::sync::Arc<DayPart>) -> std::sync::Arc<DayPart> {
    let fits = |field: &str, h: &SlotAcc| can_be(field, h.3) && can_be(field, h.4);
    if part.fields.iter().all(|(field, hours)| hours.iter().all(|h| fits(field, h))) {
        return part;
    }
    let mut part = DayPart::clone(&part);
    for (field, hours) in &mut part.fields {
        hours.retain(|h| fits(field, h));
    }
    std::sync::Arc::new(part)
}

/// The points of the whole day `d`, to be kept: filled as the choices are now, not as they were when the thread that
/// makes it began ([`super::gapfill::Gaps::renew`]).
fn whole_day(
    e: &Engine,
    car: CarId,
    ctx: &DayCtx,
    gaps: &mut super::gapfill::Gaps<'_>,
    d: u64,
) -> QResult<Vec<(Sample, Tag)>> {
    gaps.renew(ctx.source)?;
    day_chunk(e, car, ctx, gaps, d, d + DAY)
}

/// How many days' hours are made again at a time ([`make_hours_again`]): a whole history's are never all held.
const AGAIN_RUN: usize = 64;

/// Makes the hours kept of the car's days again where an earlier version kept them, the newest days first (in the
/// background: [`crate::warm`]). Whether any are kept at all.
pub(crate) fn make_hours_again(e: &Engine, car: CarId) -> QResult<bool> {
    let ctx = DayCtx {
        source: None,
        streams: model::Stream::ALL.to_vec(),
        sites: super::system::Sites::default(),
        flipped: super::system::flipped_spans(e, car)?,
    };
    let stamps = super::dayparts::Stamps::of(e, car)?;
    // (one of a day whose samples are gone is never asked for)
    let mut days: Vec<u64> = Vec::new();
    for &d in stamps.days(&ctx.streams, 0, u64::MAX).iter().rev() {
        super::decoding::go_on()?;
        if super::dayparts::is_kept(e, &format!("car/{car}/{HOURS}/{d}")) {
            days.push(d);
        }
    }
    // (a day that cannot be read leaves the others to be made)
    let mut all: QResult<()> = Ok(());
    for run in days.chunks(AGAIN_RUN) {
        super::decoding::go_on()?;
        all = all.and(hour_parts(e, car, &ctx, &stamps, run).map(drop));
    }
    all.map(|()| !days.is_empty())
}

/// A key of what a day's part rests on besides the days' files: the source, which import is shown where, the spans
/// flipped to the imported side, whether imports fill gaps, how inputs are fused and the order they win in, and the
/// part's own make-up ([`HOURS_RULES`]; with [`HOURS_BEFORE`], the key as that version made it).
fn day_key(e: &Engine, car: CarId, ctx: &DayCtx, rules: &str) -> QResult<u64> {
    let gap_sites = match ctx.source {
        // (the lone rows are in the stamps of the days they are near: [`day_stamp`])
        None => Some(super::system::Sites::new(e, car)?.over(0, 0)),
        Some(_) => None,
    };
    let fill = super::fleet::gap_fill_on(e, car)?;
    let order = e.source_order(car);
    Ok(super::dayparts::key_of(&[
        &rules,
        &ctx.source,
        &ctx.sites,
        &gap_sites,
        &ctx.flipped,
        &fill,
        &e.inner.opts.fuse,
        &SERIES_COVER_MS,
        &FIELDS,
        &order,
    ]))
}

/// The points of `[x, y)` (within one UTC day) of the series' source, in time order, each with where its values came
/// from. A stream's day that is damaged gives none.
fn day_chunk(
    e: &Engine,
    car: CarId,
    ctx: &DayCtx,
    gaps: &super::gapfill::Gaps<'_>,
    x: u64,
    y: u64,
) -> QResult<Vec<(Sample, Tag)>> {
    let (source, streams) = (ctx.source, &ctx.streams);
    let in_flipped = |t: u64| {
        let i = ctx.flipped.partition_point(|s| s.1 <= t);
        ctx.flipped.get(i).is_some_and(|s| s.0 <= t)
    };
    let mut chunk: Vec<(Sample, Tag)> = Vec::new();
    // SMO's and the APIs' seconds fused as the timeline is (inside SMO's coverage SMO's second, no API second
    // beside it), never summed
    let live = model::Stream::LIVE.iter().all(|s| streams.contains(s));
    if live {
        let lf = e.live_fused_past_damage(car, x, y)?;
        let mut pts = lf.samples;
        if !ctx.flipped.is_empty() {
            pts.retain(|p| !in_flipped(p.t_ms));
        }
        let tag_of = |t: u64| timeline::fuse::inputs_at(&lf.marks, t);
        if source.is_none() {
            let mut g = gaps.samples(pts, x, y, SERIES_COVER_MS, super::gapfill::Own::Always)?;
            let samples = std::mem::take(&mut g.samples);
            chunk.reserve_exact(samples.len());
            for p in samples {
                let mut tag = Tag::default();
                for (_, site, mask) in g.at(p.t_ms) {
                    tag.imported[site.index()] |= mask;
                }
                if tag.imported.iter().all(|m| *m != u64::MAX) {
                    tag.live = tag_of(p.t_ms);
                }
                chunk.push((p, tag));
            }
        } else {
            chunk.extend(pts.into_iter().map(|p| {
                let live = tag_of(p.t_ms);
                (p, Tag { live, ..Tag::default() })
            }));
        }
    }
    for &s in streams {
        if live && model::Stream::LIVE.contains(&s) {
            continue;
        }
        // (with `source=all` the import's points came with the live seconds)
        if source.is_none() && s.is_imported() {
            continue;
        }
        // (the local TeslaMate's older samples carried its last battery % with a new time: rules-8)
        // (nor the Tesla API's seconds found to be no reading)
        let own = model::Input::apis().find(|i| model::Stream::from(*i) == s);
        let mut pts = match own {
            Some(i) => e.input_points_past_damage(car, i, x, y)?,
            None => e.points_read_past_damage(car, s, x, y)?,
        };
        if let Some(site) = s.origin().site() {
            pts.retain(|p| ctx.sites.shows(site, p.t_ms));
        }
        chunk.extend(pts.into_iter().map(|p| (p, Tag::of_stream(s))));
    }
    chunk.sort_by_key(|(s, _)| s.t_ms);
    // the battery line: the screen's figure first, as the Now shows it (an API's level only once the screen has sent
    // none for a while), so the screen's figure of the stretch before the day counts too
    let before = if streams.contains(&model::Stream::from(model::Input::Smo)) {
        super::screen_first::ScreenFirst::before(e, car, x)?
    } else {
        super::screen_first::ScreenFirst::default()
    };
    screen_first(&mut chunk, before);
    Ok(chunk)
}

/// The battery % of points in time order where the car's screen figure is shown, as in the Now
/// ([`super::screen_first::ScreenFirst`]): a point's other figure of the car's (an API input's or an import's
/// `battery_level`) is left out while the screen sent its figure in the time before it (`sf`: from the newest screen
/// figure before the points). Sentry Mate's estimate is never on the line ([`Sample::car_soc`]).
fn screen_first(chunk: &mut [(Sample, Tag)], mut sf: super::screen_first::ScreenFirst) {
    for (s, _) in chunk.iter_mut() {
        if s.soc.is_some() && !sf.keep(s.t_ms, s.soc_basis) {
            s.soc = None;
        }
    }
}

/// One field's values in one hour of a day: `(hour, count, sum, min, max, last)`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
struct SlotAcc(
    u8,
    u64,
    #[serde(with = "super::dayparts::exact")] f64,
    #[serde(with = "super::dayparts::exact")] f64,
    #[serde(with = "super::dayparts::exact")] f64,
    #[serde(with = "super::dayparts::exact")] f64,
);

/// A UTC day of a series (or the part of it in the window), summed per hour: every field's values, and where they
/// came from (origins by their stream's name on disk, which never changes).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct DayPart {
    /// Per field with values: its hours with values, in order.
    fields: BTreeMap<String, Vec<SlotAcc>>,
    /// Per field with values: where they came from.
    origins: BTreeMap<String, Vec<String>>,
    /// Where the points came from, less the imports that only filled values (`filled`).
    gave: Vec<String>,
    /// Per import site: the values (mask bits) it filled in points that were not its own.
    filled: BTreeMap<String, u64>,
}

fn origin_word(o: model::Origin) -> Option<&'static str> {
    model::Stream::ALL.into_iter().find(|s| s.origin() == o).map(model::Stream::dir_name)
}

fn origin_of_word(w: &str) -> Option<model::Origin> {
    model::Stream::ALL.into_iter().find(|s| s.dir_name() == w).map(model::Stream::origin)
}

fn origin_words(o: &std::collections::BTreeSet<model::Origin>) -> Vec<String> {
    o.iter().filter_map(|o| origin_word(*o)).map(str::to_string).collect()
}

/// One field's values in one bucket of a day, the buckets counted from the day's start.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct FineAcc(u16, Sums);

/// A whole UTC day of a series in buckets shorter than an hour, for the fields asked for alone. In memory only (never
/// written: its form can change freely).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct FineDay {
    /// Per field asked for, in their order: its buckets with values, in order, and where the values came from (as in
    /// [`DayPart`]).
    fields: Vec<(Vec<FineAcc>, Vec<String>)>,
    /// Where the points came from, the imports that filled one of the fields too.
    gave: Vec<String>,
}

impl FineDay {
    /// About how many bytes it takes.
    fn bytes(&self) -> usize {
        // (a word, and what a small allocation costs)
        const WORD: usize = size_of::<String>() + 32;
        let field = |(buckets, from): &(Vec<FineAcc>, Vec<String>)| {
            size_of::<(Vec<FineAcc>, Vec<String>)>() + size_of_val(buckets.as_slice()) + from.len() * WORD
        };
        size_of::<FineDay>() + self.fields.iter().map(field).sum::<usize>() + self.gave.len() * WORD
    }
}

/// A day's points in buckets of `w` (`day` its start; the points all in it, in time order), for `fields` (whose mask
/// bits are `bits`).
fn fine_day(chunk: &[(Sample, Tag)], day: u64, w: u64, fields: &[String], bits: &[u64]) -> FineDay {
    let n = usize::try_from(DAY / w).unwrap_or(0);
    let any_bit = bits.iter().fold(0, |a, b| a | b);
    let mut accs: Vec<Vec<Acc>> = vec![vec![Acc::default(); n]; fields.len()];
    let mut origins: Vec<std::collections::BTreeSet<model::Origin>> = vec![Default::default(); fields.len()];
    let mut gave = std::collections::BTreeSet::new();
    for (s, tag) in chunk {
        let Some(i) = s.t_ms.checked_sub(day).and_then(|d| usize::try_from(d / w).ok()).filter(|&i| i < n) else {
            continue;
        };
        for (fi, f) in fields.iter().enumerate() {
            if let Some(v) = get(s, f).filter(|v| v.is_finite()) {
                accs[fi][i].add(v, 0);
                tag.origins(bits[fi], &mut origins[fi]);
            }
        }
        tag.gave(any_bit, &mut gave);
    }
    let of_field = |(accs, origins): (Vec<Acc>, std::collections::BTreeSet<model::Origin>)| {
        let mut buckets: Vec<FineAcc> =
            (0u16..).zip(&accs).filter_map(|(i, acc)| acc.sums().map(|s| FineAcc(i, s))).collect();
        buckets.shrink_to_fit();
        (buckets, origin_words(&origins))
    };
    FineDay { fields: accs.into_iter().zip(origins).map(of_field).collect(), gave: origin_words(&gave) }
}

/// The hourly sums of a day's points (`day` its start; the points all in it, in time order).
fn day_part(chunk: &[(Sample, Tag)], day: u64) -> DayPart {
    let slots = usize::try_from(DAY / SLOT).unwrap_or(24);
    let mut accs: Vec<Vec<Acc>> = vec![vec![Acc::default(); slots]; FIELDS.len()];
    let mut origins: Vec<std::collections::BTreeSet<model::Origin>> = vec![Default::default(); FIELDS.len()];
    let bits: Vec<u64> = FIELDS.iter().map(|f| timeline::gapfill::slot_bit(sample_field(f))).collect();
    let mut gave = std::collections::BTreeSet::new();
    let mut filled = [0u64; SITES];
    for (s, tag) in chunk {
        let Some(h) = s.t_ms.checked_sub(day).and_then(|d| usize::try_from(d / SLOT).ok()).filter(|&h| h < slots)
        else {
            continue;
        };
        for (fi, f) in FIELDS.iter().enumerate() {
            if let Some(v) = get(s, f).filter(|v| v.is_finite()) {
                accs[fi][h].add(v, 0);
                tag.origins(bits[fi], &mut origins[fi]);
            }
        }
        // (the imports that filled fields asked for are added for the answer: `filled`)
        tag.gave(0, &mut gave);
        for (k, m) in tag.imported.iter().enumerate() {
            if *m != u64::MAX {
                filled[k] |= m;
            }
        }
    }
    let mut part = DayPart { gave: origin_words(&gave), ..DayPart::default() };
    for (fi, f) in FIELDS.iter().enumerate() {
        let v: Vec<SlotAcc> = accs[fi]
            .iter()
            .enumerate()
            .filter_map(|(h, a)| match (a.n, a.min, a.max, a.last) {
                (1.., Some(lo), Some(hi), Some(last)) => {
                    Some(SlotAcc(u8::try_from(h).unwrap_or(u8::MAX), a.n, a.sum, lo, hi, last))
                }
                _ => None,
            })
            .collect();
        if !v.is_empty() {
            part.fields.insert((*f).to_string(), v);
        }
        if !origins[fi].is_empty() {
            part.origins.insert((*f).to_string(), origin_words(&origins[fi]));
        }
    }
    for (k, m) in filled.iter().enumerate() {
        if *m != 0
            && let Some(w) = origin_word(model::Origin::Import(model::ImportSite::ALL[k]))
        {
            part.filled.insert(w.to_string(), *m);
        }
    }
    part
}
/// The streams with sample days meeting `[a, b)`, as origins (what a chart over that window draws from).
pub(crate) fn origins_between(e: &Engine, car: CarId, a: u64, b: u64) -> QResult<Vec<model::Origin>> {
    let mut out = Vec::new();
    for s in model::Stream::ALL {
        let days = e.db().days_past_damage::<Sample>(car, s)?;
        if days.iter().any(|d| d.start_ms.saturating_add(DAY) > a && d.start_ms < b) {
            out.push(s.origin());
        }
    }
    Ok(out)
}

/// Per bucket of `t_ms` (each `w` long, the last ending by `b`): the share with known data (asleep counts as known)
/// and the state that took most of it, from the car's state spans, drives and charges.
pub(crate) fn coverage_and_state(
    e: &Engine,
    car: CarId,
    t_ms: &[u64],
    w: u64,
    b: u64,
    source: Option<super::SourceFilter>,
) -> QResult<(Vec<f64>, Vec<Option<&'static str>>)> {
    let n = t_ms.len();
    let first = t_ms.first().copied().unwrap_or(b);
    // every source's states are each moment's once; one source's are its own rows
    let spans: Vec<model::StateSpan> = match source {
        None => super::timeline::states_once(e, car, first, b, &super::system::Shown::new(e, car, None)?)?,
        Some(f) => all_rows::<StateRow>(e.db(), car, first, b, Some(f.family()))?.into_iter().map(|s| s.span).collect(),
    };
    let mut coverage = Vec::with_capacity(n);
    let mut state = Vec::with_capacity(n);
    let drives =
        super::drives::rows(e, car, &super::Period::new(Some(first.saturating_sub(86_400_000)), Some(b)), source)?;
    let charges =
        super::charges::rows(e, car, &super::Period::new(Some(first.saturating_sub(7 * 86_400_000)), Some(b)), source)?;
    // the lists are in time order and do not overlap within themselves: each bucket starts looking where the one
    // before stopped
    let (mut si, mut di, mut ci) = (0usize, 0usize, 0usize);
    let words = ["driving", "charging", "parked", "asleep", "unknown"];
    for &t in t_ms {
        let (x, y) = (t, t + w);
        let mut by: [u64; 5] = [0; 5]; // driving, charging, parked, asleep, unknown
        let mut known = 0;
        while spans.get(si).is_some_and(|s| s.end_ms <= x) {
            si += 1;
        }
        for s in spans[si.min(spans.len())..].iter().take_while(|s| s.start_ms < y) {
            let len = s.end_ms.min(y).saturating_sub(s.start_ms.max(x));
            match s.state {
                State::Online => {
                    by[2] += len;
                    known += len;
                }
                State::Asleep => {
                    by[3] += len;
                    known += len;
                }
                State::Unknown => by[4] += len,
            }
        }
        let overlap = |s: u64, en: u64| en.min(y).saturating_sub(s.max(x));
        while drives.get(di).is_some_and(|d| d.end_ms <= x) {
            di += 1;
        }
        while charges.get(ci).is_some_and(|c| c.end_ms <= x) {
            ci += 1;
        }
        let dr: u64 = drives[di.min(drives.len())..]
            .iter()
            .take_while(|d| d.start_ms < y)
            .map(|d| overlap(d.start_ms, d.end_ms))
            .sum();
        let ch: u64 = charges[ci.min(charges.len())..]
            .iter()
            .take_while(|c| c.start_ms < y)
            .map(|c| overlap(c.start_ms, c.end_ms))
            .sum();
        by[0] = dr;
        by[1] = ch;
        by[2] = by[2].saturating_sub(dr + ch);
        by[4] += w.saturating_sub(known.max(dr + ch) + by[4]);
        coverage.push(r(Some(known.max(dr + ch).min(w) as f64 / w as f64 * 100.0), 1).unwrap_or(0.0));
        // (of two that took as long the first: the more is known of it, a drive before the parked time around it)
        let best = by.iter().enumerate().rev().max_by_key(|(_, v)| **v).map(|(i, _)| words[i]);
        state.push(best);
    }
    Ok((coverage, state))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn the_smallest_bucket_that_fits() {
        assert_eq!(bucket_for(0, 1000 * 1000, 1000), 1000);
        assert_eq!(bucket_for(0, 86_400_000, 1000), 120_000);
        assert_eq!(bucket_for(500, 2500, 2), 2_000);
        assert!(bucket_for(0, 1000 * 86_400_000, 10).is_multiple_of(86_400_000));
    }

    /// The hours the version before kept: a page shows them, making none, until the background made them all again
    /// (however old the day).
    #[test]
    fn hours_an_earlier_version_kept_are_made_again_in_the_background() {
        use super::super::dayparts::{Stamps, tests as kit, write_kept};
        use super::super::workers;
        let (_dir, e) = kit::engine();
        let car = kit::a_car(&e);
        let day0 = 1_700_000_000_000 / DAY * DAY;
        let end = day0 + 3 * DAY;
        let pts: Vec<Sample> =
            (0..72).map(|h| Sample { t_ms: day0 + h * SLOT, soc: Some(50.0), ..Sample::default() }).collect();
        e.db().write_points(car, model::Source::Live, day0, end, &pts).unwrap();
        assert!(!make_hours_again(&e, car).unwrap(), "none kept");
        // as that version stamped them, their figures made up (the pack's volts with a reading of its open contactors)
        let ctx = DayCtx {
            source: None,
            streams: model::Stream::ALL.to_vec(),
            sites: super::super::system::Sites::default(),
            flipped: Vec::new(),
        };
        let old_key = day_key(&e, car, &ctx, HOURS_BEFORE).unwrap();
        let stamps = Stamps::of(&e, car).unwrap();
        let (before, after) = read_around(&e);
        for d in [day0, day0 + DAY, day0 + 2 * DAY] {
            let hours: Vec<SlotAcc> = (0..24).map(|h| SlotAcc(h, 1, 99.0, 99.0, 99.0, 99.0)).collect();
            let part = DayPart { fields: BTreeMap::from([("soc_pct".to_string(), hours)]), ..DayPart::default() };
            write_kept(&e, &format!("car/{car}/{HOURS}/{d}"), stamps.of_days(d - before, d + after, old_key), &part);
        }
        let q = SeriesQuery {
            fields: vec!["soc_pct".into()],
            from_ms: Some(day0),
            to_ms: Some(end),
            max_points: Some(72),
            ..SeriesQuery::default()
        };
        let p = workers::own_places(1);
        let ask = || {
            let begun = p.pieces_begun();
            let s = workers::in_places(p, || series(&e, car, &q, end)).unwrap().body;
            assert_eq!(s.bucket_ms, SLOT);
            assert_eq!(p.pieces_begun(), begun, "a page made a day");
            s.values["soc_pct"].clone()
        };
        assert_eq!(ask(), vec![Some(99.0); 72]);
        assert!(workers::in_background(|| make_hours_again(&e, car)).unwrap());
        assert_eq!(ask(), vec![Some(50.0); 72]);
        e.forget_stamped();
        assert_eq!(ask(), vec![Some(50.0); 72], "on disk too");
    }

    /// An hour kept by an earlier version with a value no car can have in it is not shown; its other hours are.
    #[test]
    fn a_kept_hour_with_an_impossible_value_is_not_shown() {
        let hour = |h: u8, lo: f64, hi: f64| SlotAcc(h, 2, lo + hi, lo, hi, hi);
        let day = |range: Vec<SlotAcc>, tyre: Vec<SlotAcc>| {
            std::sync::Arc::new(DayPart {
                fields: BTreeMap::from([("range_km".to_string(), range), ("tyre_fl_kpa".to_string(), tyre)]),
                ..DayPart::default()
            })
        };
        let good = day(vec![hour(0, 300.0, 310.0)], vec![hour(0, 280.0, 295.0)]);
        assert_eq!(without_impossible(good.clone()), good);
        let bad = day(vec![hour(0, 300.0, 310.0), hour(1, -57.0, 310.0)], vec![hour(0, 280.0, 295.0)]);
        assert_eq!(without_impossible(bad), good);
        let bad = day(vec![hour(0, 300.0, 310.0)], vec![hour(0, 280.0, 295.0), hour(3, 290.0, 6_553.0)]);
        assert_eq!(without_impossible(bad), good);
    }

    /// The few volts read with the contactors open are not the pack's: not in a bucket's lowest, and not in the hours an
    /// earlier version kept with them.
    #[test]
    fn the_pack_voltage_leaves_out_the_readings_of_open_contactors() {
        use super::super::dayparts::{Stamps, tests as kit, write_kept};
        use super::super::workers;
        let (_dir, e) = kit::engine();
        let car = kit::a_car(&e);
        let day0 = 1_700_000_000_000 / DAY * DAY;
        let at = |s: u64, v: f64| Sample {
            t_ms: day0 + 10 * SLOT + s * 1000,
            battery_voltage_v: Some(v),
            ..Sample::default()
        };
        let pts = [at(0, 380.0), at(1, 2.4), at(2, 381.0)];
        e.db().write_points(car, model::Source::Live, day0, day0 + DAY, &pts).unwrap();
        // the day as the version before kept it: its hour's lowest is the open contactors' reading
        let ctx = DayCtx {
            source: None,
            streams: model::Stream::ALL.to_vec(),
            sites: super::super::system::Sites::default(),
            flipped: Vec::new(),
        };
        let old_key = day_key(&e, car, &ctx, HOURS_BEFORE).unwrap();
        let (before, after) = read_around(&e);
        let stamp = Stamps::of(&e, car).unwrap().of_days(day0 - before, day0 + after, old_key);
        let hour = SlotAcc(10, 3, 763.4, 2.4, 381.0, 381.0);
        let part = DayPart { fields: BTreeMap::from([("pack_v".to_string(), vec![hour])]), ..DayPart::default() };
        write_kept(&e, &format!("car/{car}/{HOURS}/{day0}"), stamp, &part);
        // (as the background does: a page is given the hours as they were kept until then)
        assert!(workers::in_background(|| make_hours_again(&e, car)).unwrap());
        let min = |points: u64| {
            let q = SeriesQuery {
                fields: vec!["pack_v".into()],
                from_ms: Some(day0),
                to_ms: Some(day0 + DAY),
                max_points: Some(points),
                ..SeriesQuery::default()
            };
            let s = series(&e, car, &q, day0 + DAY).unwrap().body;
            s.values["pack_v.min"].iter().copied().flatten().next()
        };
        assert_eq!((min(24), min(1440)), (Some(380.0), Some(380.0)));
    }

    /// A thread keeps one filling for all the days it makes: with one begun while the filling was off, a day made once
    /// it is on again (its stamp says so) is filled.
    #[test]
    fn a_day_to_keep_is_filled_as_the_choice_is_now_not_as_its_thread_began() {
        use super::super::{dayparts::tests as kit, gapfill::Gaps};
        let (_dir, e) = kit::engine();
        let car = kit::a_car(&e);
        let day0 = 1_780_000_000_000 / DAY * DAY;
        kit::three_inputs(&e, car, day0, 3);
        let ctx = DayCtx {
            source: None,
            streams: model::Stream::ALL.to_vec(),
            sites: super::super::system::Sites::default(),
            flipped: Vec::new(),
        };
        let d = day0 + DAY;
        let made = |gaps: &mut Gaps<'_>| day_part(&whole_day(&e, car, &ctx, gaps, d).unwrap(), d);
        e.set_import_gap_fill(false);
        let mut begun = Gaps::new(&e, car, None).unwrap().for_days_apart();
        let off = made(&mut begun);
        e.set_import_gap_fill(true);
        let on = made(&mut Gaps::new(&e, car, None).unwrap().for_days_apart());
        assert_ne!(on, off);
        assert_eq!(made(&mut begun), on);
    }

    #[test]
    fn the_battery_line_is_the_screens_figure_then_an_api_level_once_the_screen_is_silent_and_never_the_estimate() {
        use super::super::screen_first::ScreenFirst;
        use model::SocBasis;
        let p = |t_s: u64, soc: f64, basis: Option<SocBasis>| {
            (Sample { t_ms: t_s * 1000, soc: Some(soc), soc_basis: basis, ..Sample::default() }, Tag::default())
        };
        let screen = Some(SocBasis::Screen);
        let mut chunk = vec![
            p(0, 99.0, screen),
            p(5, 93.0, Some(SocBasis::BmsEnergy)),
            p(30, 80.0, None),
            p(60, 99.0, screen),
            p(90, 95.0, None),
            // the screen silent since 60 s: an API level 10 minutes and more after it is the line
            p(661, 97.0, None),
            p(700, 99.0, screen),
        ];
        screen_first(&mut chunk, ScreenFirst::default());
        let line: Vec<Option<f64>> = chunk.iter().map(|(s, _)| get(s, "soc_pct")).collect();
        assert_eq!(line, [Some(99.0), None, None, Some(99.0), None, Some(97.0), Some(99.0)]);
        // the screen's figure of just before the day counts; without one, an API level is the line
        let mut day = vec![p(100, 80.0, None)];
        let mut seeded = ScreenFirst::default();
        seeded.keep(0, screen);
        screen_first(&mut day, seeded);
        assert_eq!(day[0].0.soc, None);
        let mut day = vec![p(100, 80.0, None), p(101, 93.0, Some(SocBasis::RatedRange))];
        screen_first(&mut day, ScreenFirst::default());
        assert_eq!([get(&day[0].0, "soc_pct"), get(&day[1].0, "soc_pct")], [Some(80.0), None]);
    }

    #[test]
    fn the_pack_current_is_positive_into_the_pack_as_the_nows_and_both_pack_fields_are_filled_slots() {
        let s = Sample { battery_voltage_v: Some(371.5), battery_current_a: Some(120.0), ..Sample::default() };
        assert_eq!(get(&s, "pack_v"), Some(371.5));
        // the sample's current is positive out of the pack (driving); the series', as the Now's, into it
        assert_eq!(get(&s, "pack_a"), Some(-120.0));
        let regen = Sample { battery_current_a: Some(-35.0), ..Sample::default() };
        assert_eq!(get(&regen, "pack_a"), Some(35.0));
        let none = Sample { battery_current_a: Some(0.0), ..Sample::default() };
        assert!(get(&none, "pack_a").is_some_and(|a| a.is_sign_positive()), "no -0");
        assert_eq!(get(&Sample::default(), "pack_v"), None);
        for f in ["pack_v", "pack_a"] {
            assert!(FIELDS.contains(&f), "{f}");
            assert_ne!(timeline::gapfill::slot_bit(sample_field(f)), 0, "{f} names a sample slot");
        }
    }

    #[test]
    fn buckets_sum_as_they_stream_and_quantiles_stay_close_when_thinned() {
        let mut all = Acc::default();
        let mut thin = Acc::default();
        for i in 0..10_000u32 {
            let v = f64::from((i * 7919) % 10_000);
            all.add(v, 1_000_000);
            thin.add(v, 64);
        }
        assert_eq!(all.get("min"), Some(0.0));
        assert_eq!(all.get("max"), Some(9999.0));
        assert_eq!(all.get("mean"), Some(4999.5));
        assert_eq!(all.get("last"), Some(f64::from((9999u32 * 7919) % 10_000)));
        assert_eq!(all.get("p15"), Some(1500.0));
        assert!(thin.kept.len() < 64);
        let p = thin.get("p85").unwrap();
        assert!((p - 8500.0).abs() < 600.0, "{p}");
        assert_eq!(Acc::default().get("mean"), None);
    }
}
