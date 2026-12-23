// What pages need to put decoded signals and stored series on the timeline (core/scrub.js): the lanes of a signal
// or a series field, and the loader that asks the API for the lanes of the view.
//
//   const lanes = rows.map((row, i) => signalLane(row, i));            // a row of /signals/latest
//   const lane = seriesLane('soc_pct', 0);                              // a field of /series (stored, fast)
//   const tl = mountScrub(el, ctx, { ..., lanes, load: laneLoader(ctx, `cars/${enc(car)}`, () => lanes) });
//
// A lane made here also carries source ('signal' or 'series'), which the timeline ignores and the loader reads.

import { kindOf } from '../shared/units.js';

/**
 * Every signal of the car's newest log, as rows of /signals/latest. In one page (5000, the server's largest for this
 * list): each page has the server decode the whole log again. base: `cars/<id>`.
 */
// (some signal files spell the unit "KWh": it is the same one)
export const allSignals = async (ctx, base) => (await ctx.api.list(`${base}/signals/latest`, {}, { limit: 5000 }).all({ max: 20000 }))
  .map((s) => (s.unit === 'KWh' ? { ...s, unit: 'kWh' } : s));

// a signal's DBC unit -> the unit kind of shared/units.js (so it follows the person's units)
export const UNIT_KIND = { km: 'distance', 'km/h': 'speed', '°C': 'temperature', kPa: 'pressure', kWh: 'energy', kW: 'power', '%': 'percent', V: 'voltage', A: 'current', m: 'length' };
export const signalKind = (s) => (s.series === 'odometer' ? 'odometer' : UNIT_KIND[s.unit] || null);

export const LANE_COLORS = ['--c-power', '--c-soc', '--live', '--warm', '--c-regen', '--c-charge', '--c-speed'];
export const MAX_LANES = 8;

/** The lane of a row of /signals/latest (`kind: "named"` gives bands). i picks its colour. */
export function signalLane(row, i = 0) {
  const named = row.kind === 'named' || (row.kind == null && row.value_name != null);
  return {
    id: row.series, source: 'signal', type: named ? 'bands' : 'line', label: row.comment || row.series,
    kind: named ? null : signalKind(row), unit: row.unit || '', color: LANE_COLORS[i % LANE_COLORS.length], digits: row.series === 'gps_latitude' || row.series === 'gps_longitude' ? 5 : null,
  };
}

/** The lane of a signal known only by its name (before its row is read, or when the log no longer has it). */
export const unknownSignalLane = (name, i = 0) => signalLane({ series: name, comment: name, unit: '' }, i);

// the stored series the page offers first: field, name, colour, y range
const SERIES_LANES = {
  soc_pct: { label: 'Battery %', color: '--c-soc', range: [0, 100] },
  power_kw: { label: 'Pack power', color: '--c-power' },
  battery_c: { label: 'Battery temperature', color: '--c-regen' }, // (not --warm: that is the charging power's orange)
  charge_power_kw: { label: 'Charging power', color: '--c-charge' },
};
// (the battery's two, then the two powers: as chips they stand two and two on a phone)
export const DEFAULT_FIELDS = Object.freeze(['soc_pct', 'battery_c', 'power_kw', 'charge_power_kw']);

/** The lane of a field of `/series`: seriesLane('power_kw'). */
export function seriesLane(field, i = 0, over = {}) {
  const d = SERIES_LANES[field] || {};
  return { id: `series:${field}`, field, source: 'series', type: 'line', label: d.label || field, kind: kindOf(field), unit: '', color: d.color || LANE_COLORS[i % LANE_COLORS.length], digits: null, range: d.range || null, ...over };
}

/** A phrase for a screen reader or a link title: 'Battery %, Pack power'. */
export const laneNames = (lanes) => lanes.map((l) => l.label).join(', ');

const enc = encodeURIComponent;

/**
 * The `load(from_ms, to_ms, points, signal)` of mountScrub for a car: the lanes of `getLanes()` split into stored
 * series (one request to /series) and decoded signals (one to /signals), asked together; the answers are put in
 * the timeline's shapes, keyed by lane id.
 */
export function laneLoader(ctx, base, getLanes) {
  return async (from_ms, to_ms, points, signal) => {
    const lanes = getLanes();
    const fields = [...new Set(lanes.filter((l) => l.source === 'series').map((l) => l.field))];
    const names = [...new Set(lanes.filter((l) => l.source !== 'series').map((l) => l.id))];
    const common = { from_ms: Math.round(from_ms), to_ms: Math.round(to_ms), max_points: Math.max(2, Math.min(20000, Math.round(points))) };
    const [ser, sig] = await Promise.all([
      fields.length ? ctx.api.get(`${base}/series`, { fields: fields.join(','), agg: 'mean,min,max', ...common }, { signal }) : null,
      names.length ? ctx.api.get(`${base}/signals`, { series: names.join(','), ...common }, { signal }) : null,
    ]);
    const out = {};
    if (ser) {
      for (const l of lanes) {
        if (l.source !== 'series') continue;
        const v = ser.values || {};
        out[l.id] = { t_ms: ser.t_ms || [], values: v[l.field] || [], min: v[`${l.field}.min`], max: v[`${l.field}.max`], bucket_ms: ser.bucket_ms };
      }
    }
    if (sig) {
      for (const l of lanes) {
        if (l.source === 'series') continue;
        if (sig.kinds?.[l.id] === 'named' || l.type === 'bands') {
          out[l.id] = { changes: sig.changes?.[l.id] || [], value_names: sig.value_names?.[l.id] || {}, thinned: !!sig.thinned?.[l.id], bucket_ms: sig.bucket_ms };
        } else {
          out[l.id] = { t_ms: sig.t_ms || [], values: sig.values?.[l.id] || [], min: sig.min?.[l.id], max: sig.max?.[l.id], bucket_ms: sig.bucket_ms };
        }
      }
    }
    return out;
  };
}

/** The car's data period for the timeline's bounds: [first stored value, now]. Two quick reads of the stored series. */
export async function dataBounds(ctx, base, now) {
  const fallback = [now - 14 * 86400000, now];
  try {
    const coarse = await ctx.api.get(`${base}/series`, { fields: 'soc_pct', from_ms: 0, to_ms: now, max_points: 400 });
    const i = (coarse.values?.soc_pct || []).findIndex((v) => v != null);
    if (i < 0) return fallback;
    const t0 = coarse.t_ms[i];
    const fine = await ctx.api.get(`${base}/series`, { fields: 'soc_pct', from_ms: t0, to_ms: Math.min(now, t0 + (coarse.bucket_ms || 3600000)), max_points: 400 });
    const j = (fine.values?.soc_pct || []).findIndex((v) => v != null);
    const first = j >= 0 ? fine.t_ms[j] : t0;
    return [Math.min(first, now - 3600000), now];
  } catch (e) {
    if (e?.name === 'AbortError') throw e;
    return fallback;
  }
}

/**
 * What a timeline shows first: the last 6 hours, or, for a car that sent nothing in them, the 6 hours up to a little past
 * its newest value (`newest_ms`, its Now's `at_ms`; null: not known), never an empty stretch after it.
 */
export function firstView(bounds, newest_ms = null) {
  const SIX = 6 * 3600000;
  const end = Number.isFinite(newest_ms) && bounds[1] - newest_ms > SIX ? newest_ms + SIX / 12 : bounds[1];
  return [end - SIX, end];
}

export { enc };
