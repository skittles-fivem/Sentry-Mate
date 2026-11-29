// The arithmetic of the scrollable timeline (core/scrub.js): pure functions, no DOM, so node can test them.
//
// - the view: [from, to] in ms. clampView, zoomAt, panBy and pinchView keep it inside the limits
//   { bounds: [min, max], minSpan, maxSpan } (the span is never under 5 minutes or over maxSpan, and the view
//   never leaves the bounds); zooming keeps the time under the pointer where it is.
// - ticks: whole minutes, hours or local days in the car's zone, with their labels.
// - niceRange: a y range and its ticks on round numbers.
// - reduceSeries: buckets -> what one pixel column shows, keeping each column's minimum and maximum, so a
//   spike of one bucket survives any zoom.
// - bandSegments, valueAt, sampleAt: a named signal's segments between its change points, and what a signal
//   was at a time.

import { zoneOffset, dayKey, dayStart, addDays, daysBetween, formatTime, formatDate } from '../shared/time.js';

export const MINUTE = 60000;
export const HOUR = 3600000;
export const DAY = 86400000;
export const MIN_SPAN = 5 * MINUTE;
export const DEFAULT_MAX_SPAN = 14 * DAY;

const clamp = (v, lo, hi) => Math.min(hi, Math.max(lo, v));

/** The limits with their defaults: { bounds: [min, max] | null, minSpan, maxSpan }. */
export function limitsOf({ bounds = null, minSpan = MIN_SPAN, maxSpan = DEFAULT_MAX_SPAN } = {}) {
  const b = bounds && Number.isFinite(bounds[0]) && Number.isFinite(bounds[1]) && bounds[1] > bounds[0] ? [bounds[0], bounds[1]] : null;
  const min = Math.max(1, minSpan);
  // bounds shorter than the shortest view still give a view of that length
  const max = Math.max(min, Math.min(maxSpan, b ? b[1] - b[0] : Infinity));
  return { bounds: b, minSpan: min, maxSpan: max };
}

/** The view with its span inside the limits (around its centre) and itself inside the bounds. */
export function clampView(view, limits) {
  const l = limitsOf(limits);
  let [a, b] = view;
  if (!Number.isFinite(a) || !Number.isFinite(b)) {
    const end = l.bounds ? l.bounds[1] : Date.now();
    a = end - Math.min(l.maxSpan, 6 * HOUR); b = end;
  }
  if (b < a) [a, b] = [b, a];
  const span = clamp(b - a, l.minSpan, l.maxSpan);
  if (span !== b - a) { const c = (a + b) / 2; a = c - span / 2; }
  b = a + span;
  if (l.bounds) {
    if (b > l.bounds[1]) { b = l.bounds[1]; a = b - span; }
    if (a < l.bounds[0]) { a = l.bounds[0]; b = a + span; }
  }
  return [a, b];
}

/** Zoom by factor (under 1 zooms in) around anchorMs: the time at the anchor keeps its place on the screen. */
export function zoomAt(view, factor, anchorMs, limits) {
  const l = limitsOf(limits);
  const [a, b] = view;
  const span = b - a;
  const next = clamp(span * (Number.isFinite(factor) && factor > 0 ? factor : 1), l.minSpan, l.maxSpan);
  const k = next / span;
  const anchor = Number.isFinite(anchorMs) ? anchorMs : (a + b) / 2;
  const na = anchor - (anchor - a) * k;
  return clampView([na, na + next], l);
}

/** Move the view by deltaMs (positive is later), stopping at the bounds. */
export function panBy(view, deltaMs, limits) {
  return clampView([view[0] + deltaMs, view[1] + deltaMs], limits);
}

/** The view with its span set to spanMs around its centre. */
export function withSpan(view, spanMs, limits) {
  const c = (view[0] + view[1]) / 2;
  return clampView([c - spanMs / 2, c + spanMs / 2], limits);
}

/**
 * A two-finger gesture: view0 is the view when it began, start the two x positions (px) then, now the two
 * positions now, width the plot's width (px). The time under the middle of the fingers stays under it, and the
 * span follows how far apart they are. Fingers closer than 8 px count as one (a plain pan).
 */
export function pinchView(view0, start, now, width, limits) {
  const l = limitsOf(limits);
  const span0 = view0[1] - view0[0];
  const d0 = Math.abs(start[1] - start[0]), d1 = Math.abs(now[1] - now[0]);
  const m0 = (start[0] + start[1]) / 2, m1 = (now[0] + now[1]) / 2;
  const scale = d0 >= 8 && d1 >= 8 ? d0 / d1 : 1;
  const span = clamp(span0 * scale, l.minSpan, l.maxSpan);
  const t = view0[0] + (m0 / width) * span0;
  const a = t - (m1 / width) * span;
  return clampView([a, a + span], l);
}

/* ------------------------------------------------------------------ ticks */

const SUB_DAY = [MINUTE, 5 * MINUTE, 10 * MINUTE, 15 * MINUTE, 30 * MINUTE, HOUR, 2 * HOUR, 3 * HOUR, 6 * HOUR, 12 * HOUR];
const DAY_STEPS = [1, 2, 3, 7, 14, 28];

/** The step (ms) between ticks for a span and the most ticks that fit. */
export function tickStep(spanMs, maxTicks) {
  const n = Math.max(2, Math.floor(maxTicks));
  for (const s of SUB_DAY) if (spanMs / s < n) return s;
  for (const d of DAY_STEPS) if (spanMs / (d * DAY) < n) return d * DAY;
  return DAY_STEPS[DAY_STEPS.length - 1] * DAY;
}

/**
 * Ticks inside [from, to] on whole minutes or hours of the zone's clock (or its midnights for day steps):
 * [{ t, label, major }]. Times within a day; at a midnight the date, and dates throughout for steps of days.
 */
export function ticks(from, to, tz, maxTicks) {
  const span = to - from;
  if (!(span > 0)) return [];
  const step = tickStep(span, maxTicks);
  const out = [];
  if (step >= DAY) {
    const n = Math.round(step / DAY);
    let key = dayKey(from, tz);
    if (dayStart(key, tz) < from) key = addDays(key, 1);
    // days since a Monday, so 7-day steps start on Mondays
    const idx = (k) => daysBetween('1970-01-05', k);
    while (idx(key) % n !== 0) key = addDays(key, 1);
    for (let guard = 0; guard < 400; guard++) {
      const t = dayStart(key, tz);
      if (t > to) break;
      out.push({ t, label: formatDate(t, tz, { weekday: false, year: false }), major: true });
      key = addDays(key, n);
    }
    return out;
  }
  const off0 = zoneOffset(from, tz);
  for (let k = Math.ceil((from + off0) / step), guard = 0; guard < 400; k++, guard++) {
    const local = k * step;
    const t = local - zoneOffset(local - off0, tz);
    if (t > to) break;
    if (t < from) continue;
    const midnight = ((local % DAY) + DAY) % DAY === 0;
    out.push({ t, label: midnight && span > 6 * HOUR ? formatDate(t, tz, { weekday: false, year: false }) : formatTime(t, tz), major: midnight });
  }
  return out;
}

/* ------------------------------------------------------------------ y ranges */

const cleanNum = (v) => Number(v.toPrecision(12));

/**
 * A y range on round numbers: { lo, hi, ticks } holding [lo, hi] with at most maxTicks ticks. A flat line gets
 * a range around its value.
 */
export function niceRange(lo, hi, maxTicks = 4) {
  if (!Number.isFinite(lo) || !Number.isFinite(hi)) return null;
  if (hi < lo) [lo, hi] = [hi, lo];
  if (hi - lo < 1e-9) { const pad = Math.max(Math.abs(lo) * 0.05, 1); lo -= pad; hi += pad; }
  const raw = (hi - lo) / Math.max(1, Math.floor(maxTicks) - 1);
  const mag = 10 ** Math.floor(Math.log10(raw));
  const norm = raw / mag;
  const step = (norm <= 1 ? 1 : norm <= 2 ? 2 : norm <= 5 ? 5 : 10) * mag;
  const nlo = cleanNum(Math.floor(lo / step + 1e-9) * step), nhi = cleanNum(Math.ceil(hi / step - 1e-9) * step);
  const out = [];
  for (let i = 0; i < 50; i++) {
    const v = cleanNum(nlo + i * step);
    if (v > nhi + step * 1e-6) break;
    out.push(v);
  }
  return { lo: nlo, hi: nhi, ticks: out, step };
}

/* ------------------------------------------------------------------ number series */

/** A series' bucket length: its own bucket_ms, else the distance of its first two times. */
export const bucketOf = (d) => (d && d.bucket_ms > 0 ? d.bucket_ms : d && d.t_ms && d.t_ms.length > 1 ? d.t_ms[1] - d.t_ms[0] : 0);

/**
 * What a number series shows in [from, to] across width px: { x, mean, min, max } of equal length, x in px
 * from the left of the view. A bucket at least one pixel wide is one entry; thinner buckets are merged into the
 * pixel column they fall in (mean of the means, lowest min, highest max), so a spike of a single bucket stays in
 * its column's range. Empty buckets and empty columns between data are null entries (the line breaks there).
 */
export function reduceSeries(data, from, to, width) {
  const out = { x: [], mean: [], min: [], max: [] };
  if (!data || !data.t_ms || !data.t_ms.length || !(to > from) || !(width > 0)) return out;
  const bucket = bucketOf(data) || 1000;
  const pxPerMs = width / (to - from);
  const t = data.t_ms, mean = data.values || [], lo = data.min || mean, hi = data.max || mean;
  // first bucket that ends after the view starts: times are equally spaced
  let i0 = Math.max(0, Math.floor((from - t[0]) / bucket) - 1);
  while (i0 > 0 && t[i0] + bucket > from) i0--;
  const put = (x, m, a, b) => { out.x.push(x); out.mean.push(m); out.min.push(a); out.max.push(b); };
  if (bucket * pxPerMs >= 1) {
    for (let i = i0; i < t.length; i++) {
      if (t[i] > to) break;
      if (t[i] + bucket < from) continue;
      const x = (t[i] + bucket / 2 - from) * pxPerMs;
      if (mean[i] == null) { put(x, null, null, null); continue; }
      put(x, mean[i], lo[i] ?? mean[i], hi[i] ?? mean[i]);
    }
    return out;
  }
  let col = null, sum = 0, n = 0, mn = Infinity, mx = -Infinity, lastCol = null;
  const flush = () => {
    if (col == null) return;
    if (lastCol != null && col - lastCol > 1) put(lastCol + 1.5, null, null, null);
    put(col + 0.5, sum / n, mn, mx);
    lastCol = col; col = null; sum = 0; n = 0; mn = Infinity; mx = -Infinity;
  };
  for (let i = i0; i < t.length; i++) {
    if (t[i] > to) break;
    if (t[i] + bucket < from) continue;
    if (mean[i] == null) continue;
    const c = Math.floor((t[i] + bucket / 2 - from) * pxPerMs);
    if (c !== col) { flush(); col = c; }
    sum += mean[i]; n++;
    mn = Math.min(mn, lo[i] ?? mean[i]);
    mx = Math.max(mx, hi[i] ?? mean[i]);
  }
  flush();
  return out;
}

/** The bucket of a number series holding t: { mean, min, max, t0, t1 }, or null (no bucket, or it holds nothing). */
export function sampleAt(data, t) {
  if (!data || !data.t_ms || !data.t_ms.length) return null;
  const bucket = bucketOf(data) || 1000;
  const i = Math.floor((t - data.t_ms[0]) / bucket);
  if (i < 0 || i >= data.t_ms.length) return null;
  const m = data.values?.[i];
  if (m == null) return null;
  return { mean: m, min: data.min?.[i] ?? m, max: data.max?.[i] ?? m, t0: data.t_ms[i], t1: data.t_ms[i] + bucket };
}

/* ------------------------------------------------------------------ named signals */

/**
 * The segments of a named signal in [from, to]: [{ a, b, value, name }] between its change points, clipped to the
 * view. A change with value null starts a gap, which is not a segment (nothing is drawn there). The last change
 * lasts until endMs (default: the end of the view).
 */
export function bandSegments(changes, from, to, endMs = null) {
  const out = [];
  if (!changes || !changes.length) return out;
  for (let i = 0; i < changes.length; i++) {
    const c = changes[i];
    if (c.value == null) continue;
    const a = c.t_ms;
    const b = i + 1 < changes.length ? changes[i + 1].t_ms : (endMs ?? to);
    if (b <= from || a >= to || b <= a) continue;
    out.push({ a: Math.max(a, from), b: Math.min(b, to), value: c.value, name: c.name ?? null });
  }
  return out;
}

/** The change in force at t: { t_ms, value, name }, or null (before the first, or in a gap). */
export function valueAt(changes, t, endMs = Infinity) {
  if (!changes || !changes.length) return null;
  let lo = 0, hi = changes.length - 1, at = -1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if (changes[mid].t_ms <= t) { at = mid; lo = mid + 1; } else hi = mid - 1;
  }
  if (at < 0) return null;
  const c = changes[at];
  if (c.value == null) return null;
  if (at === changes.length - 1 && t >= endMs) return null;
  return c;
}

/** A stable palette slot (0 to count - 1) for a raw value: 0 is always slot count - 1 (the quiet colour). */
export function paletteIndex(raw, count = 8) {
  const n = Math.abs(Math.round(Number(raw))) || 0;
  return n === 0 ? count - 1 : (n - 1) % (count - 1);
}
