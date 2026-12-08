// Imported rows moved to another car, and the rows that wait for one (docs/ui-api.md, Import: "Moves and rows that
// need a car"), in words every pack shows the same:
//
//   moveSummary(job, carName, num)   "1,840 rows moved to Maple; 620 rows need a car" (or '' when nothing moved)
//   waiting(holds)                   the lots still to give a car (waiting, or left aside)
//   holdWhy(h)                       why a lot waits, in a sentence
//   HOLD_ACTIONS                     the choices besides a car: [value, label]
//   holdSaid(out, carName, num)      what a POST /import-holds/{hold} did, for a flash
//   holdGroups(holds)                the lots still to give a car, grouped by import, name and suggested car
//   holdRuns(groups, backKm)         those groups as lines: lots moved off one car day after day folded in one run
//   lotsOf(line)                     a line's lots as one string: what a choice made on the line is kept under
//   stillPicked(lines, picks)        the cars picked for lines whose lots are still the same, and no other
//   stillOpen(lines, open)           the lines still open: those whose lots are all among those of a line opened
//   suggestedByCar(holds, visible)   the waiting lots with a suggested car, by car (for "Apply every suggestion")
//   lotTotals(lots)                  some lots' rows, drives, charges, dates and odometer, added up
//   chunks(list, size)             a list in parts of at most 1,000 (one bulk request each)
//   groupSaid(out, carName, num)     what a POST /import-holds (many lots at once) did, for a flash

const plain = (n) => String(n ?? 0);

/** The short summary of what an import's rows did after the matching: moved to which car, and how many wait. */
export function moveSummary(job, carName = (c) => c, num = plain) {
  const moves = Array.isArray(job?.moves) ? job.moves : [];
  const holds = Array.isArray(job?.needs_car) ? job.needs_car : [];
  const to = new Map();
  for (const m of moves) {
    if (!m || !m.to_car) continue;
    const name = m.to_name || carName(m.to_car);
    to.set(name, (to.get(name) || 0) + (m.rows || 0));
  }
  const parts = [...to].map(([name, rows]) => `${num(rows)} rows moved to ${name}`);
  const wait = holds.filter((h) => h && h.status !== 'assigned');
  const waitRows = wait.filter((h) => h.status === 'waiting').reduce((a, h) => a + (h.rows || 0), 0);
  const asideRows = wait.filter((h) => h.status === 'ignored').reduce((a, h) => a + (h.rows || 0), 0);
  if (waitRows) parts.push(`${num(waitRows)} rows need a car`);
  if (asideRows) parts.push(`${num(asideRows)} rows left aside`);
  return parts.join('; ');
}

/** The lots that still have no car (waiting first, then those left aside), oldest first. */
export function waiting(holds) {
  const list = (Array.isArray(holds) ? holds : []).filter((h) => h && h.status !== 'assigned');
  return list.sort((a, b) => (a.status === b.status ? 0 : a.status === 'waiting' ? -1 : 1));
}

/** Why a lot waits for a car. */
export function holdWhy(h) {
  if (h?.why === 'odometer') return 'Their odometer reads above the car\'s own later drives, so they can\'t be that car\'s.';
  return 'They came without a VIN and their odometer or time does not carry on from any car in the file.';
}

/** `n rows`, `1 drive`, `2 charges`: a count with its word. */
export function counted(n, one, num = plain) {
  return `${num(n)} ${n === 1 ? one : `${one}s`}`;
}

export const HOLD_ACTIONS = Object.freeze([['new', 'A new car'], ['ignore', 'Leave aside (kept)'], ['wait', 'Keep waiting']]);

/** What giving a lot a car (or not) did, in one sentence. */
export function holdSaid(out, carName = (c) => c, num = plain) {
  const m = out?.move;
  if (m) return `${num(m.rows)} rows moved to ${m.to_name || carName(m.to_car)}; it is being rebuilt.`;
  if (out?.hold?.status === 'ignored') return 'Left aside. The rows are kept and can still be given a car.';
  return 'The rows wait for a car again.';
}

/**
 * The lots still without a car, grouped by the import they came from, their name and the car their odometer fits
 * (`suggest`, the server's): one group per likely car of one file, so a whole group is given its car at once.
 * A lot of no import (rows moved off a car) is a group of its own. Each group: { key, import, name, suggest ({ car, why } or null), lots (oldest first), rows, drives, charges,
 * first_ms, last_ms, odometer_km ([lowest, highest] or null), waiting, ignored }; the groups oldest first.
 */
export function holdGroups(holds) {
  const by = new Map();
  for (const h of waiting(holds)) {
    // a lot of no import (rows moved off a car) stands alone: two such lots may be two cars' rows
    const key = h.import ? `${h.import}|${h.name ?? ''}|${h.suggest?.car ?? ''}` : `|lot:${h.hold}`;
    if (!by.has(key)) by.set(key, { key, import: h.import ?? null, name: h.name ?? null, suggest: h.suggest || null, from_car: h.from_car ?? null, why: h.why ?? null, lots: [] });
    by.get(key).lots.push(h);
  }
  return [...by.values()].map(totals).sort((a, b) => (a.first_ms ?? 0) - (b.first_ms ?? 0));
}

const min = (a, b) => (a == null ? b : b == null ? a : Math.min(a, b));
const max = (a, b) => (a == null ? b : b == null ? a : Math.max(a, b));

/** A group's lots in time order with their totals. */
function totals(g) {
  g.lots.sort((a, b) => (a.first_ms ?? 0) - (b.first_ms ?? 0));
  let rows = 0, drives = 0, charges = 0, first = null, last = null, lo = null, hi = null, waits = 0;
  for (const h of g.lots) {
    rows += h.rows || 0; drives += h.drives || 0; charges += h.charges || 0;
    first = min(first, h.first_ms); last = max(last, h.last_ms);
    if (Array.isArray(h.odometer_km)) { lo = min(lo, h.odometer_km[0]); hi = max(hi, h.odometer_km[1]); }
    if (h.status === 'waiting') waits++;
  }
  return { ...g, rows, drives, charges, first_ms: first, last_ms: last, odometer_km: lo == null ? null : [lo, hi], waiting: waits, ignored: g.lots.length - waits };
}

/** How far an odometer may read back between two stretches of one car (the server's `ODO_BACK_KM`). */
export const ODO_BACK_KM = 1;

/**
 * The groups of holdGroups as lines to show: lots of no import (rows moved off a car, one group each) that follow
 * each other are folded into one line, a run, when they came off the same car for the same reason, each starts no
 * earlier than the one before ends, and its odometer reads no lower than the one before's highest (give or take
 * `backKm`; a lot with no odometer says nothing against it). Only the display is folded: each lot is still held,
 * weighed and checked alone by the server, and a run's lots can still be given cars one by one.
 * A run: { key ('run:' + from_car|why|its first lot's hold), run: true, import: null, name: null, from_car, why, suggest (the one car
 * every lot of it fits, else null), lots, rows, ... as a group }. A group that folds with no other stays as it is;
 * groups of an import are never folded. The lines oldest first.
 */
export function holdRuns(groups, backKm = ODO_BACK_KM) {
  const lines = [];
  const open = new Map(); // from_car|why → the run that a next lot may carry on
  for (const g of Array.isArray(groups) ? groups : []) {
    if (g.import || !g.from_car) { lines.push(g); continue; }
    const k = `${g.from_car}|${g.why ?? ''}`;
    const r = open.get(k);
    const lo = Array.isArray(g.odometer_km) ? g.odometer_km[0] : null;
    if (r && g.first_ms != null && r.last_ms != null && g.first_ms >= r.last_ms && (lo == null || r.hi == null || lo >= r.hi - backKm)) {
      r.parts.push(g);
      r.last_ms = g.last_ms;
      if (Array.isArray(g.odometer_km)) r.hi = max(r.hi, g.odometer_km[1]);
      continue;
    }
    // its key: the car and reason, and its first lot (never its place among the runs, which moves when a run before
    // it goes). What is chosen on a line is kept by its lots (lotsOf), not by its key: a run whose first lot is
    // given a car alone stays open under its new key
    const run = { key: `run:${k}|${g.lots[0]?.hold ?? ''}`, parts: [g], last_ms: g.last_ms, hi: Array.isArray(g.odometer_km) ? g.odometer_km[1] : null };
    open.set(k, run);
    lines.push(run);
  }
  return lines.map((x) => {
    if (!x.parts) return x;
    if (x.parts.length === 1) return x.parts[0];
    const g = x.parts[0];
    const lots = x.parts.flatMap((p) => p.lots);
    const cars = new Set(lots.map((h) => h.suggest?.car ?? null));
    const one = cars.size === 1 && !cars.has(null) ? lots[0].suggest : null;
    return totals({ key: x.key, run: true, import: null, name: null, suggest: one || null, from_car: g.from_car, why: g.why, lots });
  }).sort((a, b) => (a.first_ms ?? 0) - (b.first_ms ?? 0));
}

/**
 * A line's lots as one string, their hold ids sorted: what a choice made on the line (a car picked, the line opened)
 * is kept under, so that it never goes to other lots when the lines change.
 */
export function lotsOf(g) {
  return JSON.stringify((Array.isArray(g?.lots) ? g.lots : []).map((x) => String(x?.hold)).sort());
}

/**
 * The cars picked for lines (`picks`: lotsOf(line) → the pick), kept only for a line whose lots are still exactly
 * those it was picked for: a line that lost or gained a lot, or another line in its place, starts again from the
 * server's suggestion. Gives a new Map.
 */
export function stillPicked(lines, picks) {
  const now = new Set((Array.isArray(lines) ? lines : []).map(lotsOf));
  return new Map([...(picks || [])].filter(([k]) => now.has(k)));
}

/**
 * The lines still open (`open`: lotsOf of each line opened): a line whose lots are all among those of one line
 * opened (a run one lot of which was given a car since, say), never a line with a lot no opened line had. Gives a
 * new Set: lotsOf of those lines as they are now.
 */
export function stillOpen(lines, open) {
  const was = [...(open || [])].map((k) => new Set(JSON.parse(k)));
  const out = new Set();
  for (const g of Array.isArray(lines) ? lines : []) {
    const k = lotsOf(g);
    const ids = JSON.parse(k);
    if (ids.length && was.some((w) => ids.every((id) => w.has(id)))) out.add(k);
  }
  return out;
}

/**
 * The lots that still wait (not those left aside) with a car suggested that `visible` lets through, by car:
 * [{ car, lots, rows, drives, charges, first_ms, last_ms, odometer_km, waiting, ignored }], the cars in the order
 * their first lot comes.
 */
export function suggestedByCar(holds, visible = () => true) {
  const by = new Map();
  for (const h of waiting(holds)) {
    const car = h.status === 'waiting' ? h.suggest?.car : null;
    if (!car || !visible(car)) continue;
    if (!by.has(car)) by.set(car, { car, lots: [] });
    by.get(car).lots.push(h);
  }
  return [...by.values()].map(totals).sort((a, b) => (a.first_ms ?? 0) - (b.first_ms ?? 0));
}

/** The totals of some lots, as a group has them: { lots, rows, drives, charges, first_ms, last_ms, odometer_km, waiting, ignored }. */
export function lotTotals(lots) {
  return totals({ lots: [...(Array.isArray(lots) ? lots : [])] });
}

/** A list cut in parts of at most `size` (a bulk request takes at most 1,000 lots). */
export function chunks(list, size = 1000) {
  const out = [];
  for (let i = 0; i < list.length; i += size) out.push(list.slice(i, i + size));
  return out;
}

/** What giving many lots a car at once (or not) did, in one sentence. */
export function groupSaid(out, carName = (c) => c, num = plain) {
  const n = out?.count ?? out?.holds?.length ?? 0;
  const lots = `${num(n)} ${n === 1 ? 'lot' : 'lots'}`;
  const m = out?.move;
  if (m) return `${num(m.rows)} rows in ${lots} moved to ${m.to_name || carName(m.to_car)}; it is being rebuilt.`;
  if (out?.holds?.[0]?.status === 'ignored') return `Left aside ${lots}. The rows are kept and can still be given a car.`;
  return `${lots[0].toUpperCase()}${lots.slice(1)} ${n === 1 ? 'waits' : 'wait'} for a car again.`;
}
