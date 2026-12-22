// Sentry Mate shared module: prefetch.js (the next page made ready before it is opened).
// Canonical source: ui/shared/prefetch.js. ui/tools/sync_shared.py copies it into each pack's web/shared/;
// edit it here, never in a pack.
//
// A router calls watchLinks(warm) once. When a link to a page of the app is under the pointer for 50 ms, is
// touched or gets the keyboard focus, warm(s) gets the state that link leads to (as shared/state.js would
// make it), so the router can import the page's module and ask for its first reads ahead (api.prefetch):
// the page then draws at once when the link is followed. So does a press on what is no link but opens an address on a
// click (a table's row, a period button): it names that address in data-href. warmModules(loaders) loads the main sections'
// modules while the browser is idle after the first page (never when the person asked to save data).
// prefetchApi(api) is the client a page's prefetch(ctx) gets: get, page, list and pager that only warm the
// reads the page will make. setStale(on) puts data-stale on <html> while a page shows an answer that is
// still being checked.

import { parseUrl, tabPeriod, OWN_PERIOD_PAGES } from './state.js';

/**
 * The state a link (or an element with data-href) leads to, or null for a link the router does not follow (or the
 * address shown now).
 */
export function linkState(a, loc = globalThis.location) {
  const href = a && (a.href || a.dataset?.href);
  if (!href || !loc) return null;
  if ((a.target && a.target !== '_self') || a.hasAttribute?.('download') || /\bexternal\b/.test(a.rel || '')) return null;
  let u;
  try { u = new URL(href, loc.href); } catch { return null; }
  if (u.origin !== loc.origin || u.pathname.startsWith('/api/')) return null;
  if (u.pathname === loc.pathname && u.search === loc.search) return null;
  const s = parseUrl(u);
  if (s.page === 'not-found') return null;
  // (a page with a period of its own does not open on the tab's)
  const period = s.period || (OWN_PERIOD_PAGES.includes(s.page) ? null : tabPeriod());
  return { ...s, period, periodFromUrl: !!s.period, href: u.pathname + u.search };
}

// what a press may land on: only an element with data-href itself is warmed, not a link, button or field inside it
const PRESSED = 'a, button, input, select, label, [data-href]';
// a finger that moved this far (px) scrolls
const PRESS_MOVE_PX = 8;

/**
 * Warm the page behind a link before it is followed, and the one behind a [data-href] as it is pressed: with the mouse
 * at once (the click is about to come), with a finger or pen once it stayed in place for pressMs (it may only be
 * scrolling), and never when the person asked to save data. warm(s) may return a promise; its errors are ignored.
 * The same address is warmed again only after againMs. Returns stop().
 */
export function watchLinks(warm, { root = globalThis.document, delayMs = 50, againMs = 5000, pressMs = 60 } = {}) {
  if (!root || typeof root.addEventListener !== 'function') return () => {};
  const last = new Map(); // href -> when it was warmed
  let pending = null, timer = null;
  const linkOf = (t) => (t && t.closest ? t.closest('a[href]') : null);
  const fire = (a) => {
    const s = linkState(a);
    if (!s) return;
    const now = Date.now();
    if (now - (last.get(s.href) ?? -Infinity) < againMs) return;
    last.set(s.href, now);
    if (last.size > 100) last.delete(last.keys().next().value);
    try { Promise.resolve(warm(s)).catch(() => {}); } catch { /* a page that cannot be warmed loads as usual */ }
  };
  const cancel = () => { clearTimeout(timer); timer = null; pending = null; };
  // the pointer rests on a link for delayMs: it is likely to be followed
  const over = (e) => {
    const a = linkOf(e.target);
    if (a === pending) return;
    cancel();
    if (!a) return;
    pending = a;
    timer = setTimeout(() => { const p = pending; cancel(); fire(p); }, delayMs);
  };
  const out = (e) => { if (pending && !pending.contains(e.relatedTarget)) cancel(); };
  const now = (e) => { const a = linkOf(e.target); if (a) fire(a); };
  // (lifted sooner: the click is here already and opens the page)
  let press = null; // { x, y, timer } of a finger that waits
  const lift = () => { clearTimeout(press?.timer); press = null; };
  const down = (e) => {
    lift(); // (a second finger zooms)
    if (!e.isPrimary || e.button !== 0 || globalThis.navigator?.connection?.saveData) return;
    const el = e.target?.closest?.(PRESSED);
    if (!el?.dataset?.href) return;
    if (e.pointerType === 'mouse') { fire(el); return; }
    press = { x: e.clientX, y: e.clientY, timer: setTimeout(() => { press = null; fire(el); }, pressMs) };
  };
  const move = (e) => { if (press && Math.hypot(e.clientX - press.x, e.clientY - press.y) > PRESS_MOVE_PX) lift(); };
  const presses = [['pointerdown', down], ['pointermove', move], ['pointerup', lift], ['pointercancel', lift]];
  const opts = { passive: true, capture: true };
  root.addEventListener('mouseover', over, opts);
  root.addEventListener('mouseout', out, opts);
  root.addEventListener('touchstart', now, opts);
  root.addEventListener('focusin', now, opts);
  for (const [type, f] of presses) root.addEventListener(type, f, opts);
  return () => {
    cancel();
    lift();
    root.removeEventListener('mouseover', over, opts);
    root.removeEventListener('mouseout', out, opts);
    root.removeEventListener('touchstart', now, opts);
    root.removeEventListener('focusin', now, opts);
    for (const [type, f] of presses) root.removeEventListener(type, f, opts);
  };
}

/**
 * Load modules one at a time while the browser is idle (each within timeoutMs), starting afterMs from now:
 * loaders are functions that import one module. Nothing when the person asked to save data.
 */
export function warmModules(loaders, { timeoutMs = 3000, afterMs = 2000 } = {}) {
  if (globalThis.navigator?.connection?.saveData) return;
  const list = [...loaders];
  const idle = typeof globalThis.requestIdleCallback === 'function'
    ? (f) => globalThis.requestIdleCallback(f, { timeout: timeoutMs })
    : (f) => setTimeout(f, 300);
  const next = () => {
    const load = list.shift();
    if (!load) return;
    Promise.resolve().then(load).catch(() => {}).finally(() => idle(next));
  };
  // not while the page just drawn may still be loading what it shows (a chart, a map coming near)
  setTimeout(() => idle(next), afterMs);
}

/**
 * The chunks each page needs beside its module, as the server names them for a bundled pack
 * (<meta name="sentry-mate-page-files">: "<hash> <hash>;<page id> <place> <place>;..."): page id -> paths in the pack.
 * Without the meta (the sources, an uploaded pack) there are none: the module names what it needs once it is in.
 */
export function pageParts(text = globalThis.document?.querySelector?.('meta[name="sentry-mate-page-files"]')?.content) {
  const [first, ...pages] = String(text || '').split(';');
  const chunks = first.split(' ');
  const out = new Map();
  for (const p of pages) {
    const [id, ...places] = p.split(' ');
    out.set(id, places.map((i) => chunks[i]).filter((c) => /^[\w-]+$/.test(c || '')).map((c) => `core/c-${c}.js`));
  }
  return out;
}

/** Ask for modules the page being opened is about to import, each once (<link rel="modulepreload">). */
export function preloadModules(hrefs) {
  const d = globalThis.document;
  for (const href of hrefs) {
    if (asked.has(href)) continue;
    asked.add(href);
    const l = d.createElement('link');
    l.rel = 'modulepreload';
    // (the import itself says what fails)
    l.href = href;
    d.head.append(l);
  }
}
const asked = new Set();

// Where a page's style sheet goes: behind app.css and the page sheets there are, so that at the same specificity the page's
// rule wins over the shared one. A pack may link app.css at the end of <body> (what is above it is painted without it);
// where it stands in <head>, at the head's end.
function addPageSheet(d, l) {
  const last = [...d.querySelectorAll('link[rel="stylesheet"]')].filter((x) => 'pageCss' in x.dataset || /\/app\.css(?:[?#]|$)/.test(x.href)).pop();
  if (last && last.parentNode !== d.head) last.after(l);
  else d.head.append(l);
}

/**
 * A page's own style sheet (<link data-page-css="id">). Once loaded it stays in the document: on (media all)
 * while its page is shown, off (media "not all") otherwise, so coming back needs no request and applies at
 * once. on: false loads it off (a page warmed ahead). Resolves once it has loaded (or failed: it is then asked for
 * again the next time).
 */
export function pageSheet(id, href, { on = true } = {}) {
  const d = globalThis.document;
  let l = d.querySelector(`link[data-page-css="${id}"]`);
  if (!l) {
    l = d.createElement('link');
    l.rel = 'stylesheet';
    l.media = on ? 'all' : 'not all';
    l.dataset.pageCss = id;
    const done = () => { l.dataset.loaded = ''; };
    l.addEventListener('load', done, { once: true });
    // (one that failed does not stay: the page asks for it again when it is opened)
    l.addEventListener('error', () => { done(); l.remove(); }, { once: true });
    l.href = href;
    addPageSheet(d, l);
  } else if (on) l.media = 'all';
  if (!on || 'loaded' in l.dataset) return Promise.resolve();
  return new Promise((resolve) => {
    l.addEventListener('load', resolve, { once: true });
    l.addEventListener('error', resolve, { once: true });
  });
}
/** Every page style sheet off but keep's (null: all off). */
export function pageSheetsOff(keep = null) {
  for (const l of globalThis.document.querySelectorAll('link[data-page-css]')) if (l.dataset.pageCss !== keep) l.media = 'not all';
}

/**
 * The client a page's prefetch(ctx) gets: the same calls as ctx.api, so a page warms exactly the reads its
 * mount() makes. get, page, list (its first page) and pager (its first more()) only warm and resolve to the
 * answer, or null when it failed. more: options for every one of them (signal, priority), for a page that is being
 * opened now, whose reads are wanted at once and stop when it is left.
 */
export function prefetchApi(api, more = null) {
  const warm = (path, params, opts) => api.prefetch(path, params, more ? { ...opts, ...more } : opts);
  const page = (path, params = {}, opts = {}) => {
    const q = { ...params };
    if (opts.after !== undefined) q.after = opts.after;
    if (opts.limit !== undefined) q.limit = opts.limit;
    return warm(path, q, opts);
  };
  const list = (path, params = {}, opts = {}) => {
    const first = () => page(path, params, { ...opts, after: params.after ?? null, limit: opts.limit ?? params.limit });
    return {
      async all() { const pg = await first(); return (pg && pg.items) || []; },
      async* pages() { const pg = await first(); if (pg) yield pg; },
      async* [Symbol.asyncIterator]() { const pg = await first(); for (const x of (pg && pg.items) || []) yield x; },
    };
  };
  const pager = (path, params = {}, opts = {}) => ({ more: () => page(path, params, { ...opts, after: undefined, limit: opts.first ?? opts.limit }) });
  return {
    get: warm, page, list, pager,
    prefetch: api.prefetch, url: api.url, csvUrl: api.csvUrl, now: api.now,
    aborted: false, signal: null,
  };
}

/** data-stale on <html> while the page shows an answer that is still being checked (each pack styles it). */
export function setStale(on) {
  const el = globalThis.document?.documentElement;
  if (!el) return;
  if (on) el.setAttribute('data-stale', '');
  else el.removeAttribute('data-stale');
}

// A note in this browser that it was signed in at its last page (sentrymate.signed-in, nothing else: no name, no
// token): a router warms the first page's reads at start only then, so a signed-out browser asks nothing that
// would answer 401. Taken away on sign-out (offline.js clearServiceWorker) and by any 401.
export const SIGNED_IN_KEY = 'sentrymate.signed-in';
export function signedInHint(on) {
  try {
    const ls = globalThis.localStorage;
    if (!ls) return false;
    if (on === true) ls.setItem(SIGNED_IN_KEY, '1');
    else if (on === false) ls.removeItem(SIGNED_IN_KEY);
    return ls.getItem(SIGNED_IN_KEY) === '1';
  } catch { return false; }
}
