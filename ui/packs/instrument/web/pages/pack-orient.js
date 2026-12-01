// How one car's bricks are numbered on the maps (the Battery page's Pack card, the Overview's Vehicle view): which end of
// a module is brick 1 and which module is number 1. Tesla does not publish either, so each car keeps its own choice in
// this browser only (localStorage, keyed by the car's id): nothing is sent to the server and nothing is kept of any
// other car. Storage may be off or full (a private window): then the default is used and a choice lasts until the page
// is left.

import { DEFAULT_ORIENT, normalizeOrient } from './battery-pack-math.js';

const key = (carId) => `sentrymate.pack-orient.${carId}`;
const memory = new Map(); // the choice of this page's life, for when storage is off

/** The orientation chosen for car `carId` in this browser (`{ start, order }` as normalizeOrient has it), or the default. */
export function loadOrient(carId) {
  if (carId == null) return { ...DEFAULT_ORIENT };
  try {
    const raw = globalThis.localStorage?.getItem(key(carId));
    if (raw != null) return normalizeOrient(JSON.parse(raw));
  } catch { /* storage off or not JSON: the default */ }
  return memory.has(String(carId)) ? { ...memory.get(String(carId)) } : { ...DEFAULT_ORIENT };
}

/** Keep `orient` for car `carId` in this browser; returns what was kept, normalised. */
export function saveOrient(carId, orient) {
  const o = normalizeOrient(orient);
  memory.set(String(carId), o);
  try {
    if (o.start === DEFAULT_ORIENT.start && o.order === DEFAULT_ORIENT.order) globalThis.localStorage?.removeItem(key(carId));
    else globalThis.localStorage?.setItem(key(carId), JSON.stringify(o));
  } catch { /* storage off: kept for this page's life only */ }
  return o;
}
