// The figures behind the Battery page's Pack card (pages/battery-pack.js), with no page code in them: how a pack's
// bricks are laid out, what the average, the spread and the extremes of its voltages are, how far a brick is from
// the average on the colour scale, and whether the map is current. Every voltage is in V, a brick's number counts
// from 1 (series order), and a brick the car sent no reading for is null, never 0.

/** How long a map stays current (ms): the server's 5 minutes for a CAN reading (`CAN_READING_STALE_MS`). */
export const PACK_STALE_MS = 300000;

/*
 * The real layouts of the packs, picked by the brick count the car reports (research: pack-layouts.md). A module is
 * drawn as a column of bricks (a band of cells across it) and the modules lie side by side, left to right, as seen from
 * above with the car's front at the top; only the 110-brick pack has its modules lying across the car, stacked front to
 * rear, each brick a thin row of cells running side to side. Tesla does not publish which module is number 1 or which end
 * of a module is brick 1, so how the bricks are numbered is a per-car choice (`orient`).
 * `len` is a module's length: millimetres for the 2170 pack (1715 for an outer module, 1854 for a centre one), else the
 * bricks it holds (a brick is one slab of the same thickness). `level` is how sure the layout is, `mark` says
 * "probable" or "estimated" where it is a guess.
 */
export const LAYOUTS = {
  96: { id: 'model-3y-2170', title: 'Model 3 and Model Y 2170 pack', across: false, cells: 'round', level: 'high',
    sure: 'high for a Model 3, medium for a Model Y', mark: null, sizes: [23, 25, 25, 23], len: [1715, 1854, 1854, 1715] },
  106: { id: 'model-3-lfp', title: 'Model 3 LFP pack (prismatic cells)', across: false, cells: 'slab', level: 'high',
    sure: 'high', mark: null, sizes: [25, 28, 28, 25], len: [25, 28, 28, 25] },
  108: { id: 'model-3y-lfp-later', title: 'Model 3 and Model Y LFP pack, later version', across: false, cells: 'slab', level: 'low',
    sure: 'low, from a single report', mark: 'probable', sizes: [26, 28, 28, 26], len: [26, 28, 28, 26] },
  110: { id: 'model-sx-2021', title: 'Model S and Model X pack, 2021 on', across: true, cells: 'round', level: 'medium',
    sure: 'medium for a Model S, low for a Model X', mark: null, sizes: [22, 22, 22, 22, 22], len: [22, 22, 22, 22, 22] },
  92: { id: 'model-y-4680', title: 'Model Y 4680 pack', across: false, cells: 'round', level: 'low',
    sure: 'low', mark: 'estimated', sizes: [23, 23, 23, 23], len: [23, 23, 23, 23] },
};

/** How the bricks are numbered when nobody has said: modules 1 to N left to right (front to rear when they lie across), brick 1 at the front. */
export const DEFAULT_ORIENT = Object.freeze({ start: 'front', order: 'ltr' });

/** `o` as a valid orientation: `start` 'front' | 'rear' (which end of a module brick 1 is), `order` 'ltr' | 'rtl' (module 1 at the left, or at the right; for the pack lying across, at the front or the rear). */
export function normalizeOrient(o) {
  return { start: o?.start === 'rear' ? 'rear' : 'front', order: o?.order === 'rtl' ? 'rtl' : 'ltr' };
}

/**
 * How a pack of `count` bricks is drawn, with the bricks numbered as `orient` says. A known pack is
 * `{ kind: 'modules', id, title, count, across, cells, level, sure, mark, modules, orient }`: `modules` in the order they
 * are drawn (left to right; front to rear for the pack lying across), each `{ slot, number, n, len, bricks }` with
 * `number` the module's own number (1 to N), `n` its bricks and `bricks` their numbers in the order they are drawn
 * (from the front; so for `start: 'rear'` the highest first). The numbers run through the modules by module number,
 * each module's bricks consecutive. Any other count is `{ kind: 'sequence', n }`: no layout is published for it.
 */
export function packLayout(count, orient = DEFAULT_ORIENT) {
  const spec = LAYOUTS[count];
  if (!spec) return { kind: 'sequence', n: Math.max(0, count | 0) };
  const o = normalizeOrient(orient), last = spec.sizes.length - 1;
  const numberOf = (slot) => (o.order === 'rtl' ? last - slot : slot);
  const before = (number) => spec.sizes.reduce((sum, n, slot) => sum + (numberOf(slot) < number ? n : 0), 0);
  const modules = spec.sizes.map((n, slot) => {
    const number = numberOf(slot) + 1, from = before(number - 1) + 1;
    const run = Array.from({ length: n }, (_, i) => from + i);
    return { slot, number, n, len: spec.len[slot], bricks: o.start === 'rear' ? run.reverse() : run };
  });
  const { id, title, across, cells, level, sure, mark } = spec;
  return { kind: 'modules', id, title, count, across, cells, level, sure, mark, modules, orient: o };
}

/**
 * The bricks in the order they are drawn: module after module as `layout` (packLayout's) lays them out, each from the
 * front. For the default numbering that is 1 to N; with "Brick 1 at: Rear" or "Right to left" it is not. Any other
 * count is a plain grid in series order.
 */
export function drawnOrder(layout) {
  if (layout?.kind === 'modules') return layout.modules.flatMap((m) => m.bricks);
  return Array.from({ length: Math.max(0, layout?.n | 0) }, (_, i) => i + 1);
}

/**
 * Where a key takes the reader from brick `n`, in the order the bricks are drawn (`drawnOrder`'s), so a key goes the way
 * the map does whatever the numbering: Down and Right to the brick drawn next, Up and Left to the one drawn before,
 * Home and End to the first and the last drawn. Null when the key is not one of these, `n` is not on the map, or there is
 * no brick that way (the first has none before it).
 */
export function arrowTarget(order, n, key) {
  const i = order.indexOf(n);
  if (i < 0) return null;
  const to = { ArrowUp: i - 1, ArrowLeft: i - 1, ArrowDown: i + 1, ArrowRight: i + 1, Home: 0, End: order.length - 1 }[key];
  return to != null && to >= 0 && to < order.length ? order[to] : null;
}

/** The words of the two orientation choices for `layout` (a pack lying across has no left or right to number its modules by). */
export function orientWords(layout) {
  const across = !!layout?.across;
  return {
    start: { label: 'Brick 1 at', front: 'Front', rear: 'Rear' },
    order: { label: 'Modules numbered', ltr: across ? 'Front to rear' : 'Left to right', rtl: across ? 'Rear to front' : 'Right to left' },
  };
}

/**
 * What the Pack card's note says, in plain words: that Tesla does not publish where brick 1 is, which layout this is and
 * how sure, and that the numbers on the tiles are the car's own. `layout` is packLayout's.
 */
export function packNote(layout) {
  const own = 'The brick numbers on the tiles are always the car’s own.';
  if (layout?.kind !== 'modules') return `Layout not published for this pack (${layout?.n ?? 0} bricks): the bricks are a plain numbered grid. ${own}`;
  const o = layout.orient, w = orientWords(layout);
  const sizes = [...new Set(layout.modules.map((m) => m.n))].join(' and ');
  const how = `${layout.mark ? `${layout.mark[0].toUpperCase()}${layout.mark.slice(1)} layout` : 'Layout'}: ${layout.title}, ${layout.modules.length} modules of ${sizes} bricks. How sure: ${layout.sure}.`;
  const guess = `Tesla does not publish where brick 1 is, so the numbering here is a default you can change (now: modules numbered ${w.order[o.order].toLowerCase()}, brick 1 at the ${o.start} of each module).`;
  return `${guess} ${how} ${own}`;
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
