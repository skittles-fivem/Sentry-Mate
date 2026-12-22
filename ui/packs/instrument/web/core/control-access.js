// What the signed-in account may open of car control, for the menu (docs/car-control.md, H.1 and S.6): a page marked
// `needs` (core/pages.js) is in the sidebar and the page finder only where the account may use it on the selected car.
// GET /account/car-control says it for every car at once: the cars the account has a role on, and for each what it may
// do with the schedules. An admin has a role ('admin') on every car it sees.
//
//   inMenu(page, car, { admin })  whether a page (an entry of PAGES) is in the menu while `car` (an id, or null: none
//                                 yet) is the selected one. An admin has Controls for every car: its second tab,
//                                 Car control, is where a car is paired and set up
//   schedLevel(car)               'none' | 'view' | 'edit', as last heard
//   refreshAccess({ fresh })      asks again (an answer of the last minute will do, unless fresh); resolves whether
//                                 anything changed
//
// What was heard last is kept in this browser, so the menu is right from the first paint and no entry comes in late. It
// only decides what the menu lists: the server answers for everything behind it.

import * as api from '../shared/api.js';

const KEY = 'sentry-mate:control-access', FRESH_MS = 60_000;
const NEEDS = {
  // every car in the answer is one the account has a role on; one that nobody ever set up has no commands to show
  control: (c) => c.paired !== false,
  // (an admin finds it while the car's Schedules group is off too: the page says where to turn that on)
  schedules: (c) => c.paired !== false && (c.role === 'admin' || c.sched === 'view' || c.sched === 'edit'),
};

let cars = kept();   // car id -> { role, sched, paired }

function kept() {
  try { const v = JSON.parse(localStorage.getItem(KEY)); return v && typeof v === 'object' && !Array.isArray(v) ? v : {}; } catch { return {}; }
}

export function inMenu(page, car = null, { admin = false } = {}) {
  const fits = NEEDS[page?.needs];
  if (!fits || (admin && page.needs === 'control')) return true;
  return car == null ? Object.values(cars).some(fits) : Object.hasOwn(cars, String(car)) && fits(cars[car]);
}

export const schedLevel = (car) => (Object.hasOwn(cars, String(car)) && cars[car].sched) || 'none';

export async function refreshAccess({ fresh = false } = {}) {
  let next;
  try {
    const d = await api.get('account/car-control', null, fresh ? { fresh: true } : { maxAgeMs: FRESH_MS });
    next = Object.fromEntries((d?.cars || []).map((c) => [String(c.car), { role: c.role || null, sched: c.sched || 'none', paired: c.paired !== false }]));
  } catch (e) {
    // no answer, or one that says nothing of the account (too slow, too many requests): what was heard last stays
    if (!(e?.status >= 400 && e.status < 500) || e.status === 408 || e.status === 429) return false;
    next = {};
  }
  const was = JSON.stringify(cars), now = JSON.stringify(next);
  if (was === now) return false;
  cars = next;
  try { if (Object.keys(next).length) localStorage.setItem(KEY, now); else localStorage.removeItem(KEY); } catch { /* storage blocked: fine */ }
  return true;
}
