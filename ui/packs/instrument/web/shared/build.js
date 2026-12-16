// Sentry Mate shared module: build.js (which build of the interface the server runs, and loading a page's files
// across an update).
// Canonical source: ui/shared/build.js. ui/tools/sync_shared.py copies it into each pack's web/shared/;
// edit it here, never in a pack.
//
// Every answer of the server carries X-Sentry-Mate-Build: a short hash of the UI packs it serves, which changes
// with a new image. api.js hands each API answer's value to observeBuild(); watchBuild() also asks /health when
// the tab comes back into view and every few minutes. The build this tab loaded is the one its page names
// (<meta name="sentry-mate-build">, which the server puts in index.html); a page without it takes the first value
// an answer gives.
//
// A page drawn from a copy kept from before an update (the service worker draws its kept page at once and fetches
// the new one behind it) is the old build while the server already runs the new one. While the tab is starting
// (before its first page is drawn, nothing clicked or typed, at most START_MS), the first answer that names another
// build loads the address in full once, past the cache (FRESH_PARAM: the service worker then asks the network
// first), so the new interface runs. A load for the same two builds is not made again within RELOAD_WINDOW_MS
// (sessionStorage): a copy that stays old (a proxy's cache, say) never makes the tab load again and again; without
// storage the tab can't tell, and loads nothing by itself. The same guard holds for the first page the router loads
// while the tab is still starting (that load comes after the first API answers, so it would send a copy that stays
// old round again); once the first page is drawn or the person did something, the next page (loadPage, below) is
// loaded in full once per click, with or without storage, and never imported into the old page.
//
// When a new service worker takes over from one that kept its page under other cache names, it navigates no tab
// itself: it posts WORKER_UPDATED to each window, and the page decides here (workerUpdated): one still starting loads
// its address in full once, past the cache (its page and files were the old worker's); a page that is drawn, or
// that the person touched, keeps what it shows (a form may be half filled), and its next page (loadPage) loads in full.
//
// A tab open across an update still has the old modules in memory, and a page module it imports now comes from
// the new build: the two may not fit (an export that moved). So the routers load a page with loadPage():
//   - once the build changed (the last answer older than 30 s: asked first), the next page is not imported: the tab loads the target address in full (the same
//     address, so nothing is lost);
//   - a page module (or its style sheet) that fails to load is tried once more the same way, with a full load of
//     the address that skips the cache;
//   - only when that fails too does loadPage throw pageFailedError() (code page_failed): "Sentry Mate was updated
//     or a file could not load", with a Reload button (PAGE_FAILED). It is not "No answer from the server", which
//     is for requests that got no answer;
//   - a file that fails while the server gives no answer at all (a restart, the network gone: /health is asked) is
//     that: serverAwayError() (status 0, code network), with no full load. A full load then would put the browser's
//     own error page where the app was, and the app could not come back by itself.

export const BUILD_HEADER = 'X-Sentry-Mate-Build';
/** What a page that could not load says: a title, a line, and the button that reloads (reloadPage). */
export const PAGE_FAILED = Object.freeze({
  code: 'page_failed',
  title: 'Sentry Mate was updated or a file could not load',
  text: 'Reload to load this page again with the current version.',
  action: 'Reload',
});

// the query parameter of a full load that skips the cache; taken off the address again as soon as the page loads
export const FRESH_PARAM = '_fresh';
const RETRY_KEY = 'sentrymate.page-retry';
const RETRY_WINDOW_MS = 60000;
const CHECK_EVERY_MS = 5 * 60000;
// a page asked for when the last answer is older than this checks the build first (at most CHECK_WAIT_MS)
const STALE_MS = 30000;
const CHECK_WAIT_MS = 1500;
// how long /health may take to answer before a page file that failed counts as "the server is away"
const AWAY_AFTER_MS = 4000;
/** The <meta> of index.html that names the build the page is. */
export const BUILD_META = 'sentry-mate-build';
/** The message a new service worker posts to every window when it replaces one with other cache names (crates/web/src/sw.js). */
export const WORKER_UPDATED = 'sentry-mate:updated';
// a tab is starting for at most this long after it loaded (see the notes at the top)
const START_MS = 20000;
// a load for another build is made once per pair of builds within this
const BUILD_RELOAD_KEY = 'sentrymate.build-reload';
const RELOAD_WINDOW_MS = 60000;

// the build this page names, else null
function pageBuild() {
  try {
    const v = globalThis.document?.querySelector?.(`meta[name="${BUILD_META}"]`)?.getAttribute?.('content');
    return typeof v === 'string' && v.trim() ? v.trim() : null;
  } catch { return null; }
}

let loaded = pageBuild(), latest = null, seenAt = 0;
// whether `loaded` is the page's own build (else the first answer's)
const named = loaded !== null;
let started = false;
// the address a starting tab is loading in full by itself, and since when: the page the router asks for meanwhile is
// that same load, not a second one
let leavingFor = null, leavingAt = 0;
const LEAVING_MS = 5000;
function leave() {
  started = true;
  const href = globalThis.location?.href;
  if (href) { leavingFor = placeKey(href); leavingAt = Date.now(); }
  reloadPage();
}

/** The tab's first page is drawn: from now on a new build waits for the next page (loadPage), it never reloads the page shown. */
export function firstPageDrawn() { started = true; }

(function watchStart() {
  const doc = globalThis.document;
  if (!doc || typeof doc.addEventListener !== 'function') return;
  // the person did something: a load now could lose it
  for (const type of ['pointerdown', 'keydown']) doc.addEventListener(type, firstPageDrawn, { capture: true, once: true });
})();

// whether the service worker said (after this page was drawn or touched) that it replaced the one that kept this
// page: the next page loads in full
let workerReplaced = false;

/**
 * The service worker that took over from one that kept a page under other cache names said so. A tab still
 * starting (nothing drawn, nothing clicked or typed) loads its address in full once, past the cache; any other tab
 * stays as it is and loads its next page in full (loadPage).
 */
export function workerUpdated() {
  if (starting()) {
    leave();
  } else {
    workerReplaced = true;
  }
}

(function watchWorker() {
  const sw = globalThis.navigator?.serviceWorker;
  if (!sw || typeof sw.addEventListener !== 'function') return;
  sw.addEventListener('message', (event) => { if (event?.data?.type === WORKER_UPDATED) workerUpdated(); });
})();

function starting() {
  if (started) return false;
  const now = globalThis.performance?.now?.();
  return typeof now === 'number' && now < START_MS;
}

/** Feed the X-Sentry-Mate-Build value of an answer (null or '' is ignored). */
export function observeBuild(value) {
  if (typeof value !== 'string') return;
  const v = value.trim();
  if (!v) return;
  if (loaded === null) loaded = v;
  latest = v;
  seenAt = Date.now();
  // a page from a copy kept from another build, still starting: load it in full once, now
  if (named && latest !== loaded && starting() && mayLoadForBuild()) {
    leave();
  }
}

/**
 * Whether the tab may load its address in full by itself, while starting (on the first answer, or for the first page the router loads), for the build the server runs now. A page that took its build from
 * an answer always may (its next document learns the build again). A page that names its own build may once per
 * pair of builds within RELOAD_WINDOW_MS, and not at all without storage: a document that comes back the same old
 * build never loads again and again.
 */
function mayLoadForBuild() {
  if (!named) return true;
  const st = storage();
  if (!st) return false;
  try {
    const prev = JSON.parse(st.getItem(BUILD_RELOAD_KEY) || 'null');
    if (prev && prev.from === loaded && prev.to === latest && Date.now() - prev.at < RELOAD_WINDOW_MS) return false;
    st.setItem(BUILD_RELOAD_KEY, JSON.stringify({ from: loaded, to: latest, at: Date.now() }));
    return true;
  } catch { return false; }
}

/** True once an answer named another build than the first one this tab saw. */
export const buildChanged = () => loaded !== null && latest !== null && latest !== loaded;
/** The build this tab loaded, and the one the server runs now (null until an answer said). */
export const loadedBuild = () => loaded;
export const serverBuild = () => latest;

/** Ask the server which build it runs (GET /health: no sign-in, no body). Never rejects. */
export function checkBuild({ fetch = globalThis.fetch } = {}) {
  if (typeof fetch !== 'function') return Promise.resolve(latest);
  return Promise.resolve()
    .then(() => fetch('/health', { cache: 'no-store', credentials: 'same-origin' }))
    .then((res) => { observeBuild(res?.headers?.get?.(BUILD_HEADER)); return latest; }, () => latest);
}

let watching = false;
/** Check the build when the tab comes back into view, and every few minutes while it is shown. Once per tab. */
export function watchBuild({ everyMs = CHECK_EVERY_MS } = {}) {
  const doc = globalThis.document;
  if (watching || !doc || typeof doc.addEventListener !== 'function') return;
  watching = true;
  doc.addEventListener('visibilitychange', () => { if (doc.visibilityState === 'visible') checkBuild(); });
  setInterval(() => { if (doc.visibilityState !== 'hidden') checkBuild(); }, everyMs);
}

/** The error a page that could not load shows (status 0, code page_failed); `cause` is what failed. */
export function pageFailedError(cause = null) {
  const e = new Error(PAGE_FAILED.title + '.');
  e.name = 'PageLoadError';
  e.status = 0;
  e.code = PAGE_FAILED.code;
  e.reload = true;
  if (cause) e.cause = cause;
  return e;
}
export const isPageFailed = (e) => !!e && e.code === PAGE_FAILED.code;

/** The error of a page whose files could not load because the server gives no answer (status 0, code network, as a request's). */
export function serverAwayError(cause = null) {
  const e = new Error('Could not reach the server.');
  e.name = 'PageLoadError';
  e.status = 0;
  e.code = 'network';
  if (cause) e.cause = cause;
  return e;
}

/** Does the server answer at all? GET /health; any answer counts, none within `waitMs` does not. Never rejects. */
function serverAnswers(fetch, waitMs) {
  if (typeof fetch !== 'function') return Promise.resolve(true); // nothing to ask with: go on as if it does
  let timer = null;
  const late = new Promise((r) => { timer = setTimeout(() => r(false), waitMs); });
  const asked = Promise.resolve()
    .then(() => fetch('/health', { cache: 'no-store', credentials: 'same-origin' }))
    .then((res) => { observeBuild(res?.headers?.get?.(BUILD_HEADER)); return true; }, () => false);
  return Promise.race([asked, late]).finally(() => clearTimeout(timer));
}

// the address without FRESH_PARAM and the fragment: what a retry is remembered by
function placeKey(href) {
  const u = new URL(href, globalThis.location?.href);
  u.searchParams.delete(FRESH_PARAM);
  return u.pathname + u.search;
}

function storage() {
  try { return globalThis.sessionStorage || null; } catch { return null; }
}

/** Load `href` (default: this address) in full, past the cache. The history entry is the same one. */
export function reloadPage(href = globalThis.location?.href) {
  const loc = globalThis.location;
  if (!loc || !href) return;
  const u = new URL(href, loc.href);
  u.searchParams.set(FRESH_PARAM, Date.now().toString(36));
  loc.replace(u.href);
}

const never = () => new Promise(() => {});

/**
 * Load a page's files: `load()` imports the module (and waits for its style sheet) and resolves with the module.
 * See the notes at the top: after an update the tab loads `href` in full instead (the promise then never settles,
 * the tab is going away); a failure is tried once more with a full load; a second failure throws
 * pageFailedError(); a failure while the server gives no answer throws serverAwayError() and loads nothing.
 */
export async function loadPage(load, { href = globalThis.location?.href, fetch = globalThis.fetch, awayAfterMs = AWAY_AFTER_MS } = {}) {
  watchBuild();
  // a tab that heard nothing from the server for a while asks first (the update may have come in the meantime)
  if (latest !== null && Date.now() - seenAt > STALE_MS) await Promise.race([checkBuild(), new Promise((r) => setTimeout(r, CHECK_WAIT_MS))]);
  if (href && leavingFor === placeKey(href) && Date.now() - leavingAt < LEAVING_MS) return never();
  if ((buildChanged() || workerReplaced) && href && (!starting() || mayLoadForBuild())) { reloadPage(href); return never(); }
  return Promise.resolve().then(load).then((mod) => {
    const st = storage();
    try { if (st?.getItem(RETRY_KEY)) st.removeItem(RETRY_KEY); } catch { /* no storage: nothing to forget */ }
    return mod;
  }, async (err) => {
    // no answer from the server: say that and stay (the page's Try again loads it once the server is back)
    if (!(await serverAnswers(fetch, awayAfterMs))) throw serverAwayError(err);
    const st = storage();
    const key = href ? placeKey(href) : null;
    let tried = true; // without storage the tab can't tell it already tried: no second load, no loop
    try {
      const prev = JSON.parse(st?.getItem(RETRY_KEY) || 'null');
      tried = !st || !key || (prev && prev.key === key && Date.now() - prev.at < RETRY_WINDOW_MS);
      if (!tried) st.setItem(RETRY_KEY, JSON.stringify({ key, at: Date.now() }));
      else st?.removeItem(RETRY_KEY);
    } catch { tried = true; }
    if (!tried) {
      console.warn('A page file did not load; loading the address in full once more.', err);
      reloadPage(href);
      return never();
    }
    throw pageFailedError(err);
  });
}

// a full load past the cache came with FRESH_PARAM: take it off the address before the router reads it
(function dropFreshParam() {
  const loc = globalThis.location, hist = globalThis.history;
  if (!loc || !hist || typeof hist.replaceState !== 'function') return;
  try {
    const u = new URL(loc.href);
    if (!u.searchParams.has(FRESH_PARAM)) return;
    u.searchParams.delete(FRESH_PARAM);
    hist.replaceState(hist.state, '', u.pathname + u.search + u.hash);
  } catch { /* an address that can't be read: leave it */ }
})();
