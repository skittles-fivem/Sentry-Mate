// Sentry Mate shared module: orientstore.js (the keys of the pack numbering this browser keeps per car).
// Canonical source: ui/shared/orientstore.js. ui/tools/sync_shared.py copies it into each pack's web/shared/;
// edit it here, never in a pack.
//
// A pack that draws the battery map (the instrument pack's pack-orient.js) keeps one choice per car in this browser,
// under `sentrymate.pack-orient.<car id>`. The key names a car, so it goes when the car does: forgetOrient(id) when the
// account may not see the car (state.js forgetCar), forgetAllOrients() when this browser signs out (api.js 401,
// offline.js clearServiceWorker), so an account never leaves the id of a car it cannot see in storage for the next one.
// A pack that holds the choice in memory too (storage off or full) listens with onOrientForgotten. Never throws.

export const ORIENT_PREFIX = 'sentrymate.pack-orient.';
/** The storage key of car `carId`'s numbering. */
export const orientKey = (carId) => `${ORIENT_PREFIX}${carId}`;

const listeners = new Set();
/** `fn(carId)` is called after a car's choice is forgotten (`fn(null)` after every car's): drop what you hold in memory. */
export function onOrientForgotten(fn) { listeners.add(fn); }
const tell = (id) => { for (const fn of listeners) { try { fn(id); } catch { /* a listener must not stop the rest */ } } };

/** Forgets car `carId`'s numbering in this browser (storage and the pack's memory). */
export function forgetOrient(carId, g = globalThis) {
  if (carId == null || carId === '') return;
  try { g.localStorage?.removeItem(orientKey(carId)); } catch { /* storage off */ }
  tell(String(carId));
}

/** Forgets every car's numbering in this browser (sign-out, or a 401). */
export function forgetAllOrients(g = globalThis) {
  try {
    const ls = g.localStorage;
    if (ls) {
      const keys = typeof ls.key === 'function' && typeof ls.length === 'number'
        ? Array.from({ length: ls.length }, (_, i) => ls.key(i)) : Object.keys(ls);
      for (const k of keys) if (typeof k === 'string' && k.startsWith(ORIENT_PREFIX)) ls.removeItem(k);
    }
  } catch { /* storage off */ }
  tell(null);
}
