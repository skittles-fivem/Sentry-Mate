// The figures behind the Battery page's Pack card (pages/battery-pack.js), with no page code in them: how a pack's
// bricks are laid out, what the average, the spread and the extremes of its voltages are, how far a brick is from
// the average on the colour scale, and whether the map is current. Every voltage is in V, a brick's number counts
// from 1 (series order), and a brick the car sent no reading for is null, never 0.

/** How long a map stays current (ms): the server's 5 minutes for a CAN reading (`CAN_READING_STALE_MS`). */
export const PACK_STALE_MS = 300000;

/** The modules of a pack of 96 bricks as the Model 3/Y long range has them: 25, 23, 25 and 23 bricks in series. */
export const MODULES_96 = [25, 23, 25, 23];

/**
 * How a pack of `count` bricks is drawn: 96 bricks in four modules of 25, 23, 25 and 23 (bricks 1-25, 26-48, 49-73,
 * 74-96), anything else (an LFP pack has more) as one plain numbered sequence, since no layout of it is known.
 */
export function packLayout(count) {
  if (count === 96) {
    let n = 0;
    const strips = MODULES_96.map((len) => Array.from({ length: len }, () => ++n));
    return { kind: 'strips', strips };
  }
  return { kind: 'sequence', n: Math.max(0, count | 0) };
}

const reading = (x) => typeof x === 'number' && Number.isFinite(x) && x > 0;

/**
 * The figures of the pack's voltages `v` (V per brick, brick 1 first, null for no reading): the average, the lowest
 * and highest brick (`{ n, v }`; on a tie the lowest number), the spread in mV (highest minus lowest, null with fewer
 * than two readings) and how many bricks have a reading.
 */
export function brickStats(v) {
  let sum = 0, readings = 0, lo = null, hi = null;
  (v || []).forEach((x, i) => {
    if (!reading(x)) return;
    sum += x;
    readings += 1;
    if (!lo || x < lo.v) lo = { n: i + 1, v: x };
    if (!hi || x > hi.v) hi = { n: i + 1, v: x };
  });
  const avg = readings ? sum / readings : null;
  return { avg, lo, hi, readings, spreadMv: readings >= 2 ? (hi.v - lo.v) * 1000 : null };
}

/** The mV from the average that is the end of the colour scale: the largest deviation rounded up to 5 mV, at least 10. */
export function scaleOf(stats) {
  if (!stats || stats.avg == null) return 10;
  const dev = Math.max(stats.avg - stats.lo.v, stats.hi.v - stats.avg) * 1000;
  return Math.max(10, Math.ceil(dev / 5 - 1e-9) * 5);
}

/**
 * A brick `dMv` mV from the average on a scale ending at `scaleMv`: `{ side: 'lo' | 'hi' | null, k }` with k from 0
 * to 1. Under 1 mV from the average is neutral (side null): it is the same as the average.
 */
export function toneOf(dMv, scaleMv) {
  if (!Number.isFinite(dMv) || Math.abs(dMv) < 1) return { side: null, k: 0 };
  return { side: dMv < 0 ? 'lo' : 'hi', k: Math.min(1, Math.abs(dMv) / (scaleMv > 0 ? scaleMv : 10)) };
}

/**
 * What each brick of the pack `b` (the Now's `bricks`: `{ count, v }`) is drawn as, for every view of the pack (the
 * Battery page's Pack card, the Overview's Vehicle view): `{ stats, scale, tiles }` with `stats` as brickStats, `scale`
 * as scaleOf and one tile per brick, brick 1 first: `{ n, x, dMv, side, k, min, max, empty }`. `x` is the voltage (null
 * for no reading: `empty`), `dMv` its distance from the average in mV, `side` and `k` its colour as toneOf gives it
 * (`side` null, `k` null for a brick at the average), `min` and `max` the lowest and the highest brick (only when the
 * pack has a spread: a pack whose bricks all read the same has none).
 */
export function brickTones(b) {
  const v = b?.v || [];
  const count = Number.isInteger(b?.count) && b.count >= 0 ? b.count : v.length;
  const stats = brickStats(v), scale = scaleOf(stats);
  const spread = stats.readings > 1 && stats.hi.v > stats.lo.v;
  const tiles = Array.from({ length: count }, (_, i) => {
    const n = i + 1, x = v[i];
    if (!reading(x)) return { n, x: null, dMv: null, side: null, k: null, min: false, max: false, empty: true };
    const dMv = (x - stats.avg) * 1000, tone = toneOf(dMv, scale);
    return { n, x, dMv, side: tone.side, k: tone.side ? tone.k : null, min: spread && stats.lo.n === n, max: spread && stats.hi.n === n, empty: false };
  });
  return { stats, scale, tiles };
}

/**
 * Whether the map shows the car as it is: not when the Now is marked stale, the car is asleep (what it sent when it
 * fell asleep is the last it knows), or the bricks were last sent more than 5 minutes before `nowMs`. `now` is the
 * parts of the car's Now the card holds: `{ state, stale, bricks }`.
 */
export function packFresh(now, nowMs) {
  const b = now?.bricks;
  if (!b || b.at_ms == null) return false;
  return !(now.stale === true || now.state === 'asleep' || nowMs - b.at_ms > PACK_STALE_MS);
}

/** The signed difference in whole mV as the card says it: "+1 mV", "−3 mV" (a true minus sign), "0 mV". */
export function mvText(dMv) {
  const r = Math.round(dMv);
  return `${r > 0 ? '+' : r < 0 ? '−' : ''}${Math.abs(r)} mV`;
}
