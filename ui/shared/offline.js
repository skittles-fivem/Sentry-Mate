// Sentry Mate shared module: offline.js (the service worker the server serves at /sw.js).
// Canonical source: ui/shared/offline.js. ui/tools/sync_shared.py copies it into each pack's web/shared/;
// edit it here, never in a pack.
//
// registerServiceWorker() registers /sw.js (scope /) once the page has loaded and the browser is idle, so a
// return visit draws from the kept page and files before the network answers (the worker's rules are in
// crates/web/src/sw.js). Only over HTTPS: the dev server is plain HTTP and has no /sw.js. The script is checked
// for updates past the browser's cache, and again whenever the page comes back into view (a fixed worker should
// replace an older one at the first chance). Once registered, the page asks the server itself past the worker
// (/health) and, when that answers, asks the worker to do the same ('sentry-mate:check'): a worker whose own
// requests fail while the page's do not (a certificate the browser was told to accept may not hold for a worker's
// requests) lets go of the site, and the page then registers no worker for HOLD_MS and loads itself again past
// it. Offline the page reaches nothing, asks nothing, and the kept copy stays. It never throws and logs nothing.
// clearServiceWorker() drops everything the worker keeps, and what this browser noted of the account and its cars (call
// it on sign-out).

import { forgetAllOrients } from './orientstore.js';

export const SCRIPT = '/sw.js';
const PREFIX = 'sm-';
const REPLY_MS = 1000;
// the address the page and the worker both ask (crates/web/src/sw.js PROBE; the worker never answers it)
const PROBE = '/health';
// the message that asks the worker whether it reaches the server too (sw.js CHECK), and how long its reply may take
export const CHECK = 'sentry-mate:check';
const CHECK_MS = 15 * 1000;
// how long no worker is registered after one could not reach a server the page reached (localStorage: until when)
export const HOLD_KEY = 'sentrymate.sw-held-until';
const HOLD_MS = 24 * 60 * 60 * 1000;

function held(g) {
  try { return Number(g.localStorage?.getItem(HOLD_KEY)) > Date.now(); } catch { return false; }
}

function usable(g) {
  const nav = g.navigator;
  return !!(nav && nav.serviceWorker && g.isSecureContext && g.location && g.location.protocol === 'https:');
}

function idle(g, fn) {
  if (typeof g.requestIdleCallback === 'function') g.requestIdleCallback(fn, { timeout: 5000 });
  else g.setTimeout(fn, 1000);
}

/** Registers the worker after the page's first draw; resolves to the registration, or null. */
export function registerServiceWorker(g = globalThis) {
  if (!usable(g) || held(g)) return Promise.resolve(null);
  return new Promise((resolve) => {
    const go = () => idle(g, () => {
      // (the script is checked past the browser's own cache, imports too; each time the page comes back into view
      // as well: a phone resumes a tab or a home-screen app without loading it, and a fixed worker should not wait
      // for the next full load)
      g.navigator.serviceWorker.register(SCRIPT, { scope: '/', updateViaCache: 'none' }).then((reg) => {
        checkWhenShown(g, reg);
        // the page, the files it names and the ones this load fetched (its page module, fonts), kept now: this load
        // did not go through the worker yet; and each file that finishes loading past the worker later (one still
        // loading now, or asked for before the worker answers this page), as it comes in
        g.navigator.serviceWorker.ready.then((r) => {
          const tell = (files) => { if (r.active) r.active.postMessage({ type: 'sentry-mate:warm', files }); };
          tell(loadedFiles(g));
          watchLoaded(g, tell);
          if (r.active) checkReach(g, r.active);
        }, () => {});
        resolve(reg);
      }, () => resolve(null));
    });
    if (g.document && g.document.readyState !== 'complete') g.addEventListener('load', go, { once: true });
    else go();
  });
}

// Asks the browser to check the worker's script for an update each time the page comes back into view, at most
// once every UPDATE_GAP_MS; a failed check is quiet (the next one tries again).
const UPDATE_GAP_MS = 60 * 1000;
function checkWhenShown(g, reg) {
  const doc = g.document;
  if (!reg || typeof reg.update !== 'function' || !doc || typeof doc.addEventListener !== 'function') return;
  let last = Date.now();
  doc.addEventListener('visibilitychange', () => {
    if (doc.visibilityState !== 'visible' || Date.now() - last < UPDATE_GAP_MS) return;
    last = Date.now();
    try { Promise.resolve(reg.update()).catch(() => {}); } catch { /* no update */ }
  });
}

// The page reached the server past the worker: does the worker? One that cannot let go of the site; the page then
// holds off registering one and, when that worker answers it, loads itself again past it. Never rejects.
async function checkReach(g, worker) {
  try {
    if (typeof g.fetch !== 'function') return;
    try {
      await g.fetch(PROBE, { cache: 'no-store', credentials: 'same-origin' });
    } catch { return; } // the page reaches nothing either: offline, the kept copy is what it has
    const reply = await ask(worker, g, { type: CHECK }, CHECK_MS);
    if (!reply || reply.letGo !== true) return;
    try { g.localStorage?.setItem(HOLD_KEY, String(Date.now() + HOLD_MS)); } catch { /* storage off */ }
    if (g.navigator.serviceWorker.controller && typeof g.location.reload === 'function') g.location.reload();
  } catch { /* no check */ }
}

// the path of a resource entry that is one of this site's versioned files (/_v/...), else null
function versioned(g, e) {
  try {
    const u = new URL(e.name, g.location.href);
    return u.origin === g.location.origin && u.pathname.startsWith('/_v/') ? u.pathname : null;
  } catch { return null; }
}

// the versioned files this page loaded so far
function loadedFiles(g) {
  const out = new Set();
  try {
    for (const e of g.performance?.getEntriesByType?.('resource') || []) { const p = versioned(g, e); if (p) out.add(p); }
  } catch { /* no timing: the files the page names only */ }
  return [...out];
}

// tell(paths) for the versioned files that finish loading from now on without the worker answering them (a
// worker that answered one keeps it itself), a batch at a time when the browser is idle
function watchLoaded(g, tell) {
  if (typeof g.PerformanceObserver !== 'function') return;
  let batch = new Set();
  let due = false;
  try {
    new g.PerformanceObserver((list) => {
      for (const e of list.getEntries()) { const p = versioned(g, e); if (p && !(e.workerStart > 0)) batch.add(p); }
      if (due || !batch.size) return;
      due = true;
      idle(g, () => { due = false; const b = [...batch]; batch = new Set(); if (b.length) tell(b); });
    }).observe({ type: 'resource' });
  } catch { /* no observer: the files loaded so far only */ }
}

// posts `msg` to the worker; resolves to its reply, or undefined after `ms` (or with no MessageChannel)
function ask(worker, g, msg, ms = REPLY_MS) {
  if (typeof g.MessageChannel !== 'function') {
    worker.postMessage(msg);
    return Promise.resolve();
  }
  return new Promise((resolve) => {
    const ch = new g.MessageChannel();
    const done = (data) => { g.clearTimeout(t); ch.port1.close(); resolve(data); };
    const t = g.setTimeout(() => done(undefined), ms);
    ch.port1.onmessage = (ev) => done(ev && ev.data);
    worker.postMessage(msg, [ch.port2]);
  });
}

// what this browser notes of the account that was signed in: that it was (prefetch.js signedInHint), the ids of its
// cars (state.js: the one opened last, the main, pinned and ordered ones) and what it may control of each (the
// Instrument pack's core/control-access.js). The server says all of it again after a sign-in.
const ACCOUNT_KEYS = ['sentrymate.signed-in', 'sentrymate.last-car', 'sentrymate.car-prefs',
  'sentry-mate:control-access'];

/** Drops what the worker keeps (its memory and its caches) and this browser's notes of the account; never throws. */
export async function clearServiceWorker(g = globalThis) {
  for (const k of ACCOUNT_KEYS) { try { g.localStorage?.removeItem(k); } catch { /* storage off */ } }
  forgetAllOrients(g); // and the pack numbering kept under each car's id
  const tasks = [];
  const sw = g.navigator && g.navigator.serviceWorker;
  if (sw && sw.controller) {
    try { tasks.push(ask(sw.controller, g, { type: 'sentry-mate:clear' })); } catch { /* the caches below */ }
  }
  const store = g.caches;
  if (store && typeof store.keys === 'function') {
    tasks.push(store.keys().then((names) => Promise.all(names.filter((n) => n.startsWith(PREFIX)).map((n) => store.delete(n)))));
  }
  await Promise.all(tasks.map((p) => Promise.resolve(p).catch(() => {})));
}
