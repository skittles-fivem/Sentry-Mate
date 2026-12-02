// Sentry Mate · the service worker. The server serves it at /sw.js (crates/web/src/sw.rs), scope /. Every UI pack
// registers it (ui/shared/offline.js) once its first page is drawn.
//
// - The page (index.html: a GET navigation of this site that is no file, not /api/, /_v/ or /original): the kept
//   copy at once when there is one, while the network's copy is fetched behind it and kept for the next load.
//   The network first (the kept copy only when it fails) for a full load past the cache (the page's `?_fresh=`,
//   ui/shared/build.js reloadPage) and when the kept copy is of another build than the server was last seen to
//   run (X-Sentry-Mate-Build of any answer): after an update the page that runs is the new one.
// - The build: every answer from the network says which build the server runs, except a file under /_v/ (the
//   browser's own cache may answer it, with the build it was fetched from). Once one names another build than
//   the kept page's, the page the server sends now is kept in its place (so a server update neither leaves an old
//   page kept nor leaves the app without one offline; when the network gives none the old one stays, and the load
//   that finds it asks the network first). The page itself names its build too, and loads itself again once when it
//   was drawn from an older copy (ui/shared/build.js). When this worker replaces one that kept a page under other
//   cache names, it navigates no tab (one may hold a half-filled form): it tells every window with the message
//   { type: 'sentry-mate:updated' }, and each page decides for itself (ui/shared/build.js: one still starting loads
//   itself in full, a drawn or touched one loads its next page in full).
// - Files under /_v/<version>/: the kept copy first; they never change. Only an answer the server says is that
//   version's own file (`immutable`) is kept: an older version's address gives the current file, `no-cache`, which
//   is never kept under the old address. Once a new page names another version,
//   the files of older versions go. After the first page is drawn, the files the page names, and those it loaded
//   before this worker answered it (its page module, that module's parts, the fonts it drew with), are kept.
// - Other files of the site: the network; the kept copy only when the network fails.
// - API reads: the network first. The last JSON answer of each address is kept in this worker's memory only
//   (never on disk), at most MEMORY_ENTRIES answers and MEMORY_BYTES, each for MEMORY_AGE_MS; never one that says
//   `no-store`. A read with `X-Sentry-Mate-Stale-Ok: 1` gets the kept answer at once, with
//   `X-Sentry-Mate-Stale: <age in ms>`; so does any read while the network fails. A stale-ok read with no kept
//   answer joins the read of the same address under way (one sent without a tag), instead of asking again. The live
//   stream and every change go as they are.
// - Who is signed in and which pack they see: signing in or out, a change of preferences or packs, and any 401 on
//   a read drop the kept answers and the kept page; signing out drops the files too, and so does the message
//   { type: 'sentry-mate:clear' } from a page. /original and /original/off drop the kept page.
// - The account's time zone: the server groups a car's days in it, so a read of /me/preferences whose time_zone
//   is not the one the kept answers were read in (changed on another device, say) drops them before the page gets
//   it; the page's first reads after a reload then never get another zone's days, not even as a stale answer.

// v2: the copies kept before the build rules above go once (files of a newer build may be kept under an older
// version's address)
const SHELL = 'sm-shell-v2';
const ASSETS = 'sm-assets-v2';
const CURRENT = [SHELL, ASSETS];
// the one kept page, whatever address asked for it (every page address gets the same index.html)
const SHELL_KEY = '/';
const MEMORY_ENTRIES = 300;
const MEMORY_BYTES = 4 << 20;
const MEMORY_AGE_MS = 10 * 60 * 1000;
const STALE_OK = 'X-Sentry-Mate-Stale-Ok';
const STALE = 'X-Sentry-Mate-Stale';
const VERSIONED = /^\/_v\/([^/]+)\//;
// which build of the interface an answer is from (crates/web/src/packs/mod.rs BUILD_HEADER)
const BUILD = 'X-Sentry-Mate-Build';
// a full load past the cache (ui/shared/build.js FRESH_PARAM)
const FRESH = '_fresh';
// what the worker tells the windows when it replaces one that kept a page under other cache names
// (ui/shared/build.js WORKER_UPDATED)
const UPDATED = 'sentry-mate:updated';
// the build the server was last seen to run (null: no answer from the network yet since this worker started)
let serverBuild = null;

// url -> { body: ArrayBuffer, status, type, at }; in the order they were kept (the oldest first)
const memory = new Map();
let memoryBytes = 0;
// one more on every clear: work started before a clear keeps nothing
let generation = 0;
// the account's time zone the kept answers were read in (/me/preferences time_zone; null: Automatic), undefined
// before a read of the preferences was seen; one more `answersGen` each time the kept answers are dropped for it
const PREFS = '/api/v1/me/preferences';
let answersZone;
let answersGen = 0;

self.addEventListener('install', () => { self.skipWaiting(); });

self.addEventListener('activate', (event) => {
  event.waitUntil((async () => {
    const names = await caches.keys();
    // a page kept by an older worker (renamed caches): the tabs open now were drawn from it
    const handedOver = names.some((name) => name.startsWith('sm-shell-') && !CURRENT.includes(name));
    for (const name of names) if (!CURRENT.includes(name)) await caches.delete(name);
    await self.clients.claim();
    if (handedOver) await tellWindows();
  })());
});

// Tells the open windows that this worker replaced one that kept a page under the old cache names (the page each was
// drawn from, and the files kept for it, went with those caches). The worker never loads a tab itself: whether the
// tab was the one the update was found by, whether its page is drawn, and whether the person typed in it are things
// only the page knows (a background tab's load, or the browser's own update check, finds an update as well). Each
// page decides (ui/shared/build.js workerUpdated): one still starting loads itself in full, past the cache; a
// drawn or touched one keeps what it shows and loads its next page in full. A page of the older rules does not
// listen and stays as it is (its own build check loads its next page in full).
async function tellWindows() {
  let tabs = [];
  try { tabs = await self.clients.matchAll({ type: 'window' }); } catch { /* none */ }
  for (const tab of tabs) {
    try { tab.postMessage({ type: UPDATED }); } catch { /* a tab that is gone */ }
  }
}

self.addEventListener('message', (event) => {
  const type = event.data && event.data.type;
  const reply = () => { if (event.ports && event.ports[0]) event.ports[0].postMessage({ type: `${type}:done` }); };
  if (type === 'sentry-mate:clear') event.waitUntil(clear({ files: true }).then(reply, reply));
  else if (type === 'sentry-mate:warm') event.waitUntil(warm(event.data.files).then(reply, reply));
});

self.addEventListener('fetch', (event) => {
  const req = event.request;
  const url = new URL(req.url);
  if (url.origin !== self.location.origin) return;
  const path = url.pathname;
  if (path === '/api' || path.startsWith('/api/')) return api(event, req, path, url);
  if (req.method !== 'GET' || req.headers.has('range') || path === '/sw.js') return;
  if (path === '/original' || path === '/original/off') {
    event.respondWith(clear({ files: false }).then(() => fetch(req)));
    return;
  }
  if (VERSIONED.test(path)) return event.respondWith(asset(event, req, url));
  const last = path.slice(path.lastIndexOf('/') + 1);
  if (req.mode === 'navigate' && !last.includes('.')) return event.respondWith(shell(event, req));
  if (last.includes('.')) return event.respondWith(file(event, req, url));
});

/* ------------------------------------------------------------------ the page */

async function shell(event, req) {
  const gen = generation;
  let kept = null;
  try { kept = await (await caches.open(SHELL)).match(SHELL_KEY); } catch { /* no cache: the network */ }
  // With nothing kept the page goes to the network as it is, and is not kept from here: a navigation from another
  // site carries no session cookie (SameSite=Strict), so its answer may be the signed-out page. The page keeps
  // itself once it runs (the 'sentry-mate:warm' message, a request of this site's own).
  if (!kept) return fetch(req).then((res) => { noteBuild(event, res); return res; });
  // a full load past the cache, or a kept page of another build than the server runs: the network first
  const keptBuild = kept.headers.get(BUILD);
  const fresh = new URL(req.url).searchParams.has(FRESH);
  const other = serverBuild !== null && keptBuild !== null && keptBuild !== serverBuild;
  // the refresh of the kept page is this worker's own request, so it carries the session cookie
  const network = fetch(req.url, { credentials: 'same-origin', cache: 'no-cache', redirect: 'manual' });
  // (the build is noted once the refresh is kept: the kept page it drops is never the one just kept)
  const refresh = (served) => network.then(async (res) => { await keepShell(res, gen, served); noteBuild(event, res); }, () => {});
  if (fresh || other) {
    event.waitUntil(refresh(null).catch(() => {}));
    try {
      const res = await fetch(req);
      // the server failing: the kept page, as offline
      return res.status >= 500 ? kept : res;
    } catch {
      return kept; // offline: the kept page
    }
  }
  event.waitUntil(refresh(kept.clone()).catch(() => {}));
  return kept;
}

// An answer from the network: the build the server runs. Another one than seen before replaces the kept page when it
// is of another build, with the page the server sends now (the refresh under way may already have kept the new one,
// which stays). The old page is never dropped without one in its place, or the app would not open offline until the
// next load; when the network gives none, the old one stays (the load that finds it asks the network first).
function noteBuild(event, res) {
  const b = res && res.headers && res.headers.get(BUILD);
  if (!b || b === serverBuild) return;
  serverBuild = b;
  const gen = generation;
  const swap = (async () => {
    const cache = await caches.open(SHELL);
    const kept = await cache.match(SHELL_KEY);
    const was = kept && kept.headers.get(BUILD);
    if (!was || was === serverBuild) return;
    let page = null;
    try { page = await fetch('/', { credentials: 'same-origin', cache: 'no-cache', redirect: 'manual' }); } catch { return; }
    // (the old page's files stay: the tab it drew still loads them)
    await keepShell(page, gen, kept);
  })().catch(() => {});
  try { event.waitUntil(swap); } catch { /* the event is over: the work still runs while the worker does */ }
}

// Keeps a page answer for the next load, then drops the files of versions the pages no longer name (the one the
// page just answered from the cache still loads its files from there).
async function keepShell(res, gen, served) {
  if (res.status !== 200 || res.redirected || res.type !== 'basic') return;
  if (!(res.headers.get('content-type') || '').startsWith('text/html')) return;
  if (/no-store/i.test(res.headers.get('cache-control') || '')) return;
  const text = await res.clone().text();
  if (gen !== generation) return;
  await (await caches.open(SHELL)).put(SHELL_KEY, res);
  const version = versionOf(text);
  if (!version) return;
  const keep = [version];
  if (served) keep.push(versionOf(await served.text()));
  await prune(keep);
}

function versionOf(html) {
  const m = /["']\/_v\/([A-Za-z0-9_-]+)\//.exec(html || '');
  return m ? m[1] : null;
}

async function prune(keep) {
  const cache = await caches.open(ASSETS);
  for (const r of await cache.keys()) {
    const m = VERSIONED.exec(new URL(r.url).pathname);
    if (m && !keep.includes(m[1])) await cache.delete(r);
  }
}

/* ------------------------------------------------------------------ files */

async function asset(event, req, url) {
  const key = url.origin + url.pathname;
  try {
    const hit = await (await caches.open(ASSETS)).match(key);
    if (hit) return hit;
  } catch { /* no cache: the network */ }
  const gen = generation;
  // (no noteBuild here: the browser's own cache may answer an immutable file, and that answer names the build it
  // was first fetched from, not the one the server runs now)
  const res = await fetch(req);
  if (lasting(res)) event.waitUntil(keepFile(key, res.clone(), gen));
  return res;
}

async function file(event, req, url) {
  const key = url.origin + url.pathname;
  const gen = generation;
  try {
    const res = await fetch(req);
    noteBuild(event, res);
    if (keepable(res)) event.waitUntil(keepFile(key, res.clone(), gen));
    return res;
  } catch (err) {
    const hit = await caches.open(ASSETS).then((c) => c.match(key), () => null);
    if (hit) return hit;
    throw err;
  }
}

function keepable(res) {
  return res.status === 200 && res.type === 'basic' && !/no-store/i.test(res.headers.get('cache-control') || '');
}

// a file under /_v/<version>/ that is that version's own (the server says it never changes): an older version's
// address answers with the current file, `no-cache`, and that is never kept under the old address
function lasting(res) {
  return keepable(res) && /\bimmutable\b/i.test(res.headers.get('cache-control') || '');
}

async function keepFile(key, res, gen) {
  try {
    const cache = await caches.open(ASSETS);
    if (gen === generation) await cache.put(key, res);
  } catch { /* full: the network next time */ }
}

// The page and the files it names, fetched and kept once the page has drawn (the first visit loads them before
// this worker answers anything), and the files of this version the page says it loaded before (`files`: paths;
// they never change, so the browser's own cache answers these fetches): without them the next visit's page module
// and fonts came from the network.
const WARM_FILES = 200;
const WARM_AT_ONCE = 6;
const warming = new Set(); // the files a warm-up is fetching now
async function warm(files) {
  const gen = generation;
  let page = await (await caches.open(SHELL)).match(SHELL_KEY);
  if (!page) {
    const res = await fetch('/', { credentials: 'same-origin' });
    await keepShell(res.clone(), gen, null);
    page = res;
  }
  const html = await page.text();
  const version = versionOf(html);
  if (!version) return;
  const cache = await caches.open(ASSETS);
  const want = new Set();
  for (const m of html.matchAll(/(?:href|src)="(\/_v\/[^"]+)"/g)) {
    if (m[1].startsWith(`/_v/${version}/`)) want.add(m[1]);
  }
  for (const f of Array.isArray(files) ? files.slice(0, WARM_FILES) : []) {
    if (typeof f === 'string' && f.startsWith(`/_v/${version}/`) && !/[?#]|\.\./.test(f)) want.add(f);
  }
  // a few at a time (one after another, each a round trip, the next visit came before the last were kept), and
  // never a file another warm-up is fetching already (the page tells this worker its files in batches)
  const list = [...want];
  const one = async () => {
    for (let path = list.shift(); path !== undefined; path = list.shift()) {
      const key = self.location.origin + path;
      if (gen !== generation) return;
      if (warming.has(key) || (await cache.match(key))) continue;
      warming.add(key);
      try {
        const res = await fetch(key, { credentials: 'same-origin' });
        if (lasting(res)) await keepFile(key, res, gen);
      } catch { /* offline: next time */ } finally { warming.delete(key); }
    }
  };
  await Promise.all(Array.from({ length: WARM_AT_ONCE }, one));
}

/* ------------------------------------------------------------------ the API */

// Changes that change who is signed in, what they see or which pack they get.
function changesWho(path) {
  return path === '/api/v1/session' || path.startsWith('/api/v1/session/') || path === '/api/v1/setup'
    || path === '/api/v1/me/preferences' || path === '/api/v1/ui-packs' || path.startsWith('/api/v1/ui-packs/');
}

function api(event, req, path, url) {
  if (path === '/api/v1/events' || path.startsWith('/api/v1/events/')) return; // the live stream
  if (req.method !== 'GET') {
    if (!changesWho(path)) return;
    const out = req.method === 'DELETE' && path === '/api/v1/session';
    // dropped before (no read started now is kept) and again once the server has answered
    event.respondWith(clear({ files: out }).then(() => fetch(req)).then(
      (res) => clear({ files: out }).then(() => res),
      (err) => clear({ files: out }).then(() => { throw err; })));
    return;
  }
  if ((req.headers.get('accept') || '').includes('text/event-stream')) return;
  event.respondWith(read(event, req, url.href, path));
}

// The preferences as read: another time zone than the kept answers were read in drops them (and what is being read
// now keeps nothing), before the page has the preferences and asks for anything in that zone.
async function noteZone(res) {
  let zone;
  try { zone = (await res.clone().json())?.time_zone ?? null; } catch { return; }
  if (zone === answersZone) return;
  answersZone = zone;
  answersGen += 1;
  memory.clear();
  memoryBytes = 0;
}

// the network reads under way that a stale-ok read may join: url -> { joiners: [{ resolve, reject }] }. Only reads
// sent without a tag (an answer to one is never a 304 that the joiner could not read).
const underway = new Map();

async function read(event, req, key, path) {
  if (req.headers.get(STALE_OK) === '1') {
    const e = recall(key);
    if (e) return stale(e);
    // nothing kept: the read of the same address under way answers this one too (the page asks with stale-ok when
    // its own read is slow; a second request to the server would only make both slower)
    const w = underway.get(key);
    if (w) return new Promise((resolve, reject) => w.joiners.push({ resolve, reject }));
  }
  const gen = generation, zgen = answersGen;
  const mine = req.headers.has('if-none-match') || underway.has(key) ? null : { joiners: [] };
  if (mine) underway.set(key, mine);
  const done = () => { if (mine && underway.get(key) === mine) underway.delete(key); };
  let res;
  try {
    res = await fetch(req);
  } catch (err) {
    done();
    for (const j of mine?.joiners || []) j.reject(err);
    const e = recall(key);
    if (e) return stale(e);
    throw err;
  }
  done();
  noteBuild(event, res);
  // each joiner gets its own copy, taken before the page reads this one
  for (const j of mine?.joiners || []) j.resolve(res.clone());
  if (res.status === 401) {
    await clear({ files: false });
    return res;
  }
  if (res.ok && path === PREFS) await noteZone(res);
  // (the preferences themselves are of the zone they name)
  if (res.ok) event.waitUntil(remember(key, res.clone(), gen, path === PREFS ? answersGen : zgen).catch(() => {}));
  return res;
}

async function remember(key, res, gen, zgen) {
  const type = res.headers.get('content-type') || '';
  if (!/^application\/([\w.-]+\+)?json/i.test(type)) return;
  if (/no-store/i.test(res.headers.get('cache-control') || '')) return;
  const body = await res.arrayBuffer();
  if (gen !== generation || zgen !== answersGen || body.byteLength > MEMORY_BYTES) return;
  forget(key);
  memory.set(key, { body, status: res.status, type, at: Date.now() });
  memoryBytes += body.byteLength;
  const now = Date.now();
  for (const [k, e] of memory) {
    if (memory.size <= MEMORY_ENTRIES && memoryBytes <= MEMORY_BYTES && now - e.at <= MEMORY_AGE_MS) break;
    forget(k);
  }
}

function recall(key) {
  const e = memory.get(key);
  if (!e) return null;
  if (Date.now() - e.at > MEMORY_AGE_MS) {
    forget(key);
    return null;
  }
  return e;
}

function forget(key) {
  const e = memory.get(key);
  if (!e) return;
  memoryBytes -= e.body.byteLength;
  memory.delete(key);
}

function stale(e) {
  const headers = { 'Content-Type': e.type, 'Cache-Control': 'no-store' };
  headers[STALE] = String(Math.max(0, Date.now() - e.at));
  return new Response(e.body.slice(0), { status: e.status, headers });
}

/* ------------------------------------------------------------------ clearing */

async function clear({ files }) {
  generation += 1;
  memory.clear();
  memoryBytes = 0;
  try {
    await caches.delete(SHELL);
    if (files) await caches.delete(ASSETS);
  } catch { /* nothing kept */ }
}
