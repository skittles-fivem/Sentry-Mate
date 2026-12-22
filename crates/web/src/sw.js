// Sentry Mate Â· the service worker. The server serves it at /sw.js (crates/web/src/sw.rs), scope /. Every UI pack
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
//   is never kept under the old address. After the first page is drawn, the files the page names, and those it loaded
//   before this worker answered it (its page module, that module's parts, the fonts it drew with), are kept.
// - After an update every file has a new address, though most are the same bytes. A file not kept under the new
//   version but kept under an older one is asked for with the kept one's tag (a hash of its bytes, from the server):
//   a 304 says the bytes are the same, and the kept ones answer under the new address; anything else is the new file
//   (carried()). Once a page of the new version has drawn, the other files kept of older versions are taken over the
//   same way, and the older versions go (warm()). When an answer names a new build while a tab is open, its files are
//   taken over FILL_AFTER_MS later, so the next page, a full load, finds them kept; the open tab's own files stay.
// - Other files of the site: the network; the kept copy only when the network fails.
// - API reads: the network first. The last JSON answer of each address is kept in this worker's memory only
//   (never on disk), at most MEMORY_ENTRIES answers and MEMORY_BYTES, each for MEMORY_AGE_MS; never one that says
//   `no-store`. A read with `X-Sentry-Mate-Stale-Ok: 1` gets the kept answer at once, with
//   `X-Sentry-Mate-Stale: <age in ms>`; so does any read while the network fails. A stale-ok read with no kept
//   answer joins the read of the same address under way (one sent without a tag), instead of asking again. A period
//   that ends now is another address each time: a stale-ok read of one gets the last answer of the same read whose
//   period ended a moment before (similar()), with the address it was for in `X-Sentry-Mate-Stale-For`. The live
//   stream and every change go as they are, and so does the answer of a read that is not to be kept (a download, a
//   picture, a map tile): no copy of it is made, which the browser would hold here until its last byte (mayKeep()).
// - Who is signed in and which pack they see: signing in or out, a change of preferences or packs, and any 401 on
//   a read drop the kept answers and the kept page; signing out drops the files too, and so does the message
//   { type: 'sentry-mate:clear' } from a page. /original and /original/off drop the kept page. A change of the car
//   opened last alone (lastCarOnly()) drops nothing: no kept answer and no page depends on it.
// - The account's time zone: the server groups a car's days in it, so a read of /me/preferences whose time_zone
//   is not the one the kept answers were read in (changed on another device, say) drops them before the page gets
//   it; the page's first reads after a reload then never get another zone's days, not even as a stale answer.
// - A navigation always ends in an answer (navigation()): the network's, the kept page, or a short page of this
//   worker's own; never a failed respondWith, which the browser shows as "This site can't be reached"
//   (ERR_FAILED) with no way past the worker. When this worker's own request for a navigation fails and no page is
//   kept, it lets go of the site (letGo()): it drops every sm- cache and unregisters itself, then answers a page
//   that says so and loads the address again. That load goes past it to the network, where the browser shows its
//   own certificate warning or error if there is one. With a page kept, a failed request never drops it: offline
//   the kept page is drawn, as many times as it takes (a page of this worker's own that tries again for an address
//   the kept page does not cover). A load that asks the network first takes the kept page after NETWORK_MS when
//   the network has not answered.
// - Reaching the server: offline and a server this worker cannot reach look the same from here. The page tells
//   them apart (ui/shared/offline.js): once it reached the server itself past this worker (PROBE, which this worker
//   never answers), it sends { type: 'sentry-mate:check' }, and this worker asks the same address. When its own
//   request fails while the page's got an answer (a certificate the browser was told to accept may not hold for a
//   worker's own requests), it lets go of the site and replies { letGo: true }: the page then holds off registering
//   a worker for a while and loads itself again past this one.
// - /sw-reset: the server's reset (Clear-Site-Data, crates/web/src/sw.rs) goes to the network as it is, and this
//   worker lets go of the site as well (for a browser that does not honour that header).

// v2: the copies kept before the build rules above go once (files of a newer build may be kept under an older
// version's address)
const SHELL = 'sm-shell-v2';
const ASSETS = 'sm-assets-v2';
const CURRENT = [SHELL, ASSETS];
// the address the page and this worker both ask to tell offline from a server only this worker cannot reach
// (check()); this worker never answers it, so the page's request goes past it
const PROBE = '/health';
// the page's message once it reached PROBE itself (ui/shared/offline.js CHECK)
const CHECK = 'sentry-mate:check';
// how long a load that asks the network first waits before it takes the kept page
const NETWORK_MS = 8000;
// the server's reset of this browser's copy of the site (crates/web/src/sw.rs RESET)
const RESET = '/sw-reset';
// on this worker's own page (navigation()): `reset` when it let go of the site, `unreachable` when it did not
const WORKER_PAGE = 'X-Sentry-Mate-Worker';
// the one kept page, whatever address asked for it (every page address gets the same index.html)
const SHELL_KEY = '/';
const MEMORY_ENTRIES = 300;
const MEMORY_BYTES = 4 << 20;
const MEMORY_AGE_MS = 10 * 60 * 1000;
const STALE_OK = 'X-Sentry-Mate-Stale-Ok';
const STALE = 'X-Sentry-Mate-Stale';
const STALE_FOR = 'X-Sentry-Mate-Stale-For';
// a period that ends at most this far from now ends now (ui/shared/api.js similar())
const PERIOD_NOW_MS = 2 * 60 * 1000;
// after an update noticed while a tab is open: how long until the new build's files are fetched (a tab still
// starting loads itself again at once, and that load goes first)
const FILL_AFTER_MS = 5000;
// the server's clock on every answer of the API (crates/web/src/policy.rs NOW_HEADER)
const NOW = 'X-Sentry-Mate-Now-Ms';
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

// url -> { body: ArrayBuffer, status, type, at, server, period }, `server` the server's time at `at` (null: not told), `period` periodOf() of the address; in the order they were kept (the oldest first)
const memory = new Map();
let memoryBytes = 0;
// periodOf().rest -> the url of the last answer kept of that read
const byPeriod = new Map();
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
  const reply = (more) => {
    if (event.ports && event.ports[0]) event.ports[0].postMessage({ type: `${type}:done`, ...(more || {}) });
  };
  if (type === 'sentry-mate:clear') event.waitUntil(clear({ files: true }).then(() => reply(), () => reply()));
  else if (type === 'sentry-mate:warm') event.waitUntil(warm(event.data.files).then(() => reply(), () => reply()));
  else if (type === CHECK) event.waitUntil(check().then((gone) => reply({ letGo: gone }), () => reply()));
});

self.addEventListener('fetch', (event) => {
  const req = event.request;
  const url = new URL(req.url);
  if (url.origin !== self.location.origin) return;
  const path = url.pathname;
  if (path === '/api' || path.startsWith('/api/')) return api(event, req, path, url);
  if (req.method !== 'GET' || req.headers.has('range') || path === '/sw.js') return;
  // the page's own check that it reaches the server (check()): past this worker
  if (path === PROBE) return;
  // the server's reset: to the network as it is (Clear-Site-Data), and this worker lets go of the site itself too
  if (path === RESET) return event.waitUntil(letGo());
  // a navigation always ends in an answer; anything else as the work gives it
  const answer = (work) => (req.mode === 'navigate' ? navigation(event, work) : event.respondWith(work()));
  if (path === '/original' || path === '/original/off') return answer(() => clear({ files: false }).then(() => fetch(req)));
  if (VERSIONED.test(path)) return answer(() => asset(event, req, url));
  const last = path.slice(path.lastIndexOf('/') + 1);
  if (req.mode === 'navigate' && !last.includes('.')) return answer(() => shell(event, req));
  if (last.includes('.')) return answer(() => file(event, req, url));
});

/* ------------------------------------------------------------------ never stranded */

// Answers a navigation with what `work` gives, or with this worker's own page when that fails or is no answer a
// navigation can take (the browser would show "This site can't be reached", and nothing could get past this
// worker: its own update check needs the same network).
function navigation(event, work) {
  event.respondWith((async () => {
    try {
      const res = await work();
      if (takes(res)) return res;
    } catch { /* below */ }
    return stranded();
  })());
}

// whether a navigation can take this answer: a redirected or opaque answer, or an error, it cannot
function takes(res) {
  return !!res && typeof res.status === 'number' && !res.redirected && res.type !== 'error' && res.type !== 'opaque';
}

// The navigation got no answer. With no page kept this worker lets go of the site (nothing kept is lost), and the
// page it answers loads the address again past it. With a page kept it never does (offline looks the same from
// here, and the kept copy is what opens the app offline): that page tries again through it. A server only this
// worker cannot reach is told apart by the page itself (check()).
async function stranded() {
  let kept = null;
  try { kept = await (await caches.open(SHELL)).match(SHELL_KEY); } catch { /* none */ }
  if (!kept) await letGo();
  return ownPage(!kept);
}

// The page reached PROBE past this worker and asks whether this worker does too. When this worker's own request
// fails now, its requests cannot reach a server the browser can, and it lets go of the site (true). Offline the
// page reaches nothing and never asks, so the kept copy stays. Any answer, even an error status, is the server's.
async function check() {
  try {
    await fetch(PROBE, { cache: 'no-store', credentials: 'same-origin', redirect: 'manual' });
    return false;
  } catch {
    await letGo();
    return true;
  }
}

// Drops everything this worker keeps (every sm- cache, its memory) and unregisters it: the next navigation goes to
// the network as if the site were never opened here, and the page registers a worker again once it is drawn.
async function letGo() {
  generation += 1;
  forgetAll();
  try {
    for (const name of await caches.keys()) if (name.startsWith('sm-')) await caches.delete(name);
  } catch { /* nothing kept */ }
  try { await self.registration.unregister(); } catch { /* gone already */ }
}

// The page this worker answers a navigation with when it has nothing else. Never kept (no-store); no script.
function ownPage(reset) {
  const text = reset
    ? 'This browser’s offline copy of Sentry Mate could not reach the server, so it was set aside. Loading the page from the server again…'
    : 'Sentry Mate could not reach the server. Trying again…';
  const body = '<!doctype html><html lang="en"><head><meta charset="utf-8">'
    + `<meta name="viewport" content="width=device-width, initial-scale=1"><meta http-equiv="refresh" content="${reset ? 2 : 5}">`
    + '<title>Sentry Mate</title><style>body{font:16px/1.5 system-ui,sans-serif;margin:2rem;max-width:36rem}</style></head>'
    + `<body><p>${text}</p><p><a href="">Try again now</a></p></body></html>`;
  return new Response(body, {
    status: 200,
    headers: {
      'Content-Type': 'text/html; charset=utf-8',
      'Cache-Control': 'no-store',
      'Content-Security-Policy': "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'",
      'X-Content-Type-Options': 'nosniff',
      [WORKER_PAGE]: reset ? 'reset' : 'unreachable',
    },
  });
}

/* ------------------------------------------------------------------ the page */

async function shell(event, req) {
  const gen = generation;
  let kept = null;
  try { kept = await (await caches.open(SHELL)).match(SHELL_KEY); } catch { /* no cache: the network */ }
  // With nothing kept the page goes to the network as it is, and is not kept from here: a navigation from another
  // site carries no session cookie (SameSite=Strict), so its answer may be the signed-out page. The page keeps
  // itself once it runs (the 'sentry-mate:warm' message, a request of this site's own).
  // (when that fails, navigation() lets go of the site: nothing kept is lost)
  if (!kept) return fetch(req).then((res) => { noteBuild(event, res); return res; });
  // a full load past the cache, or a kept page of another build than the server runs: the network first
  const keptBuild = kept.headers.get(BUILD);
  const fresh = new URL(req.url).searchParams.has(FRESH);
  const other = serverBuild !== null && keptBuild !== null && keptBuild !== serverBuild;
  // the refresh of the kept page is this worker's own request, so it carries the session cookie
  const network = fetch(req.url, { credentials: 'same-origin', cache: 'no-cache', redirect: 'manual' });
  // (the build is noted once the refresh is kept: the kept page it drops is never the one just kept)
  const refresh = () => network.then(async (res) => { await keepShell(res, gen); noteBuild(event, res); }, () => {});
  if (fresh || other) {
    event.waitUntil(refresh().catch(() => {}));
    let res;
    try {
      res = await within(fetch(req), NETWORK_MS);
    } catch {
      return kept; // offline: the kept page
    }
    // slow: the kept page (the network may still answer the refresh behind it)
    if (!res) return kept;
    // the server failing: the kept page, as offline
    return res.status >= 500 ? kept : res;
  }
  event.waitUntil(refresh().catch(() => {}));
  return kept;
}

// what `promise` gives, or null when it has given nothing after `ms`
function within(promise, ms) {
  let timer;
  const late = new Promise((resolve) => { timer = setTimeout(() => resolve(null), ms); });
  return Promise.race([promise, late]).finally(() => clearTimeout(timer));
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
    await keepShell(page, gen);
    // the next page of an open tab is a full load of the new build: its files are here by then
    await new Promise((resolve) => { setTimeout(resolve, FILL_AFTER_MS); });
    if (gen !== generation) return;
    const now = await cache.match(SHELL_KEY);
    if (now && now.headers.get(BUILD) === serverBuild) await fill(await now.text(), [], gen, true);
  })().catch(() => {});
  try { event.waitUntil(swap); } catch { /* the event is over: the work still runs while the worker does */ }
}

// Keeps a page answer for the next load. The files of older versions stay until a page of the new one has drawn and
// taken over what did not change (warm()).
async function keepShell(res, gen) {
  if (res.status !== 200 || res.redirected || res.type !== 'basic') return;
  if (!(res.headers.get('content-type') || '').startsWith('text/html')) return;
  if (/no-store/i.test(res.headers.get('cache-control') || '')) return;
  if (gen !== generation) return;
  await (await caches.open(SHELL)).put(SHELL_KEY, res);
}

function versionOf(html) {
  const m = /["']\/_v\/([A-Za-z0-9_-]+)\//.exec(html || '');
  return m ? m[1] : null;
}

// drops the files of every version but `version`
async function prune(version) {
  const cache = await caches.open(ASSETS);
  for (const r of await cache.keys()) {
    const m = VERSIONED.exec(new URL(r.url).pathname);
    if (m && m[1] !== version) await cache.delete(r);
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
  // (the browser's own cache may answer an immutable file, and that answer names the build it
  // was first fetched from, not the one the server runs now)
  const res = await carried(key, () => fetch(req));
  if (lasting(res)) event.waitUntil(keepFile(key, res.clone(), gen));
  return res;
}

// The file of `key` (an address under /_v/ with no copy kept): `ask()`, or, when another version's copy of the same
// path is kept, a request with that copy's tag. On a 304 the server has compared the bytes: the kept body answers as
// a new answer of this address (never the old answer itself: its address is the old version's, and what the file
// loads by relative addresses would come from there), with the 304's own headers, so it lasts (lasting()) only when
// the server says this version's file does.
async function carried(key, ask) {
  const old = await olderCopy(key);
  const tag = old && old.headers.get('etag');
  if (!tag) return ask();
  const res = await fetch(key, { credentials: 'same-origin', headers: { 'If-None-Match': tag } });
  if (res.status !== 304) return res;
  const headers = new Headers(old.headers);
  for (const [k, v] of res.headers) headers.set(k, v);
  // (a kept body is unpacked)
  headers.delete('content-encoding');
  headers.delete('content-length');
  return new Response(old.body, { status: 200, headers });
}

// a file's path under its version -> the address of the copy kept last (a promise, listed once per run of this
// worker; an address that went meanwhile only finds nothing)
let copies = null;
const underVersion = (key) => new URL(key).pathname.replace(VERSIONED, '');
async function olderCopy(key) {
  try {
    const cache = await caches.open(ASSETS);
    copies ??= cache.keys().then((list) => new Map(list.filter((r) => VERSIONED.test(new URL(r.url).pathname)).map((r) => [underVersion(r.url), r.url])));
    const was = (await copies).get(underVersion(key));
    return was && was !== key ? (await cache.match(was)) || null : null;
  } catch {
    copies = null;
    return null;
  }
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

// (`default`: an answer this worker made of a kept body, carried())
function keepable(res) {
  return res.status === 200 && (res.type === 'basic' || res.type === 'default') && !/no-store/i.test(res.headers.get('cache-control') || '');
}

// a file under /_v/<version>/ that is that version's own (the server says it never changes): an older version's
// address answers with the current file, `no-cache`, and that is never kept under the old address
function lasting(res) {
  return keepable(res) && /\bimmutable\b/i.test(res.headers.get('cache-control') || '');
}

async function keepFile(key, res, gen) {
  try {
    const cache = await caches.open(ASSETS);
    if (gen !== generation) return;
    await cache.put(key, res);
    if (copies && VERSIONED.test(new URL(key).pathname)) (await copies).set(underVersion(key), key);
  } catch { /* full: the network next time */ }
}

// The page and the files it names, fetched and kept once the page has drawn (the first visit loads them before
// this worker answers anything), and the files of this version the page says it loaded before (`files`: paths;
// they never change, so the browser's own cache answers these fetches): without them the next visit's page module
// and fonts came from the network. When the page that asks runs the kept page's version, the files kept of older
// versions are taken over too, and then the older versions go; a tab still on an older version (its files are that
// one's) takes nothing away from itself.
const WARM_FILES = 200;
const WARM_AT_ONCE = 6;
const warming = new Set(); // the files a warm-up is fetching now
async function warm(files) {
  const gen = generation;
  let page = await (await caches.open(SHELL)).match(SHELL_KEY);
  if (!page) {
    const res = await fetch('/', { credentials: 'same-origin' });
    await keepShell(res.clone(), gen);
    page = res;
  }
  const html = await page.text();
  const version = versionOf(html);
  if (!version) return;
  const told = Array.isArray(files) ? files : [];
  const own = !told.length || told.some((f) => typeof f === 'string' && f.startsWith(`/_v/${version}/`));
  const whole = await fill(html, told, gen, own);
  if (own && whole && !warming.size && gen === generation) await prune(version);
}

// Fetches and keeps the files of the version `html` names: those it names, `files` (paths), and, with `older`, those
// kept of other versions (not when the person asked to save data). Resolves to false when one could not be fetched.
async function fill(html, files, gen, older) {
  const version = versionOf(html);
  if (!version) return false;
  const cache = await caches.open(ASSETS);
  const want = new Set();
  for (const m of html.matchAll(/(?:href|src)="(\/_v\/[^"]+)"/g)) {
    if (m[1].startsWith(`/_v/${version}/`)) want.add(m[1]);
  }
  for (const f of files.slice(0, WARM_FILES)) {
    if (typeof f === 'string' && f.startsWith(`/_v/${version}/`) && !/[?#]|\.\./.test(f)) want.add(f);
  }
  if (older && !self.navigator?.connection?.saveData) {
    for (const r of await cache.keys()) {
      const m = VERSIONED.exec(new URL(r.url).pathname);
      if (m && m[1] !== version) want.add(`/_v/${version}/${underVersion(r.url)}`);
    }
  }
  // a few at a time (one after another, each a round trip, the next visit came before the last were kept), and
  // never a file another warm-up is fetching already (the page tells this worker its files in batches)
  const list = [...want];
  let whole = true;
  const one = async () => {
    for (let path = list.shift(); path !== undefined; path = list.shift()) {
      const key = self.location.origin + path;
      if (gen !== generation) return;
      if (warming.has(key) || (await cache.match(key))) continue;
      warming.add(key);
      try {
        const res = await carried(key, () => fetch(key, { credentials: 'same-origin' }));
        if (lasting(res)) await keepFile(key, res, gen);
        else if (res.status >= 500) whole = false;
      } catch { whole = false; /* offline: next time */ } finally { warming.delete(key); }
    }
  };
  await Promise.all(Array.from({ length: WARM_AT_ONCE }, one));
  return whole;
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
    // signing out is the browser's own request, or it would not act on the answer's Clear-Site-Data (its own cache);
    // what a read sent meanwhile keeps goes with the page's clear message, sent once it is signed out
    if (req.method === 'DELETE' && path === '/api/v1/session') {
      event.waitUntil(clear({ files: true }));
      return;
    }
    event.respondWith(change(req, path));
    return;
  }
  if ((req.headers.get('accept') || '').includes('text/event-stream')) return;
  event.respondWith(read(event, req, url.href, path));
}

// A change of who is signed in, what they see or which pack they get: what is kept is dropped before (no read started
// now is kept) and again once the server has answered. The car opened last alone changes none of it: only a 401 drops.
async function change(req, path) {
  if (req.method === 'PATCH' && path === PREFS && await lastCarOnly(req)) {
    const res = await fetch(req);
    if (res.status === 401) await clear({ files: false });
    return res;
  }
  await clear({ files: false });
  try {
    return await fetch(req);
  } finally {
    await clear({ files: false });
  }
}

// whether a change of the preferences names `last_car` and nothing else (each car opened sends one, ui/shared/state.js
// rememberCar); a body that cannot be read may be any change
async function lastCarOnly(req) {
  try {
    const body = JSON.parse(await req.clone().text());
    return !Array.isArray(body) && Object.keys(body).join() === 'last_car';
  } catch { return false; }
}

// The preferences as read: another time zone than the kept answers were read in drops them (and what is being read
// now keeps nothing), before the page has the preferences and asks for anything in that zone.
async function noteZone(res) {
  let zone;
  try { zone = (await res.clone().json())?.time_zone ?? null; } catch { return; }
  if (zone === answersZone) return;
  answersZone = zone;
  answersGen += 1;
  forgetAll();
}

// the network reads under way that a stale-ok read may join: url -> { joiners: [{ resolve, reject }] }. Only reads
// sent without a tag (an answer to one is never a 304 that the joiner could not read).
const underway = new Map();

async function read(event, req, key, path) {
  if (req.headers.get(STALE_OK) === '1') {
    const e = recall(key);
    if (e) return stale(e);
    const near = similar(key);
    if (near) return stale(near.e, near.key);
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
  if (mayKeep(res)) event.waitUntil(remember(key, res.clone(), gen, path === PREFS ? answersGen : zgen).catch(() => {}));
  return res;
}

// Whether the last answer of a read may be kept, told from its headers alone: a clone that nobody reads holds in
// memory all the page has read of the answer (a whole export), so an answer that is not to be kept is never cloned.
// (the length is that of the bytes sent, packed or not: over the limit packed is over it unpacked)
function mayKeep(res) {
  return res.ok && /^application\/([\w.-]+\+)?json/i.test(res.headers.get('content-type') || '')
    && !/no-store/i.test(res.headers.get('cache-control') || '')
    && !(Number(res.headers.get('content-length')) > MEMORY_BYTES);
}

async function remember(key, res, gen, zgen) {
  const at = Date.now(), told = res.headers.get(NOW), server = /^\d+$/.test(told || '') ? +told : null;
  const type = res.headers.get('content-type') || '';
  const body = await res.arrayBuffer();
  if (gen !== generation || zgen !== answersGen || body.byteLength > MEMORY_BYTES) return;
  forget(key);
  const period = periodOf(key);
  memory.set(key, { body, status: res.status, type, at, server, period });
  if (period) byPeriod.set(period.rest, key);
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
  if (e.period && byPeriod.get(e.period.rest) === key) byPeriod.delete(e.period.rest);
}

function forgetAll() {
  memory.clear();
  byPeriod.clear();
  memoryBytes = 0;
}

// { rest: the address without from_ms and to_ms, from, to } of a read with a to_ms, else null
function periodOf(key) {
  const u = new URL(key);
  const q = u.searchParams;
  if (!q.has('to_ms')) return null;
  const from = q.has('from_ms') ? Number(q.get('from_ms')) : null;
  const to = Number(q.get('to_ms'));
  q.delete('from_ms');
  q.delete('to_ms');
  return { rest: u.href, from, to };
}

// The kept answer that may stand in for a read of a period that ends now, as ui/shared/api.js similar() finds it in
// the page's own memory: the same read, ended earlier, with the same start or the same length, and no page of a list
// with more to come (its cursor is for its own period's end). { e, key } or null.
function similar(key) {
  const a = periodOf(key);
  const k = a && byPeriod.get(a.rest);
  const e = k && recall(k);
  if (!e) return null;
  const now = e.server === null ? Date.now() : e.server + (Date.now() - e.at);
  const b = e.period;
  if (!(Math.abs(now - a.to) <= PERIOD_NOW_MS) || !(b.to <= a.to)) return null;
  if (!(b.from === a.from || (a.from !== null && b.from !== null && a.to - a.from === b.to - b.from))) return null;
  try {
    if (JSON.parse(new TextDecoder().decode(e.body))?.next != null) return null;
  } catch { return null; }
  return { e, key: k };
}

// a kept answer as an answer; `from`: the address it was for, when it stands in for another (similar())
function stale(e, from = null) {
  const headers = { 'Content-Type': e.type, 'Cache-Control': 'no-store' };
  const age = Math.max(0, Date.now() - e.at);
  headers[STALE] = String(age);
  if (from !== null) { const u = new URL(from); headers[STALE_FOR] = u.pathname + u.search; }
  // the server's time now: a page whose first answers are all kept ones goes by it, not by this computer's clock
  if (e.server !== null) headers[NOW] = String(e.server + age);
  return new Response(e.body.slice(0), { status: e.status, headers });
}

/* ------------------------------------------------------------------ clearing */

async function clear({ files }) {
  generation += 1;
  forgetAll();
  underway.clear(); // a read begun for the last account answers nobody who asks after this
  try {
    await caches.delete(SHELL);
    if (files) await caches.delete(ASSETS);
  } catch { /* nothing kept */ }
}
