// Sentry Mate shared module: state.js (page, car and period, carried in the URL).
// Canonical source: ui/shared/state.js. ui/tools/sync_shared.py copies it into each pack's web/shared/;
// edit it here, never in a pack.
//
// The car is in the path (/cars/{car}/drives), the period in the query (?preset=7d or ?from=<ms>&to=<ms>).
// parseUrl() and buildUrl() turn one into the other for every page id. The current state sits in a small
// store (subscribe() to hear changes). The period also stays with the browser tab (sessionStorage), so a
// menu link without one keeps it. The car overview is the exception (OWN_PERIOD_PAGES): it shows the car
// live, so it opens on its own default unless its own address names a period; links to it carry none and a
// period chosen on it stays out of the tab's memory. The car a page shows when its URL names none is the person's own
// (`main_car`, else `last_car` in /me/preferences, kept with the account so every device agrees; see
// preferredCar()); localStorage keeps a copy only for a fast first paint. Storage is a convenience only:
// everything works without it. navigate() changes the URL and removes data-ready.

import { normalizePeriod, PRESETS } from './time.js';
import { unready } from './dom.js';
import * as api from './api.js';
import { forgetOrient } from './orientstore.js';

/** Page id -> routes, the most specific first. ':car', ':drive' and ':charge' are path parameters. */
export const ROUTES = Object.freeze([
  ['fleet', '/'],
  ['car', '/cars/:car'],
  ['thermal', '/cars/:car/thermal'],
  ['controls', '/cars/:car/controls'],
  ['timeline', '/cars/:car/timeline'],
  ['schedules', '/cars/:car/schedules'],
  ['signals-chart', '/cars/:car/signals-chart'],
  ['pi-logs', '/cars/:car/logs/sentry-usb'],
  ['logs', '/cars/:car/logs'],
  ['drives', '/cars/:car/drives'],
  ['drive', '/cars/:car/drives/:drive'],
  ['trip', '/cars/:car/trip'],
  ['logbook', '/cars/:car/logbook'],
  ['charges', '/cars/:car/charges'],
  ['charges', '/charges'],
  ['charge', '/cars/:car/charges/:charge'],
  ['battery', '/cars/:car/battery'],
  ['efficiency', '/cars/:car/efficiency'],
  ['statistics', '/cars/:car/statistics'],
  ['statistics', '/statistics'],
  ['travel', '/travel'],
  ['wall-connector-report', '/reports/wall-connector'],
  ['software', '/cars/:car/software'],
  ['places', '/places'],
  ['settings-cars', '/settings/cars/:car'],
  ['settings-app-log', '/settings/cars/:car/app-log'],
  ['settings-cars', '/settings/cars'],
  ['settings-display', '/settings/display'],
  ['settings-maps', '/settings/maps'],
  ['settings-integrations', '/settings/integrations'],
  ['settings-car-control', '/settings/car-control'],
  ['settings-server', '/settings/server'],
  ['import', '/settings/import'],
  ['health', '/cars/:car/health'],
  ['health', '/system'],
  ['help', '/help'],
  ['sign-in', '/sign-in'],
  ['setup', '/setup'],
].map(([page, pattern]) => Object.freeze({ page, pattern, keys: (pattern.match(/:(\w+)/g) || []).map((k) => k.slice(1)) })));

/**
 * Sections that moved to another page, by their old address: '<page>#<anchor>' -> [page, anchor]. Settings:
 * Display and units once held the server-wide map, address and release settings and the time zone for new
 * cars; old links and bookmarks to those sections open them where they are now (see movedUrl).
 */
export const MOVED = Object.freeze({
  'settings-display#map-tiles': ['settings-maps', 'map-tiles'],
  'settings-display#tiles-preset': ['settings-maps', 'map-tiles'],
  'settings-display#maps': ['settings-maps', 'map-tiles'],
  'settings-display#maps-title': ['settings-maps', 'map-tiles'],
  'settings-display#tiles-labels': ['settings-maps', 'place-names'],
  'settings-display#place-names': ['settings-maps', 'place-names'],
  'settings-display#tiles-styles': ['settings-maps', 'map-styles'],
  'settings-display#map-styles': ['settings-maps', 'map-styles'],
  'settings-display#offline-map': ['settings-maps', 'offline-map'],
  'settings-display#geocoding': ['settings-maps', 'address-lookup'],
  'settings-display#address-lookup': ['settings-maps', 'address-lookup'],
  'settings-display#addresses': ['settings-maps', 'address-lookup'],
  'settings-display#address-language': ['settings-maps', 'address-language'],
  'settings-display#outside-links': ['settings-maps', 'outside-links'],
  'settings-display#release': ['settings-server', 'release-check'],
  'settings-display#release-check': ['settings-server', 'release-check'],
  'settings-display#release-check-on': ['settings-server', 'release-check'],
  'settings-display#default-tz': ['settings-cars', 'default-tz'],
});

/**
 * Where an old address now lives: movedUrl('/settings/display#map-tiles') -> '/settings/maps#map-tiles', or
 * null when the address has not moved. The query is kept.
 */
export function movedUrl(u) {
  const { path, search, hash } = splitUrl(u);
  const m = matchRoute(path);
  if (!m || !hash) return null;
  let anchor;
  try { anchor = decodeURIComponent(hash.slice(1)); } catch { return null; }
  const to = MOVED[`${m.page}#${anchor}`];
  if (!to) return null;
  return `${ROUTES.find((r) => r.page === to[0] && !r.keys.length).pattern}${search}#${to[1]}`;
}

/** Every page id with a route (the frame has none of its own). */
export const PAGE_IDS = Object.freeze([...new Set(ROUTES.map((r) => r.page))]);
/** Pages that show a period, and the detail pages under them; links to them carry the chosen one. */
export const PERIOD_PAGES = Object.freeze(['car', 'timeline', 'drives', 'drive', 'trip', 'logbook', 'charges', 'charge', 'battery', 'efficiency', 'statistics', 'travel', 'wall-connector-report', 'software', 'health']);
/** Pages tied to one car: switching car keeps the page. Detail pages go back to their list. */
export const CAR_PAGES = Object.freeze(['car', 'thermal', 'controls', 'timeline', 'drives', 'trip', 'logbook', 'charges', 'battery', 'efficiency', 'statistics', 'software', 'settings-cars', 'health', 'signals-chart', 'logs', 'pi-logs', 'schedules', 'settings-app-log']);
/**
 * Pages with a period of their own, not the tab's: the car overview (live values first, the period below). It
 * opens on its default unless its address names a period (a deep link, or one picked there on this visit);
 * links to it carry none, and a period picked there is not remembered for the other pages.
 */
export const OWN_PERIOD_PAGES = Object.freeze(['car']);
const sharesPeriod = (page) => PERIOD_PAGES.includes(page) && !OWN_PERIOD_PAGES.includes(page);
const DETAIL_PARENT = { drive: 'drives', charge: 'charges' };
const STATE_KEYS = new Set(['preset', 'from', 'to']);

function splitUrl(u) {
  if (u && typeof u === 'object' && 'pathname' in u) return { path: u.pathname, search: u.search || '', hash: u.hash || '' };
  const s = String(u ?? '/');
  const m = /^(?:[a-z][a-z0-9+.-]*:\/\/[^/?#]*)?([^?#]*)(\?[^#]*)?(#.*)?$/i.exec(s);
  return { path: m[1] || '/', search: m[2] || '', hash: m[3] || '' };
}

function matchRoute(path) {
  const segs = path.replace(/\/+$/, '').split('/').filter(Boolean);
  for (const r of ROUTES) {
    const ps = r.pattern.split('/').filter(Boolean);
    if (ps.length !== segs.length) continue;
    const params = {};
    let ok = true;
    for (let i = 0; i < ps.length; i++) {
      if (ps[i].startsWith(':')) {
        let v;
        try { v = decodeURIComponent(segs[i]); } catch { ok = false; break; }
        if (!v) { ok = false; break; }
        params[ps[i].slice(1)] = v;
      } else if (ps[i] !== segs[i]) { ok = false; break; }
    }
    if (ok) return { page: r.page, params };
  }
  return null;
}

/** The period in a query: { preset } or { from, to } (ms), or null when there is none or it is not valid. */
export function parsePeriod(search) {
  const q = search instanceof URLSearchParams ? search : new URLSearchParams(search || '');
  const int = (v) => (v != null && /^-?\d{1,16}$/.test(v) ? Number(v) : null);
  const from = int(q.get('from')), to = int(q.get('to'));
  if (from != null || to != null) return normalizePeriod({ from, to });
  const p = q.get('preset');
  return p && PRESETS.includes(p) ? { preset: p } : null;
}

/** A period as query parameters: { preset: '7d' } or { from: '…', to: '…' }. */
export function periodQuery(period) {
  const p = normalizePeriod(period);
  if (!p) return {};
  if (p.preset) return { preset: p.preset };
  const out = {};
  if (p.from != null) out.from = String(Math.round(p.from));
  if (p.to != null) out.to = String(Math.round(p.to));
  return out;
}

/**
 * Read a URL (a string, or a Location / URL object): { page, car, drive, charge, period, query, path }.
 * page is 'not-found' for a path no route matches. query holds the other parameters as text (cars,
 * page filters); period is null when the URL has none.
 */
export function parseUrl(u) {
  const { path, search } = splitUrl(u);
  const q = new URLSearchParams(search);
  const m = matchRoute(path);
  const query = {};
  for (const [k, v] of q) if (!STATE_KEYS.has(k)) query[k] = v;
  return {
    page: m ? m.page : 'not-found',
    car: m?.params.car ?? null,
    drive: m?.params.drive ?? null,
    charge: m?.params.charge ?? null,
    period: parsePeriod(q),
    query,
    path,
  };
}

/**
 * The URL for a page: buildUrl('drive', { car: 'c1', drive: '9007199254740993', period: { preset: '7d' } })
 * -> '/cars/c1/drives/9007199254740993?preset=7d'. A page that can be shown with or without a car
 * (charges, statistics, settings-cars, health) uses the car form when a car is given. query adds other
 * parameters (null and '' are left out). Throws for an unknown page or a missing path parameter.
 */
export function buildUrl(page, { car = null, drive = null, charge = null, period = null, query = null } = {}) {
  const have = { car, drive, charge };
  const candidates = ROUTES.filter((r) => r.page === page);
  if (!candidates.length) throw new RangeError(`unknown page: ${page}`);
  const route = candidates.find((r) => r.keys.every((k) => have[k] != null && have[k] !== '') && (r.keys.length || !car || candidates.length === 1))
    || candidates.find((r) => r.keys.every((k) => have[k] != null && have[k] !== ''));
  if (!route) throw new RangeError(`page ${page} needs ${candidates[0].keys.join(', ')}`);
  const path = route.pattern.replace(/:(\w+)/g, (_, k) => encodeURIComponent(String(have[k])));
  const q = new URLSearchParams(periodQuery(period));
  if (query) for (const k of Object.keys(query)) {
    const v = query[k];
    if (v == null || v === '' || STATE_KEYS.has(k)) continue;
    q.set(k, Array.isArray(v) ? v.join(',') : String(v));
  }
  const s = q.toString();
  return s ? `${path}?${s}` : path;
}

/* ------------------------------------------------------------------ a small store */

/** { get(), set(patch), subscribe(fn(state, prev)) -> unsubscribe }. set() notifies only on a change. */
export function createStore(initial = {}) {
  let state = Object.freeze({ ...initial });
  const subs = new Set();
  return {
    get: () => state,
    set(patch) {
      const next = { ...state, ...(typeof patch === 'function' ? patch(state) : patch) };
      if (Object.keys(next).every((k) => sameValue(next[k], state[k])) && Object.keys(state).every((k) => k in next)) return state;
      const prev = state;
      state = Object.freeze(next);
      for (const f of [...subs]) { try { f(state, prev); } catch (e) { console.error(e); } }
      return state;
    },
    subscribe(f) { subs.add(f); return () => subs.delete(f); },
  };
}
function sameValue(a, b) {
  if (a === b) return true;
  if (!a || !b || typeof a !== 'object' || typeof b !== 'object') return false;
  const ka = Object.keys(a), kb = Object.keys(b);
  return ka.length === kb.length && ka.every((k) => sameValue(a[k], b[k]));
}

/* ------------------------------------------------------------------ storage (conveniences only) */

const KEY_PERIOD = 'sentrymate.period';
const KEY_CAR = 'sentrymate.last-car';
function readStore(area, key) {
  try { const v = globalThis[area]?.getItem(key); return v == null ? null : JSON.parse(v); } catch { return null; }
}
function writeStore(area, key, value) {
  try {
    if (value == null) globalThis[area]?.removeItem(key);
    else globalThis[area]?.setItem(key, JSON.stringify(value));
  } catch { /* storage blocked: fine */ }
}
/** The period this tab chose last, or null. */
export const tabPeriod = () => normalizePeriod(readStore('sessionStorage', KEY_PERIOD));
/* ------------------------------------------------------------------ the person's car */

const KEY_CAR_PREFS = 'sentrymate.car-prefs';
let carMem = null; // { main_car, last_car, pinned_cars, car_order } from the server, once known
let saveTimer = null, pendingCar = null;
// (which car was opened last changes no other answer: what is kept or under way stays good)
const memory = { delayMs: 1500, save: (id) => api.patch('me/preferences', { last_car: id }, { only: 'me/preferences' }) };

/**
 * Tell this module the person's preferences (the /me/preferences object, on load and on every `prefs`
 * event). They are the truth; the local copy follows them.
 */
export function setCarPrefs(prefs) {
  if (!prefs || typeof prefs !== 'object') return;
  const pick = (k) => (typeof prefs[k] === 'string' && prefs[k] ? prefs[k] : null);
  const list = (k) => (Array.isArray(prefs[k]) ? prefs[k].filter((c) => typeof c === 'string') : []);
  carMem = { main_car: pick('main_car'), last_car: pick('last_car'), pinned_cars: list('pinned_cars'), car_order: list('car_order') };
  writeStore('localStorage', KEY_CAR_PREFS, carMem);
  if (carMem.last_car && pendingCar == null) writeStore('localStorage', KEY_CAR, carMem.last_car);
}
/** The car choices known now: { main_car, last_car, pinned_cars, car_order } (the server's, else the local copy). */
export function carPrefs() {
  if (carMem) return carMem;
  const c = readStore('localStorage', KEY_CAR_PREFS);
  const local = lastOpened();
  return {
    main_car: typeof c?.main_car === 'string' ? c.main_car : null,
    last_car: local || (typeof c?.last_car === 'string' ? c.last_car : null),
    pinned_cars: Array.isArray(c?.pinned_cars) ? c.pinned_cars : [],
    car_order: Array.isArray(c?.car_order) ? c.car_order : [],
  };
}

/**
 * The car a page shows when its URL names none, from the cars the account sees (/cars items, with `sold`):
 * the main car if set and seen; else the last car opened if seen and not sold; else the first pinned car
 * not sold, then the first of the car order not sold; else the first car not sold; else the first car.
 * Returns its id, or null when there are no cars.
 */
export function preferredCar(cars, prefs = carPrefs()) {
  const list = (cars || []).filter((c) => c && c.id != null);
  const byId = new Map(list.map((c) => [String(c.id), c]));
  const p = prefs || {};
  const seen = (id) => (id != null && byId.has(String(id)) ? byId.get(String(id)) : null);
  const main = seen(p.main_car);
  if (main) return main.id;
  const last = seen(p.last_car);
  if (last && !isSold(last)) return last.id;
  for (const id of [...(p.pinned_cars || []), ...(p.car_order || [])]) {
    const c = seen(id);
    if (c && !isSold(c)) return c.id;
  }
  return (list.find((c) => !isSold(c)) || list[0] || {}).id ?? null;
}

const lastOpened = () => { const c = readStore('localStorage', KEY_CAR); return typeof c === 'string' && c ? c : null; };
/**
 * The car to use before the car list is at hand (links, a first paint): the main car, else the car opened
 * last, or null. Pages that have the car list use preferredCar(cars), which also checks sold and visible.
 */
export const lastCar = () => carPrefs().main_car || lastOpened();

let onlyCar = null;
/**
 * The one car (not sold) the account sees, or null when there is none or a choice: what a link to a car's page leads to
 * while no car was picked. The frame sets it from a whole list of cars; never kept, as the person picked nothing.
 */
export function setOnlyCar(id) { onlyCar = id == null ? null : String(id); }
/** The car a link without one leads to: lastCar(), else the account's only one; null when the person has to choose. */
export const linkCar = () => lastCar() || onlyCar;

/**
 * The person picked a car (car switcher, a page's car picker, a car page that loaded): remember it as
 * `last_car`, here at once and on the server a moment later (only the newest of quick picks is sent). Call it
 * only for a car the account sees (after it loaded). A sold car counts only when picked explicitly:
 * rememberCar(id, { sold: true, explicit: false }) does nothing.
 */
export function rememberCar(id, { sold = false, explicit = true } = {}) {
  if (!id || (sold && !explicit)) return;
  id = String(id);
  writeStore('localStorage', KEY_CAR, id);
  if (carMem && carMem.last_car === id && pendingCar == null) return;
  pendingCar = id;
  if (saveTimer) clearTimeout(saveTimer);
  saveTimer = setTimeout(flushCar, memory.delayMs);
}
/** Send a waiting rememberCar() now (tests, leaving the page). */
export async function flushCar() {
  if (saveTimer) { clearTimeout(saveTimer); saveTimer = null; }
  const id = pendingCar;
  if (id == null) return;
  try {
    const saved = await memory.save(id);
    if (pendingCar === id) pendingCar = null;
    if (saved && typeof saved === 'object' && 'last_car' in saved) setCarPrefs(saved);
    else if (carMem) carMem = { ...carMem, last_car: id };
  } catch {
    if (pendingCar === id) pendingCar = null; // the car is gone or the network is: the local copy stays
  }
}
/** For tests: how a pick is saved and after how long. */
export function configureCarMemory({ save, delayMs } = {}) {
  if (save) memory.save = save;
  if (delayMs != null) memory.delayMs = delayMs;
  carMem = null; pendingCar = null;
  if (saveTimer) { clearTimeout(saveTimer); saveTimer = null; }
}
/** Forget the car here (it was not found, or the account may not see it): as the last one, also one still to be saved, as the
 * main one and the only one, and the pack numbering kept for it. */
export function forgetCar(id) {
  if (id) forgetOrient(id); // the pack numbering kept under the car's id
  if (id && pendingCar === String(id)) { pendingCar = null; clearTimeout(saveTimer); saveTimer = null; }
  if (id && onlyCar === String(id)) onlyCar = null;
  if (!id || lastOpened() === String(id)) writeStore('localStorage', KEY_CAR, null);
  const c = readStore('localStorage', KEY_CAR_PREFS);
  if (c && id && (c.main_car === String(id) || c.last_car === String(id))) {
    writeStore('localStorage', KEY_CAR_PREFS, { ...c, main_car: c.main_car === String(id) ? null : c.main_car, last_car: c.last_car === String(id) ? null : c.last_car });
  }
  if (carMem && id) carMem = { ...carMem, main_car: carMem.main_car === String(id) ? null : carMem.main_car, last_car: carMem.last_car === String(id) ? null : carMem.last_car };
}

/* ------------------------------------------------------------------ the app's state and navigation */

/**
 * The current state: { page, car, drive, charge, period, periodFromUrl, query, path }. period is the
 * URL's, else the tab's last choice, else null (the page then uses its own default).
 */
export const store = createStore({ page: null, car: null, drive: null, charge: null, period: null, periodFromUrl: false, query: {}, path: '/' });
export const current = () => store.get();
export const subscribe = (f) => store.subscribe(f);

/** What the store holds for a URL: its page, ids and query, and the period the page shows (nothing is written). */
function routeState(u) {
  const s = parseUrl(u);
  const own = OWN_PERIOD_PAGES.includes(s.page);
  return { ...s, period: s.period || (own ? null : tabPeriod()), periodFromUrl: !!s.period };
}

function stateFromUrl(u) {
  const s = parseUrl(u);
  if (s.period && !OWN_PERIOD_PAGES.includes(s.page)) writeStore('sessionStorage', KEY_PERIOD, s.period);
  if (s.car) writeStore('localStorage', KEY_CAR, s.car); // the fast copy; the router calls rememberCar() once the car loaded
  return routeState(u);
}

/**
 * True when the URL shows what the store already shows (the same page, ids, period and query): it differs
 * at most in its #hash, so going there is no new page: the page stays (and stays ready), only the hash moves.
 */
export function sameRoute(u) {
  const next = routeState(u ?? '/');
  const now = store.get();
  return now.page != null && Object.keys(next).every((k) => sameValue(next[k], now[k]));
}

/** Scroll to the element the address's #hash names (when it is shown); pages that keep it in a closed tab open it on hashchange. */
function landOnHash(w = globalThis.window) {
  let id = '';
  try { id = decodeURIComponent((w?.location?.hash || '').slice(1)); } catch { return; }
  const t = id ? w.document?.getElementById(id) : null;
  if (t && !t.closest('[hidden]')) t.scrollIntoView({ block: 'start' });
}

/** Read the browser's address into the store (on start and after back / forward). */
export function syncFromLocation(u = globalThis.location) {
  return store.set(stateFromUrl(u ?? '/'));
}

/** The address of the page the store shows (without a #hash). */
function shownUrl(s = store.get()) {
  return buildUrl(s.page, { car: s.car, drive: s.drive, charge: s.charge, period: s.periodFromUrl ? s.period : null, query: s.query });
}

const browserHistory = () => (globalThis.history && typeof globalThis.history.pushState === 'function' ? globalThis.history : null);

let leaveCheck = null, leaveAsked = false; // the page's own question before a move, and whether it is on screen

/**
 * A page with something unsaved is asked before the reader moves to another page (a link, navigate() that adds an
 * entry, back / forward): f() gives true to go on, or a promise of whether to. A move that replaces the entry (a
 * session that ended, a redirect) is the app's own and is not asked about. A move made while the question is on screen
 * asks f() again: it gives the same promise, or true once nothing is unsaved any more (a save that ended meanwhile).
 * Returns a function that takes f back.
 */
export function setLeaveCheck(f) {
  leaveCheck = f; leaveAsked = false;
  return () => { if (leaveCheck === f) leaveCheck = null; };
}

/** Whether the page holds a move back; go() makes it once the page's answer is yes. */
function heldBack(go) {
  const f = leaveCheck;
  if (!f) return false;
  const ok = f();
  if (ok === true) return false;
  if (leaveAsked) return true; // the question on screen decides
  leaveAsked = true;
  Promise.resolve(ok).catch(() => false).then((yes) => {
    if (leaveCheck !== f) return; // the page was left meanwhile
    leaveAsked = false;
    if (yes) { leaveCheck = null; go(); }
  });
  return true;
}

/**
 * Go to a URL inside the app: changes the address (push, or replace with opts.replace), removes
 * data-ready, and updates the store, which tells subscribers (the frame's router). Returns the state.
 * A URL that differs from the shown one only in its #hash is no new page: data-ready stays, the browser
 * moves to the hash (hashchange fires, so a page can open the part holding it) and the store is unchanged.
 */
export function navigate(href, { replace = false } = {}) {
  const h = browserHistory();
  if (sameRoute(href)) {
    const loc = globalThis.location;
    const hash = splitUrl(href).hash;
    if (loc && typeof loc.replace === 'function') {
      if (hash && hash !== loc.hash) { if (replace) loc.replace(hash); else loc.hash = hash; }
      else if (!hash && loc.hash && h) { if (replace) h.replaceState(null, '', href); else h.pushState(null, '', href); }
    } else if (h) {
      if (replace) h.replaceState(null, '', href); else h.pushState(null, '', href);
    }
    return store.get();
  }
  if (!replace && heldBack(() => navigate(href))) return store.get();
  unready();
  if (h) {
    if (replace) h.replaceState(null, '', href); else h.pushState(null, '', href);
  }
  return store.set(stateFromUrl(href));
}

/**
 * The tab's shared period as seen from the page now: the page's own on a page that shares it, the tab's
 * memory on a page with a period of its own (OWN_PERIOD_PAGES), else null.
 */
export function sharedPeriod(s = store.get()) {
  return OWN_PERIOD_PAGES.includes(s.page) ? tabPeriod() : s.period ?? null;
}

/**
 * The link to a page, carrying the current car (for car pages) and the chosen period (for period pages):
 * linkTo('drives') on /cars/c1/timeline?preset=7d -> '/cars/c1/drives?preset=7d'. params override. Links to
 * the car overview carry no period (it has its own); links from it carry the tab's, not the overview's.
 * A car page without a car to carry uses the last car, else the only one (linkCar); with no car known it links to Fleet.
 */
export function linkTo(page, params = {}) {
  const s = store.get();
  const car = params.car !== undefined ? params.car : (s.car ?? linkCar());
  const period = params.period !== undefined ? params.period : sharesPeriod(page) ? sharedPeriod(s) : null;
  const needsCar = ROUTES.filter((r) => r.page === page).every((r) => r.keys.includes('car'));
  if (needsCar && !car) return buildUrl('fleet');
  return buildUrl(page, { ...params, car: CAR_PAGES.includes(page) || needsCar ? car : params.car ?? null, period });
}

/**
 * Where the car switcher goes for another car: the same page for that car. A drive or charge belongs to
 * one car, so those go to the new car's list; pages without a car go to the car's overview.
 */
export function linkForCar(car, s = store.get()) {
  const page = DETAIL_PARENT[s.page] || (CAR_PAGES.includes(s.page) ? s.page : 'car');
  const period = sharesPeriod(page) ? sharedPeriod(s) : null;
  const query = s.page === page ? s.query : null;
  return buildUrl(page, { car, period, query });
}

/**
 * Choose a period: puts it in the URL (replacing the entry unless opts.push), in the tab's memory and in
 * the store. null clears it (the page's default applies again). On a page with a period of its own
 * (OWN_PERIOD_PAGES) it goes only in the URL and the store. opts.was: the period the page shows now, for an address
 * that has none (the page's own default shows): with push, that entry is written with it before the new one is added.
 */
export function setPeriod(period, { push = false, was = null } = {}) {
  const p = period == null ? null : normalizePeriod(period);
  if (period != null && !p) throw new RangeError('not a period');
  const s = store.get();
  if (!OWN_PERIOD_PAGES.includes(s.page)) writeStore('sessionStorage', KEY_PERIOD, p);
  const page = s.page && s.page !== 'not-found' ? s.page : null;
  if (!page) { store.set({ period: p, periodFromUrl: false }); return store.get(); }
  const href = buildUrl(page, { car: s.car, drive: s.drive, charge: s.charge, period: p, query: s.query });
  const h = browserHistory();
  if (h) {
    if (push) {
      // the entry being left is written with the period it shows, so Back brings the page and the address back to it
      const shown = s.period || normalizePeriod(was);
      if (shown && !s.periodFromUrl) h.replaceState(null, '', buildUrl(page, { car: s.car, drive: s.drive, charge: s.charge, period: shown, query: s.query }));
      h.pushState(null, '', href);
    } else h.replaceState(null, '', href);
  }
  return store.set({ period: p, periodFromUrl: !!p });
}

/**
 * Change page filters in the query (for example { min_distance_km: 10 }); null removes one. Replaces the
 * history entry unless opts.push. Does not count as a navigation (data-ready stays).
 */
export function setQuery(patch, { push = false } = {}) {
  const s = store.get();
  const query = { ...s.query };
  for (const [k, v] of Object.entries(patch || {})) {
    if (STATE_KEYS.has(k)) continue;
    if (v == null || v === '') delete query[k]; else query[k] = Array.isArray(v) ? v.join(',') : String(v);
  }
  if (s.page && s.page !== 'not-found') {
    const href = buildUrl(s.page, { car: s.car, drive: s.drive, charge: s.charge, period: s.periodFromUrl ? s.period : null, query });
    const h = browserHistory();
    if (h) { if (push) h.pushState(null, '', href); else h.replaceState(null, '', href); }
  }
  return store.set({ query });
}

/**
 * Start following the browser: reads the address now, listens to back / forward (a step that only moves
 * the #hash on the same page keeps the page and its data-ready, and scrolls to the hash), and turns clicks on
 * same-origin links inside root into navigate() (links with target, download, rel="external" or a
 * modifier key behave as usual; so do links outside the app's routes and /api/ links). Returns stop().
 */
export function startRouting({ root = globalThis.document } = {}) {
  syncFromLocation();
  const w = globalThis.window;
  if (!w || !root) return () => {};
  // back / forward, or an in-page #anchor (the browser fires popstate for it too): only another page re-routes
  const onPop = () => {
    if (sameRoute(w.location)) { landOnHash(w); return; }
    // held back: the page's own address again, over the entry gone to, so that a yes only has to go back to that one
    // (a second Back while the question is on screen is put right the same way)
    const h = browserHistory();
    if (h && heldBack(() => h.back())) { h.pushState(null, '', shownUrl()); return; }
    unready(); syncFromLocation();
  };
  const onClick = (e) => {
    if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    const a = e.target && e.target.closest ? e.target.closest('a[href]') : null;
    if (!a || (a.target && a.target !== '_self') || a.hasAttribute('download') || /\bexternal\b/.test(a.rel || '')) return;
    const u = new URL(a.href, w.location.href);
    if (u.origin !== w.location.origin || u.pathname.startsWith('/api/')) return;
    if (parseUrl(u).page === 'not-found') return;
    if (u.pathname === w.location.pathname && u.search === w.location.search && u.hash) return; // in-page anchor
    e.preventDefault();
    navigate(u.pathname + u.search + u.hash);
  };
  w.addEventListener('popstate', onPop);
  root.addEventListener('click', onClick);
  return () => { w.removeEventListener('popstate', onPop); root.removeEventListener('click', onClick); };
}

/**
 * Sold cars (`sold: true` on a /cars item): their history stays browsable, but car pickers, the car switcher and
 * fleet cards leave them out by default and show them behind a "Sold cars (n)" toggle.
 * splitSold(items) -> { active: [...], sold: [...] }, each in the order given.
 */
export function isSold(car) { return !!(car && car.sold); }
export function splitSold(items = []) {
  const active = [], sold = [];
  for (const c of items || []) (isSold(c) ? sold : active).push(c);
  return { active, sold };
}
