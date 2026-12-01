// How one car's bricks are numbered on the maps (the Battery page's Pack card, the Overview's Vehicle view): which end of
// a module is brick 1 and which module is number 1. Tesla does not publish either, so each car keeps its own choice in
// this browser only (localStorage, keyed by the car's id): nothing is sent to the server and nothing is kept of any
// other car. Storage may be off or full (a private window): then the default is used and a choice lasts until the page
// is left (a choice that storage could not keep is held in memory and wins over an older one it still has). A car the
// account loses and a sign-out forget the choice (shared/orientstore.js: forgetOrient, forgetAllOrients), so the id of
// a car this account cannot see is not left in the browser.

import { DEFAULT_ORIENT, normalizeOrient } from './battery-pack-math.js';
import { orientKey as key, forgetOrient, onOrientForgotten } from '../shared/orientstore.js';

export { forgetOrient };
const memory = new Map(); // the choices storage could not keep (off or full), for this page's life
onOrientForgotten((id) => { if (id == null) memory.clear(); else memory.delete(id); });

/** The orientation chosen for car `carId` in this browser (`{ start, order }` as normalizeOrient has it), or the default. */
export function loadOrient(carId) {
  if (carId == null) return { ...DEFAULT_ORIENT };
  // held only when storage could not keep the choice, so it is the newer one
  if (memory.has(String(carId))) return { ...memory.get(String(carId)) };
  try {
    const raw = globalThis.localStorage?.getItem(key(carId));
    if (raw != null) return normalizeOrient(JSON.parse(raw));
  } catch { /* storage off or not JSON: the default */ }
  return { ...DEFAULT_ORIENT };
}

/** Keep `orient` for car `carId` in this browser; returns what was kept, normalised. */
export function saveOrient(carId, orient) {
  const o = normalizeOrient(orient);
  try {
    const ls = globalThis.localStorage;
    if (!ls) throw new Error('no storage');
    if (o.start === DEFAULT_ORIENT.start && o.order === DEFAULT_ORIENT.order) ls.removeItem(key(carId));
    else ls.setItem(key(carId), JSON.stringify(o));
    memory.delete(String(carId)); // stored: storage is the truth again
  } catch {
    memory.set(String(carId), o); // storage off or full: kept for this page's life, and loadOrient prefers it
  }
  return o;
}
