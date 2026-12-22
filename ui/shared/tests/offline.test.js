// Tests for offline.js (registering and clearing the service worker) and for the worker itself
// (crates/web/src/sw.js, the script the server serves at /sw.js), run against stand-ins for the browser.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { registerServiceWorker, clearServiceWorker, CHECK, HOLD_KEY } from '../offline.js';

const ORIGIN = 'https://sentry.example';

function page({ protocol = 'https:', secure = true, sw = true } = {}) {
  const log = [];
  const controller = { postMessage: (m, ports) => { log.push(['controller', m.type]); if (ports) ports[0].postMessage('done'); } };
  const reg = { active: { postMessage: (m) => log.push(['active', m.type]) } };
  const names = new Set(['sm-shell-v2', 'sm-assets-v2', 'other']);
  const g = {
    isSecureContext: secure,
    location: { protocol },
    document: { readyState: 'complete' },
    addEventListener: () => {},
    setTimeout,
    clearTimeout,
    requestIdleCallback: (f) => f(),
    MessageChannel,
    caches: { keys: async () => [...names], delete: async (n) => names.delete(n) },
    navigator: sw ? { serviceWorker: {
      controller,
      ready: Promise.resolve(reg),
      register: async (url, o) => { log.push(['register', url, o.scope]); return reg; },
    } } : {},
  };
  return { g, log, names };
}

test('registers /sw.js for the whole site over HTTPS, then asks it to keep the page', async () => {
  const { g, log } = page();
  assert.ok(await registerServiceWorker(g));
  await new Promise((r) => setTimeout(r, 0));
  assert.deepEqual(log, [['register', '/sw.js', '/'], ['active', 'sentry-mate:warm']]);
});

test('the warm message names the versioned files this load fetched before the worker answered it', async () => {
  const { g } = page();
  const sent = [];
  g.location = { protocol: 'https:', origin: ORIGIN, href: `${ORIGIN}/cars/c1` };
  g.performance = { getEntriesByType: () => [`${ORIGIN}/_v/aaa/pages/car.js`, `${ORIGIN}/_v/aaa/fonts/a.woff2`, `${ORIGIN}/api/v1/cars`,
    'https://elsewhere.example/_v/aaa/x.js', `${ORIGIN}/_v/aaa/pages/car.js`].map((name) => ({ name })) };
  (await g.navigator.serviceWorker.ready).active.postMessage = (m) => sent.push(m);
  await registerServiceWorker(g);
  await new Promise((r) => setTimeout(r, 0));
  assert.deepEqual(sent, [{ type: 'sentry-mate:warm', files: ['/_v/aaa/pages/car.js', '/_v/aaa/fonts/a.woff2'] }]);
});

test('files that finish loading later without the worker are told to it as they come in', async () => {
  const { g } = page();
  const sent = [];
  let observer = null;
  g.location = { protocol: 'https:', origin: ORIGIN, href: `${ORIGIN}/cars/c1` };
  g.performance = { getEntriesByType: () => [] };
  g.PerformanceObserver = class { constructor(f) { this.f = f; observer = this; } observe(o) { assert.equal(o.type, 'resource'); } };
  (await g.navigator.serviceWorker.ready).active.postMessage = (m) => sent.push(m);
  await registerServiceWorker(g);
  await new Promise((r) => setTimeout(r, 0));
  const entries = (list) => ({ getEntries: () => list });
  observer.f(entries([{ name: `${ORIGIN}/_v/aaa/core/c-1.js`, workerStart: 0 }, { name: `${ORIGIN}/_v/aaa/core/c-2.js`, workerStart: 12 },
    { name: `${ORIGIN}/api/v1/cars`, workerStart: 0 }]));
  assert.deepEqual(sent.at(-1), { type: 'sentry-mate:warm', files: ['/_v/aaa/core/c-1.js'] }, 'the worker keeps the one it answered itself');
  const n = sent.length;
  observer.f(entries([{ name: `${ORIGIN}/_v/aaa/core/c-2.js`, workerStart: 9 }]));
  assert.equal(sent.length, n, 'nothing to tell');
});

test('does nothing on plain HTTP (the dev server), outside a secure context, or without service workers', async () => {
  for (const o of [{ protocol: 'http:' }, { secure: false }, { sw: false }]) {
    const { g, log } = page(o);
    assert.equal(await registerServiceWorker(g), null);
    assert.deepEqual(log, []);
  }
});

test('a failed registration resolves quietly', async () => {
  const { g } = page();
  g.navigator.serviceWorker.register = async () => { throw new Error('404'); };
  assert.equal(await registerServiceWorker(g), null);
});

test('clearing tells the worker and drops its caches, not others', async () => {
  const { g, log, names } = page();
  await clearServiceWorker(g);
  assert.deepEqual(log, [['controller', 'sentry-mate:clear']]);
  assert.deepEqual([...names], ['other']);
  await clearServiceWorker({}); // nothing there: no error
});

test('clearing on sign-out also forgets the cars of the account and the pack numbering kept under each car id', async () => {
  const { g } = page();
  const store = { 'sentrymate.pack-orient.c1': 'x', 'sentrymate.signed-in': '1', 'sentrymate.pack-orient.c2': 'x', other: 'y',
    'sentrymate.last-car': '"c1"', 'sentrymate.car-prefs': '{}', 'sentry-mate:control-access': '{}' };
  g.localStorage = { removeItem: (k) => { delete store[k]; }, key: (i) => Object.keys(store)[i] ?? null, get length() { return Object.keys(store).length; } };
  await clearServiceWorker(g);
  assert.deepEqual(Object.keys(store), ['other']);
});

/* ------------------------------------------------------------------ the worker */

const SCRIPT = readFileSync(new URL('../../../crates/web/src/sw.js', import.meta.url), 'utf8');

// A response as the browser gives the worker one: same-origin ("basic"), and so are its clones.
function basic(res) {
  Object.defineProperty(res, 'type', { value: 'basic' });
  const clone = res.clone.bind(res);
  Object.defineProperty(res, 'clone', { value: () => basic(clone()) });
  return res;
}

function fakeCaches() {
  const store = new Map();
  const key = (k) => (typeof k === 'string' ? new URL(k, ORIGIN).href : k.url);
  const open = (name) => {
    if (!store.has(name)) store.set(name, new Map());
    const m = store.get(name);
    return {
      match: async (k) => (m.has(key(k)) ? m.get(key(k)).clone() : undefined),
      put: async (k, res) => { m.set(key(k), basic(new Response(await res.arrayBuffer(), res))); },
      delete: async (k) => m.delete(typeof k === 'string' ? key(k) : k.url),
      keys: async () => [...m.keys()].map((url) => ({ url })),
    };
  };
  return {
    store,
    open: async (name) => open(name),
    keys: async () => [...store.keys()],
    has: async (name) => store.has(name),
    delete: async (name) => store.delete(name),
  };
}

// `caches`: those of a worker before this one (the browser stopped it and starts it again); `wait`: how long the
// worker's timers really wait, from the time it asks for (its wait after an update, FILL_AFTER_MS, is none here)
function worker({ caches = fakeCaches(), wait = (ms) => (ms === 5000 ? 0 : ms) } = {}) {
  const listeners = {};
  const asked = [];
  // how many times the worker unregistered itself
  const registration = { unregistered: 0, unregister: async () => { registration.unregistered += 1; return true; } };
  // the windows open while the worker takes over (matchAll: { url, visibilityState }), the addresses it loaded
  // them with (navigate: never expected) and the messages it posted to them (postMessage: [url, message])
  const tabs = [];
  const navigated = [];
  const posted = [];
  let answer = () => { throw new TypeError('offline'); };
  const fetch = async (req, init) => {
    const url = typeof req === 'string' ? new URL(req, ORIGIN).href : req.url;
    asked.push(url);
    return basic(await answer(url, req, new Headers(init?.headers).get('If-None-Match')));
  };
  const self = {
    location: new URL(`${ORIGIN}/sw.js`),
    registration,
    addEventListener: (t, f) => { listeners[t] = f; },
    skipWaiting: () => {},
    clients: {
      claim: async () => {},
      matchAll: async (o) => (o && o.type === 'window' ? tabs.map(({ url, visibilityState }) => ({ url, visibilityState, navigate: async (to) => { navigated.push([url, to]); }, postMessage: (m) => { posted.push([url, m]); } })) : []),
    },
  };
  const timers = { setTimeout: (f, ms) => setTimeout(f, wait(ms)), clearTimeout };
  vm.runInNewContext(SCRIPT, { self, caches, fetch, Response, Headers, URL, TextDecoder, Date, Promise, Map, Set, String, Number, Math, console, ...timers });
  const dispatch = async (type, init) => {
    const waits = [];
    let responded = null;
    const ev = { ...init, waitUntil: (p) => waits.push(p), respondWith: (p) => { responded = p; } };
    listeners[type](ev);
    const res = responded ? await responded : null;
    await Promise.all(waits);
    return res;
  };
  // (`body`: the text of a change; without one it cannot be read)
  const request = (path, { method = 'GET', mode = 'cors', headers = {}, body } = {}) => ({
    url: `${ORIGIN}${path}`, method, mode, headers: new Headers(headers),
    clone: () => ({ text: async () => { if (body === undefined) throw new TypeError('no body'); return body; } }),
  });
  return {
    caches, asked, tabs, navigated, posted, registration,
    set answer(f) { answer = f; },
    activate: () => dispatch('activate', {}),
    go: (path, o) => dispatch('fetch', { request: request(path, o) }),
    message: (data, ports = []) => dispatch('message', { data, ports }),
  };
}

const html = (v) => new Response(`<script src="/_v/${v}/core/app.js" type="module"></script><link rel="modulepreload" href="/_v/${v}/core/x.js">`,
  { headers: { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-cache' } });
const json = (body, headers = {}) => new Response(JSON.stringify(body), { headers: { 'Content-Type': 'application/json', 'Cache-Control': 'private, no-cache', ...headers } });
const nav = { mode: 'navigate' };
// a file of the version its address names, as the server sends one (kept for good)
const ownFile = (body) => new Response(body, { headers: { 'Content-Type': 'text/javascript; charset=utf-8', 'Cache-Control': 'public, max-age=31536000, immutable' } });
// the page of a build, as the server sends it (every answer names the build the server runs)
const built = (v, build) => new Response(`<meta name="sentry-mate-build" content="${build}"><script src="/_v/${v}/core/app.js" type="module"></script>`,
  { headers: { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-cache', 'X-Sentry-Mate-Build': build } });
const settle = () => new Promise((r) => setTimeout(r, 10));

test('the page: the network the first time, then the kept copy at once while the network refreshes it', async () => {
  const w = worker();
  w.answer = () => html('aaa');
  assert.match(await (await w.go('/cars/c1', nav)).text(), /_v\/aaa/);
  assert.equal(w.caches.store.get('sm-shell-v2')?.size || 0, 0, 'a first navigation is not kept (it may come from another site, signed out)');
  await w.message({ type: 'sentry-mate:warm' });
  w.answer = () => html('bbb');
  assert.match(await (await w.go('/cars/c1/drives', nav)).text(), /_v\/aaa/, 'the kept page first');
  assert.match(await (await w.go('/', nav)).text(), /_v\/bbb/, 'refreshed behind');
  w.answer = () => { throw new TypeError('offline'); };
  assert.match(await (await w.go('/settings', nav)).text(), /_v\/bbb/, 'offline: the kept page');
  // files, the API, /original and other files are no page
  w.asked.length = 0;
  w.answer = () => new Response('x', { headers: { 'Content-Type': 'text/plain' } });
  await w.go('/favicon.svg', nav);
  assert.equal(await w.go('/api/v1/events', nav), null, 'the live stream goes as it is');
  await w.go('/original', nav);
  assert.equal(w.caches.store.has('sm-shell-v2'), false, '/original drops the kept page');
});

test('files under /_v/: cache first; a page of a new version, once drawn, drops the old ones', async () => {
  const w = worker();
  w.answer = (url) => (url.includes('/_v/') ? ownFile(`file ${url}`) : html('aaa'));
  await w.go('/', nav);
  await w.message({ type: 'sentry-mate:warm' });
  await w.go('/_v/aaa/core/app.js');
  w.asked.length = 0;
  assert.equal(await (await w.go('/_v/aaa/core/app.js')).text(), `file ${ORIGIN}/_v/aaa/core/app.js`);
  assert.deepEqual(w.asked, [], 'no network for a kept file');
  // the server moves on: the old page answers this load, and its files stay until a page of the new version has drawn
  w.answer = (url) => (url.includes('/_v/') ? ownFile(`file ${url}`) : html('bbb'));
  await w.go('/', nav);
  assert.ok(w.caches.store.get('sm-assets-v2').has(`${ORIGIN}/_v/aaa/core/app.js`));
  await w.go('/', nav);
  await w.message({ type: 'sentry-mate:warm', files: ['/_v/aaa/core/app.js'] });
  assert.ok(w.caches.store.get('sm-assets-v2').has(`${ORIGIN}/_v/aaa/core/app.js`), 'a tab still on the old version keeps its files');
  // warm: the page's files, fetched and kept
  await w.message({ type: 'sentry-mate:warm', files: ['/_v/bbb/core/app.js'] });
  assert.ok(w.caches.store.get('sm-assets-v2').has(`${ORIGIN}/_v/bbb/core/x.js`));
  assert.ok(!w.caches.store.get('sm-assets-v2').has(`${ORIGIN}/_v/aaa/core/app.js`));
  // and the files the page says it loaded: this version's only
  await w.message({ type: 'sentry-mate:warm', files: ['/_v/bbb/pages/car.js', '/_v/aaa/pages/old.js', '/_v/bbb/../x.js', 7, '/favicon.svg'] });
  const kept = [...w.caches.store.get('sm-assets-v2').keys()];
  assert.ok(kept.includes(`${ORIGIN}/_v/bbb/pages/car.js`));
  assert.ok(!kept.some((k) => /old\.js|favicon|\.\./.test(k)), kept.join(' '));
});

// A server whose files are `bytes` (path under the version -> text), each tagged by its bytes: a request with the tag
// of the same bytes gets a 304, as the real one does (crates/web/src/packs/mod.rs serve_file). `sent`: the paths sent whole.
function filesOf(version, build, bytes, sent) {
  return (url, req, tag) => {
    const m = /\/_v\/([^/]+)\/(.+)$/.exec(url);
    if (!m) return built(version, build);
    const body = bytes[m[2]];
    if (body === undefined) return new Response('Not found', { status: 404, headers: { 'Cache-Control': 'no-cache' } });
    const headers = { 'Content-Type': 'text/javascript', ETag: `"p-${body}"`, 'Cache-Control': m[1] === version ? 'public, max-age=31536000, immutable' : 'no-cache' };
    if (tag === headers.ETag) return new Response(null, { status: 304, headers });
    sent.push(m[2]);
    return new Response(body, { headers });
  };
}
const keptFiles = (w) => [...(w.caches.store.get('sm-assets-v2')?.keys() || [])].map((k) => k.slice(ORIGIN.length)).sort();

test('after an update a file whose bytes did not change is taken over from the older version, a changed one is fetched', async () => {
  const w = worker();
  const sent = [];
  w.answer = filesOf('aaa', 'b1', { 'core/app.js': 'app 1', 'fonts/a.woff2': 'font', 'pages/car.js': 'car 1', 'pages/gone.js': 'gone', 'pages/drives.js': 'drives' }, sent);
  await w.go('/', nav);
  await w.message({ type: 'sentry-mate:warm', files: ['core/app.js', 'fonts/a.woff2', 'pages/car.js', 'pages/gone.js', 'pages/drives.js'].map((f) => `/_v/aaa/${f}`) });
  assert.equal(keptFiles(w).length, 5);
  // the update: app.js and car.js changed, one page went
  sent.length = 0;
  w.answer = filesOf('bbb', 'b2', { 'core/app.js': 'app 2', 'fonts/a.woff2': 'font', 'pages/car.js': 'car 2', 'pages/drives.js': 'drives' }, sent);
  await w.go('/?_fresh=k1', nav);
  assert.ok(keptFiles(w).includes('/_v/aaa/fonts/a.woff2'), 'the older files are still there for the new page');
  assert.equal(await (await w.go('/_v/bbb/core/app.js')).text(), 'app 2');
  const font = await w.go('/_v/bbb/fonts/a.woff2');
  assert.equal(font.status, 200);
  assert.equal(await font.text(), 'font');
  assert.match(font.headers.get('Cache-Control'), /immutable/);
  assert.deepEqual(sent, ['core/app.js'], 'the font came without its body');
  // offline, both answer under their new address
  const online = filesOf('bbb', 'b2', { 'core/app.js': 'app 2', 'fonts/a.woff2': 'font', 'pages/car.js': 'car 2', 'pages/drives.js': 'drives' }, sent);
  w.answer = () => { throw new TypeError('offline'); };
  assert.equal(await (await w.go('/_v/bbb/fonts/a.woff2')).text(), 'font');
  // a warm-up cut off keeps the older files for the next one
  await w.message({ type: 'sentry-mate:warm', files: ['/_v/bbb/core/app.js'] });
  assert.ok(keptFiles(w).includes('/_v/aaa/pages/drives.js'));
  // the page has drawn: the rest is taken over, and the older version goes
  sent.length = 0;
  w.answer = online;
  await w.message({ type: 'sentry-mate:warm', files: ['/_v/bbb/core/app.js'] });
  assert.deepEqual(sent, ['pages/car.js'], 'only what changed is sent');
  assert.deepEqual(keptFiles(w), ['/_v/bbb/core/app.js', '/_v/bbb/fonts/a.woff2', '/_v/bbb/pages/car.js', '/_v/bbb/pages/drives.js']);
});

test('a tab open across an update: the new build\'s files are kept before the next page asks for them', async () => {
  const w = worker();
  const sent = [];
  w.answer = filesOf('aaa', 'b1', { 'core/app.js': 'app 1', 'pages/car.js': 'car' }, sent);
  await w.go('/', nav);
  await w.message({ type: 'sentry-mate:warm', files: ['/_v/aaa/core/app.js', '/_v/aaa/pages/car.js'] });
  const next = filesOf('bbb', 'b2', { 'core/app.js': 'app 2', 'pages/car.js': 'car' }, sent);
  w.answer = (url, req, tag) => (url.includes('/api/') ? json({ ok: 1 }, { 'X-Sentry-Mate-Build': 'b2' }) : next(url, req, tag));
  sent.length = 0;
  await w.go('/api/v1/cars');
  await new Promise((r) => setTimeout(r, 50));
  assert.deepEqual(sent, ['core/app.js']);
  assert.deepEqual(keptFiles(w), ['/_v/aaa/core/app.js', '/_v/aaa/pages/car.js', '/_v/bbb/core/app.js', '/_v/bbb/pages/car.js'], 'the open tab\'s own files stay');
  // the next page is a full load of the new build: no file is asked for
  await w.go('/?_fresh=k1', nav);
  w.asked.length = 0;
  assert.equal(await (await w.go('/_v/bbb/core/app.js')).text(), 'app 2');
  assert.equal(await (await w.go('/_v/bbb/pages/car.js')).text(), 'car');
  assert.deepEqual(w.asked, []);
});

test('a file taken over under an address the server does not call lasting answers once and is not kept', async () => {
  const w = worker();
  const sent = [];
  w.answer = filesOf('aaa', 'b1', { 'core/app.js': 'app' }, sent);
  await w.go('/', nav);
  await w.message({ type: 'sentry-mate:warm', files: ['/_v/aaa/core/app.js'] });
  // an address of neither version: the server's 304 says no-cache
  assert.equal(await (await w.go('/_v/zzz/core/app.js')).text(), 'app');
  await settle();
  assert.deepEqual(keptFiles(w), ['/_v/aaa/core/app.js']);
});

test('signing out leaves no file to take over', async () => {
  const w = worker();
  const sent = [];
  w.answer = filesOf('aaa', 'b1', { 'core/app.js': 'app' }, sent);
  await w.go('/', nav);
  await w.message({ type: 'sentry-mate:warm', files: ['/_v/aaa/core/app.js'] });
  await w.message({ type: 'sentry-mate:clear' });
  sent.length = 0;
  w.answer = filesOf('bbb', 'b2', { 'core/app.js': 'app' }, sent);
  await w.go('/_v/bbb/core/app.js');
  assert.deepEqual(sent, ['core/app.js']);
});

test('an older version\'s address answered with the current file is never kept under it', async () => {
  const w = worker();
  w.answer = (url) => (url.includes('/_v/') ? new Response(`now ${url}`, { headers: { 'Cache-Control': 'no-cache' } }) : html('bbb'));
  await w.go('/', nav);
  await w.message({ type: 'sentry-mate:warm', files: ['/_v/bbb/pages/car.js'] });
  assert.equal(await (await w.go('/_v/aaa/pages/old.js')).text(), `now ${ORIGIN}/_v/aaa/pages/old.js`, 'the tab gets the file');
  await settle();
  const kept = [...(w.caches.store.get('sm-assets-v2')?.keys() || [])];
  assert.deepEqual(kept, [], `nothing the server did not send as that version's own: ${kept.join(' ')}`);
  // the next ask goes to the network again
  w.asked.length = 0;
  await w.go('/_v/aaa/pages/old.js');
  assert.deepEqual(w.asked, [`${ORIGIN}/_v/aaa/pages/old.js`]);
});

test('after a server update the new page runs: a load past the cache asks the network first, offline the kept page', async () => {
  const w = worker();
  w.answer = () => built('aaa', 'b1');
  await w.go('/', nav);
  await w.message({ type: 'sentry-mate:warm' });
  // the update; the worker has not heard of it yet: the kept page at once (the page itself loads again, build.js)
  w.answer = (url) => (url.includes('/api/') ? json({ ok: 1 }, { 'X-Sentry-Mate-Build': 'b2' }) : built('bbb', 'b2'));
  assert.match(await (await w.go('/settings/integrations', nav)).text(), /_v\/aaa/);
  // the page's full load past the cache: the network, whatever is kept
  w.asked.length = 0;
  const fresh = await w.go('/settings/integrations?_fresh=k1', nav);
  assert.match(await fresh.text(), /_v\/bbb/);
  assert.ok(w.asked.includes(`${ORIGIN}/settings/integrations?_fresh=k1`), w.asked.join(' '));
  await settle();
  // and the page kept now is the new one
  assert.match(await (await w.go('/', nav)).text(), /_v\/bbb/);
  // offline, a load past the cache still draws the kept page
  w.answer = () => { throw new TypeError('offline'); };
  assert.match(await (await w.go('/cars/c1?_fresh=k2', nav)).text(), /_v\/bbb/);
  // the server failing is like offline
  w.answer = () => new Response('oops', { status: 502, headers: { 'Content-Type': 'text/plain' } });
  assert.match(await (await w.go('/cars/c1?_fresh=k3', nav)).text(), /_v\/bbb/);
});

test('an answer naming another build drops a kept page of the old build; a kept page of another build asks the network first', async () => {
  const w = worker();
  w.answer = (url) => (url.includes('/api/') ? json({ ok: 1 }, { 'X-Sentry-Mate-Build': 'b1' }) : built('aaa', 'b1'));
  await w.go('/', nav);
  await w.message({ type: 'sentry-mate:warm' });
  await w.go('/api/v1/cars');
  await settle();
  assert.ok(w.caches.store.get('sm-shell-v2').size, 'the page of b1 is kept');
  // the update: any answer that names b2 replaces the kept page of b1 with the page the server sends now
  w.answer = (url) => (url.includes('/api/') ? json({ ok: 2 }, { 'X-Sentry-Mate-Build': 'b2' }) : built('bbb', 'b2'));
  await w.go('/api/v1/cars');
  await settle();
  assert.equal(w.caches.store.get('sm-shell-v2').size, 1, 'a page is kept in its place');
  // so the next load draws the page of b2, and offline too
  w.answer = () => { throw new TypeError('offline'); };
  assert.match(await (await w.go('/cars/c1', nav)).text(), /_v\/bbb/, 'offline: the page of b2');
  w.answer = (url) => (url.includes('/api/') ? json({ ok: 2 }, { 'X-Sentry-Mate-Build': 'b2' }) : built('bbb', 'b2'));
  assert.match(await (await w.go('/cars/c1', nav)).text(), /_v\/bbb/);

  // a page of b1 kept again (a refresh that came in late): with b2 seen, the network first
  const old = basic(built('aaa', 'b1'));
  await (await w.caches.open('sm-shell-v2')).put('/', old);
  w.asked.length = 0;
  assert.match(await (await w.go('/cars/c1', nav)).text(), /_v\/bbb/, 'not the page of another build');
  assert.ok(w.asked.includes(`${ORIGIN}/cars/c1`), w.asked.join(' '));
  // offline it is still drawn
  await settle();
  await (await w.caches.open('sm-shell-v2')).put('/', basic(built('aaa', 'b1')));
  w.answer = () => { throw new TypeError('offline'); };
  assert.match(await (await w.go('/cars/c1', nav)).text(), /_v\/aaa/, 'offline: the kept page, whatever its build');
});

test('an immutable file the browser\'s own cache answers does not tell the worker which build the server runs', async () => {
  const w = worker();
  w.answer = () => built('bbb', 'b2');
  await w.go('/', nav);
  await w.message({ type: 'sentry-mate:warm' });
  await settle();
  assert.ok(w.caches.store.get('sm-shell-v2').size, 'the page of b2 is kept');
  // a tab still on b1 imports a file the worker has not kept: the browser's cache answers with the build it was fetched from
  w.answer = (url) => (url.includes('/_v/')
    ? new Response('old file', { headers: { 'Content-Type': 'text/javascript', 'Cache-Control': 'public, max-age=31536000, immutable', 'X-Sentry-Mate-Build': 'b1' } })
    : built('bbb', 'b2'));
  assert.equal(await (await w.go('/_v/aaa/pages/old.js')).text(), 'old file');
  await settle();
  assert.ok(w.caches.store.get('sm-shell-v2').size, 'the kept page of b2 stays');
  // and the server's build is still b2: the kept page of b2 is drawn at once
  assert.match(await (await w.go('/cars/c1', nav)).text(), /_v\/bbb/);
  // an answer that is the network's own (the API) still tells it
  w.answer = (url) => (url.includes('/api/') ? json({ ok: 1 }, { 'X-Sentry-Mate-Build': 'b3' }) : built('ccc', 'b3'));
  await w.go('/api/v1/cars');
  await settle();
  assert.equal(w.caches.store.get('sm-shell-v2').size, 1, 'the page of b2 was replaced when the API named b3');
  w.answer = () => { throw new TypeError('offline'); };
  assert.match(await (await w.go('/cars/c1', nav)).text(), /_v\/ccc/, 'offline: the page of b3');
});

test('an update with the network unable to give the page keeps the old page (the load that finds it asks the network first)', async () => {
  const w = worker();
  w.answer = () => built('aaa', 'b1');
  await w.go('/', nav);
  await w.message({ type: 'sentry-mate:warm' });
  await settle();
  // the API names b2, but the page cannot be fetched now
  w.answer = (url) => {
    if (url.includes('/api/')) return json({ ok: 2 }, { 'X-Sentry-Mate-Build': 'b2' });
    throw new TypeError('offline');
  };
  await w.go('/api/v1/cars');
  await settle();
  assert.equal(w.caches.store.get('sm-shell-v2').size, 1, 'the old page stays, so the app opens offline');
  w.answer = () => { throw new TypeError('offline'); };
  assert.match(await (await w.go('/cars/c1', nav)).text(), /_v\/aaa/, 'offline: the kept page');
  // back online: the load asks the network first (the server's build is b2, the kept page is b1)
  w.answer = (url) => (url.includes('/api/') ? json({ ok: 2 }, { 'X-Sentry-Mate-Build': 'b2' }) : built('bbb', 'b2'));
  assert.match(await (await w.go('/cars/c1', nav)).text(), /_v\/bbb/);
});

test('a worker that replaces one with other cache names loads no tab itself: it tells every window, and each page decides', async () => {
  const w = worker();
  for (const name of ['sm-shell-v1', 'sm-assets-v1', 'other']) await w.caches.open(name);
  await (await w.caches.open('sm-shell-v1')).put('/', html('old'));
  w.tabs.push(
    { url: `${ORIGIN}/cars/c1`, visibilityState: 'hidden' }, // a tab behind, maybe with a half-filled form
    { url: `${ORIGIN}/settings/integrations?tab=x#keys`, visibilityState: 'visible' }, // in front, maybe typed in
    { url: `${ORIGIN}/setup`, visibilityState: 'visible' }, // a second window side by side
  );
  await w.activate();
  assert.ok(!w.caches.store.has('sm-shell-v1') && !w.caches.store.has('sm-assets-v1') && !w.caches.store.has('other'), 'the old caches went');
  assert.deepEqual(w.navigated, [], 'no window is loaded from the worker, in front or not');
  assert.deepEqual(
    JSON.parse(JSON.stringify(w.posted)), // plain objects: the messages come from the worker's own realm
    [
      [`${ORIGIN}/cars/c1`, { type: 'sentry-mate:updated' }],
      [`${ORIGIN}/settings/integrations?tab=x#keys`, { type: 'sentry-mate:updated' }],
      [`${ORIGIN}/setup`, { type: 'sentry-mate:updated' }],
    ],
    'every window is told, and the page decides (build.js workerUpdated)',
  );
  // the load a page makes by itself goes to the network: this worker keeps no page yet
  w.answer = () => built('bbb', 'b2');
  assert.match(await (await w.go('/settings/integrations?_fresh=k1', nav)).text(), /_v\/bbb/);
});

test('a first install, or a worker with the same cache names, tells no open tab', async () => {
  const w = worker();
  w.tabs.push({ url: `${ORIGIN}/cars/c1`, visibilityState: 'visible' });
  await w.activate();
  assert.deepEqual(JSON.parse(JSON.stringify([w.navigated, w.posted])), [[], []], 'nothing was kept by an older worker');
  for (const name of ['sm-shell-v2', 'sm-assets-v2', 'other']) await w.caches.open(name);
  await w.activate();
  assert.deepEqual(JSON.parse(JSON.stringify([w.navigated, w.posted])), [[], []], 'the kept page is of this worker\'s own rules');
  assert.ok(w.caches.store.has('sm-shell-v2') && w.caches.store.has('sm-assets-v2'));
});

test('API reads: the network first, the last answer in memory for a stale-ok read and offline', async () => {
  const w = worker();
  const stale = { headers: { 'X-Sentry-Mate-Stale-Ok': '1' } };
  let n = 0;
  w.answer = () => json({ n: ++n });
  assert.deepEqual(await (await w.go('/api/v1/cars', stale)).json(), { n: 1 }, 'nothing kept: the network');
  const kept = await w.go('/api/v1/cars', stale);
  assert.deepEqual(await kept.json(), { n: 1 });
  assert.match(kept.headers.get('X-Sentry-Mate-Stale'), /^\d+$/);
  assert.equal(n, 1, 'answered from memory');
  assert.deepEqual(await (await w.go('/api/v1/cars')).json(), { n: 2 }, 'a plain read goes to the network');
  w.answer = () => { throw new TypeError('offline'); };
  const off = await w.go('/api/v1/cars');
  assert.deepEqual(await off.json(), { n: 2 });
  assert.ok(off.headers.has('X-Sentry-Mate-Stale'));
  await assert.rejects(w.go('/api/v1/other'), TypeError, 'nothing kept: the error');
  // never a no-store answer
  w.answer = () => json({ me: 1 }, { 'Cache-Control': 'no-store' });
  await w.go('/api/v1/me');
  w.answer = () => { throw new TypeError('offline'); };
  await assert.rejects(w.go('/api/v1/me', stale));
  // nothing on disk
  assert.ok([...w.caches.store.values()].every((m) => [...m.keys()].every((k) => !k.includes('/api/'))));
});

test('an answer that is not kept is never cloned: a download goes to the page as it is', async () => {
  const stale = { headers: { 'X-Sentry-Mate-Stale-Ok': '1' } };
  // the worker's answer of a read, and how many times it was cloned on the way
  const read = async (w, path, body, headers) => {
    let clones = 0;
    const sent = new Response(body, { headers });
    const clone = sent.clone.bind(sent);
    sent.clone = () => { clones += 1; return clone(); };
    w.answer = () => sent;
    return { text: await (await w.go(path)).text(), clones };
  };
  const type = (t, more = {}) => ({ 'Content-Type': t, 'Cache-Control': 'private, no-cache', ...more });
  for (const [path, headers] of [
    ['/api/v1/system/exports/e1/file', type('application/x-tar', { 'Content-Length': '18400000000' })],
    ['/api/v1/cars/c1/logs/l1/raw', type('application/octet-stream')],
    ['/api/v1/cars/c1/drives', type('text/csv; charset=utf-8')],
    ['/api/v1/maps/tiles/1/2/3', type('image/png')],
    ['/api/v1/nothing-said', {}],
    ['/api/v1/me', type('application/json', { 'Cache-Control': 'no-store' })],
    ['/api/v1/large', type('application/json', { 'Content-Length': String((4 << 20) + 1) })],
  ]) {
    const w = worker();
    assert.deepEqual(await read(w, path, '{"n":1}', headers), { text: '{"n":1}', clones: 0 }, path);
    w.answer = () => { throw new TypeError('offline'); };
    await assert.rejects(w.go(path, stale), TypeError, `${path}: nothing kept`);
  }
  // what is kept still is, up to the limit, with a length or without one
  for (const headers of [type('application/json'), type('application/geo+json; charset=utf-8'), type('application/json', { 'Content-Length': String(4 << 20) })]) {
    const w = worker();
    assert.deepEqual(await read(w, '/api/v1/cars', '{"n":1}', headers), { text: '{"n":1}', clones: 1 });
    w.answer = () => { throw new TypeError('offline'); };
    assert.deepEqual(await (await w.go('/api/v1/cars', stale)).json(), { n: 1 });
  }
});

test('a stale-ok read of a period that ends now gets the last answer of the same read, with the address it was for', async () => {
  const w = worker();
  const stale = { headers: { 'X-Sentry-Mate-Stale-Ok': '1' } };
  const now = Date.now();
  const at = (from, to, more = '') => `/api/v1/cars/c1/activity?from_ms=${from}&to_ms=${to}${more}`;
  let n = 0, next = null;
  w.answer = () => json({ n: ++n, next });
  await w.go(at(now - 3600e3, now - 1000));
  // the same start, and the same length, a moment later
  for (const path of [at(now - 3600e3, now), at(now - 3600e3 + 1000, now)]) {
    const res = await w.go(path, stale);
    assert.equal(res.headers.get('X-Sentry-Mate-Stale-For'), at(now - 3600e3, now - 1000));
    assert.deepEqual(await res.json(), { n: 1, next: null });
  }
  // an answer of its own address names no other
  assert.equal((await w.go(at(now - 3600e3, now - 1000), stale)).headers.has('X-Sentry-Mate-Stale-For'), false);
  // another period, another filter, and a period that ended long ago are other reads
  let asks = n;
  for (const path of [at(now - 7200e3, now), at(now - 3600e3, now, '&full=1'), at(now - 7200e3, now - 3600e3)]) {
    assert.equal((await w.go(path, stale)).headers.has('X-Sentry-Mate-Stale'), false, path);
    assert.equal(n, ++asks);
  }
  // offline a plain read never gets another period's answer
  w.answer = () => { throw new TypeError('offline'); };
  await assert.rejects(w.go(at(now - 3600e3, now)), TypeError);
  // a page of a list with more to come never stands in: its cursor is for its own period's end
  next = 'c1';
  w.answer = () => json({ n: ++n, next });
  await w.go(at(now - 60e3, now - 1000));
  assert.equal((await w.go(at(now - 60e3, now), stale)).headers.has('X-Sentry-Mate-Stale'), false);
  // and nothing is left after a sign-out
  next = null;
  await w.go(at(now - 90e3, now - 1000));
  await w.message({ type: 'sentry-mate:clear' });
  assert.equal((await w.go(at(now - 90e3, now), stale)).headers.has('X-Sentry-Mate-Stale'), false);
});

test('the account time zone changed on another device: the kept answers of the old zone go before the page reads it', async () => {
  const w = worker();
  const stale = { headers: { 'X-Sentry-Mate-Stale-Ok': '1' } };
  const day = '/api/v1/cars/c1/statistics?period=day';
  let zone = 'Pacific/Auckland';
  // (the day the server puts 11:30 PM UTC on: the 13th in Auckland, the 12th in Los Angeles)
  const date = () => (zone === 'Pacific/Auckland' ? '2026-01-13' : '2026-01-12');
  w.answer = (url) => (url.endsWith('/me/preferences') ? json({ time_zone: zone }) : json({ time_zone: zone, label: date() }));
  await w.go('/api/v1/me/preferences');
  await w.go(day);
  // the same zone again (a reload): the kept answer stays
  await w.go('/api/v1/me/preferences');
  w.answer = () => { throw new TypeError('offline'); };
  assert.equal((await (await w.go(day, stale)).json()).label, '2026-01-13');

  // Los Angeles, chosen elsewhere; the page reloads: its preferences first, then its first reads stale-ok
  zone = 'America/Los_Angeles';
  w.answer = (url) => (url.endsWith('/me/preferences') ? json({ time_zone: zone }) : json({ time_zone: zone, label: date() }));
  assert.equal((await (await w.go('/api/v1/me/preferences')).json()).time_zone, 'America/Los_Angeles', 'the page gets them');
  const first = await w.go(day, stale);
  assert.equal(first.headers.has('X-Sentry-Mate-Stale'), false, 'never the Auckland answer');
  assert.deepEqual(await first.json(), { time_zone: 'America/Los_Angeles', label: '2026-01-12' });
  // the preferences themselves are kept (offline, the page still has them)
  w.answer = () => { throw new TypeError('offline'); };
  assert.equal((await (await w.go('/api/v1/me/preferences', stale)).json()).time_zone, 'America/Los_Angeles');
  // Automatic (null) is a zone of its own too
  zone = null;
  w.answer = () => json({ time_zone: null });
  await w.go('/api/v1/me/preferences');
  w.answer = () => { throw new TypeError('offline'); };
  await assert.rejects(w.go(day, stale), TypeError, 'nothing of Los Angeles kept');
});

test('signing out, a 401, a changed pack and the clear message drop what is kept', async () => {
  const w = worker();
  const stale = { headers: { 'X-Sentry-Mate-Stale-Ok': '1' } };
  const fill = async () => {
    w.answer = (url) => (url.includes('/api/') ? json({ ok: 1 }) : url.includes('/_v/') ? ownFile('f') : html('aaa'));
    await w.go('/', nav);
    await w.go('/_v/aaa/core/app.js');
    await w.go('/api/v1/cars');
  };
  const memoryHas = async () => {
    w.answer = () => { throw new TypeError('offline'); };
    return w.go('/api/v1/cars', stale).then(() => true, () => false);
  };
  await fill();
  w.answer = () => new Response(null, { status: 204 });
  assert.equal(await w.go('/api/v1/cars/c1', { method: 'PATCH' }), null, 'other changes go as they are');
  assert.ok(await memoryHas());

  w.answer = () => new Response(null, { status: 204 });
  await w.go('/api/v1/session', { method: 'DELETE' });
  assert.deepEqual([...w.caches.store.keys()], [], 'sign-out: everything');
  assert.equal(await memoryHas(), false);

  await fill();
  w.answer = () => json({ ok: 1 });
  await w.go('/api/v1/me/preferences', { method: 'PATCH' });
  assert.equal(w.caches.store.has('sm-shell-v2'), false, 'a change of preferences: the page');
  assert.ok(w.caches.store.has('sm-assets-v2'), 'but not the files');
  assert.equal(await memoryHas(), false);

  await fill();
  w.answer = () => new Response('{}', { status: 401, headers: { 'Content-Type': 'application/json' } });
  await w.go('/api/v1/fleet');
  assert.equal(w.caches.store.has('sm-shell-v2'), false, 'a 401: the page');
  assert.equal(await memoryHas(), false);

  await fill();
  await w.message({ type: 'sentry-mate:clear' });
  assert.deepEqual([...w.caches.store.keys()], []);
  assert.equal(await memoryHas(), false);
});

test('the car opened last, saved on its own, drops nothing; with anything beside it, or unreadable, everything as before', async () => {
  const stale = { headers: { 'X-Sentry-Mate-Stale-Ok': '1' } };
  const patch = async (body, status = 200) => {
    const w = worker();
    w.answer = (url) => (url.includes('/api/') ? json({ ok: 1 }) : html('aaa'));
    await w.go('/', nav);
    await w.message({ type: 'sentry-mate:warm' });
    await w.go('/api/v1/cars');
    w.asked.length = 0;
    w.answer = () => new Response('{}', { status, headers: { 'Content-Type': 'application/json' } });
    assert.equal((await w.go('/api/v1/me/preferences', { method: 'PATCH', body })).status, status);
    assert.deepEqual(w.asked, [`${ORIGIN}/api/v1/me/preferences`], 'the change goes to the server once');
    w.answer = () => { throw new TypeError('offline'); };
    const answers = await w.go('/api/v1/cars', stale).then(() => true, () => false);
    return { page: w.caches.store.has('sm-shell-v2'), answers };
  };
  assert.deepEqual(await patch('{"last_car":"c2"}'), { page: true, answers: true });
  assert.deepEqual(await patch('{"last_car":null}'), { page: true, answers: true });
  assert.deepEqual(await patch('{"last_car":"c2"}', 401), { page: false, answers: false }, 'the session is over');
  for (const body of ['{"units":{"distance":"mi"}}', '{"ui_pack":"other"}', '{"last_car":"c2","time_zone":"UTC"}', '{"main_car":"c2"}', '{}', '["last_car"]', 'null', '{"last_car"', undefined]) {
    assert.deepEqual(await patch(body), { page: false, answers: false }, String(body));
  }
});

/* ------------------------------------------------------------------ never stranded */

const offline = () => { throw new TypeError('Load failed'); };
// what a navigation got: its status, the worker's own page (X-Sentry-Mate-Worker) and its text
const got = async (res) => ({ status: res.status, own: res.headers.get('X-Sentry-Mate-Worker'), text: await res.text() });
const smCaches = (w) => [...w.caches.store.keys()].filter((n) => n.startsWith('sm-')).sort();

test('nothing kept and the network failing: a page of the worker\'s own, and it lets go of the site (never a failed navigation)', async () => {
  const w = worker();
  w.answer = (url) => (url.includes('/_v/') ? ownFile('f') : html('aaa'));
  await w.go('/', nav);
  await w.message({ type: 'sentry-mate:warm' });
  // a 401 on a read drops the kept page (an expired session); the files stay
  w.answer = () => new Response('{}', { status: 401, headers: { 'Content-Type': 'application/json' } });
  await w.go('/api/v1/cars');
  assert.equal(w.caches.store.has('sm-shell-v2'), false);
  assert.ok(w.caches.store.get('sm-assets-v2').size);
  // the phone's next visit: the worker's own request fails (a certificate it cannot get past, a VPN dropping)
  w.answer = offline;
  const res = await w.go('/cars/c1', nav);
  const page = await got(res);
  assert.equal(page.status, 200);
  assert.equal(page.own, 'reset');
  assert.match(page.text, /<meta http-equiv="refresh" content="2">/, 'it loads the address again, past the worker');
  assert.doesNotMatch(page.text, /<script/i);
  assert.match(res.headers.get('Cache-Control'), /no-store/);
  assert.equal(w.registration.unregistered, 1, 'unregistered: the reload goes to the network');
  assert.deepEqual(smCaches(w), [], 'every sm- cache went');
});

test('/original and a file\'s address while the network fails: an answer, never an error', async () => {
  const w = worker();
  w.answer = offline;
  assert.equal((await got(await w.go('/original', nav))).own, 'reset', '/original drops the kept page first');
  assert.equal(w.registration.unregistered, 1);
  const w2 = worker();
  w2.answer = offline;
  assert.equal((await got(await w2.go('/cars/c1/2026-01-12.csv', nav))).own, 'reset');
  assert.equal((await got(await w2.go('/_v/aaa/core/app.js', nav))).own, 'reset');
  // a file a page asks for (no navigation) still fails as the network did: the page handles its own errors
  await assert.rejects(w2.go('/favicon.svg'), TypeError);
});

test('with a page kept, a file\'s address offline tries again through the worker; the page stays', async () => {
  const w = worker();
  w.answer = () => html('aaa');
  await w.go('/', nav);
  await w.message({ type: 'sentry-mate:warm' });
  w.answer = offline;
  const page = await got(await w.go('/cars/c1/export.csv', nav));
  assert.equal(page.own, 'unreachable');
  assert.match(page.text, /content="5"/);
  assert.equal(w.registration.unregistered, 0);
  assert.ok(w.caches.store.get('sm-shell-v2').size, 'the kept page stays');
});

test('an answer a navigation cannot take (redirected) gives the worker\'s own page', async () => {
  const w = worker();
  w.answer = () => {
    const r = html('aaa');
    Object.defineProperty(r, 'redirected', { value: true });
    return r;
  };
  assert.equal((await got(await w.go('/cars/c1', nav))).own, 'reset');
});

test('offline with a page kept: the kept page every time, however often, and the offline copy stays', async () => {
  const caches = fakeCaches();
  let w = worker({ caches });
  w.answer = (url) => (url.includes('/_v/') ? ownFile('f') : html('aaa'));
  await w.go('/', nav);
  await w.message({ type: 'sentry-mate:warm' });
  const before = smCaches(w);
  w.answer = offline;
  // a home-screen app opened again and again with no signal, the browser stopping the worker in between
  for (let i = 0; i < 6; i++) {
    if (i === 3) { w = worker({ caches }); w.answer = offline; }
    const res = await w.go('/cars/c1', nav);
    assert.equal(res.headers.get('X-Sentry-Mate-Worker'), null, `open ${i + 1}: the kept page`);
    assert.match(await res.text(), /_v\/aaa/);
    assert.match(await (await w.go('/cars/c1?_fresh=k1', nav)).text(), /_v\/aaa/, 'a load past the cache too');
  }
  assert.equal(w.registration.unregistered, 0);
  assert.deepEqual(smCaches(w), before, 'nothing dropped');
});

test('a file\'s address offline with a page kept tries again as long as it takes, never dropping the copy', async () => {
  const w = worker();
  w.answer = () => html('aaa');
  await w.go('/', nav);
  await w.message({ type: 'sentry-mate:warm' });
  w.answer = offline;
  // (its own page reloads itself every 5 s: each reload is one more of these)
  for (let i = 0; i < 6; i++) assert.equal((await got(await w.go('/cars/c1/export.csv', nav))).own, 'unreachable');
  assert.equal(w.registration.unregistered, 0);
  assert.ok(w.caches.store.get('sm-shell-v2').size, 'the kept page stays');
  assert.match(await (await w.go('/cars/c1', nav)).text(), /_v\/aaa/, 'and still opens the app');
});

// sends the check as ui/shared/offline.js does; the worker's reply
async function checkReply(w) {
  let reply = null;
  await w.message({ type: 'sentry-mate:check' }, [{ postMessage: (m) => { reply = JSON.parse(JSON.stringify(m)); } }]);
  return reply;
}

test('the check: a worker whose own request fails while the page reached the server lets go of the site', async () => {
  const w = worker();
  w.answer = (url) => (url.includes('/_v/') ? ownFile('f') : html('aaa'));
  await w.go('/', nav);
  await w.message({ type: 'sentry-mate:warm' });
  // the page's own /health goes past the worker
  w.asked.length = 0;
  assert.equal(await w.go('/health'), null, 'not answered by the worker');
  assert.deepEqual(w.asked, []);
  // the worker reaches the server too: nothing changes
  w.answer = () => new Response('', { status: 200 });
  assert.deepEqual(await checkReply(w), { type: 'sentry-mate:check:done', letGo: false });
  w.answer = () => new Response('', { status: 503 });
  assert.deepEqual(await checkReply(w), { type: 'sentry-mate:check:done', letGo: false }, 'any answer is the server\'s');
  assert.equal(w.registration.unregistered, 0);
  assert.ok(w.caches.store.get('sm-shell-v2').size);
  // its own request fails (a certificate that does not hold for a worker's requests)
  w.asked.length = 0;
  w.answer = offline;
  assert.deepEqual(await checkReply(w), { type: 'sentry-mate:check:done', letGo: true });
  assert.deepEqual(w.asked, [`${ORIGIN}/health`]);
  assert.equal(w.registration.unregistered, 1);
  assert.deepEqual(smCaches(w), []);
});

test('a load that asks the network first takes the kept page when the network does not answer in time', async () => {
  const w = worker({ wait: (ms) => (ms === 8000 ? 20 : ms) });
  w.answer = () => html('aaa');
  await w.go('/', nav);
  await w.message({ type: 'sentry-mate:warm' });
  // a VPN dropping packets: the answer comes long after the wait (8 s here 20 ms)
  w.answer = () => new Promise((r) => setTimeout(() => r(html('bbb')), 300));
  assert.match(await (await w.go('/cars/c1?_fresh=k1', nav)).text(), /_v\/aaa/);
  assert.equal(w.registration.unregistered, 0);
});

test('/sw-reset goes to the network as it is, and the worker lets go of the site', async () => {
  const w = worker();
  w.answer = (url) => (url.includes('/_v/') ? ownFile('f') : html('aaa'));
  await w.go('/', nav);
  await w.message({ type: 'sentry-mate:warm' });
  assert.equal(await w.go('/sw-reset', nav), null, 'not answered by the worker');
  assert.equal(w.registration.unregistered, 1);
  assert.deepEqual(smCaches(w), []);
});

test('the worker is checked for updates past the cache, and again when the page comes back into view', async () => {
  const { g } = page();
  const opts = [];
  let updates = 0;
  let onVisible = null;
  const reg = { active: { postMessage: () => {} }, update: async () => { updates += 1; } };
  g.navigator.serviceWorker.register = async (url, o) => { opts.push(o); return reg; };
  g.navigator.serviceWorker.ready = Promise.resolve(reg);
  g.document = { readyState: 'complete', visibilityState: 'visible', addEventListener: (t, f) => { if (t === 'visibilitychange') onVisible = f; } };
  const realNow = Date.now;
  let now = realNow();
  Date.now = () => now;
  try {
    await registerServiceWorker(g);
    assert.deepEqual(opts, [{ scope: '/', updateViaCache: 'none' }]);
    onVisible();
    assert.equal(updates, 0, 'not again at once');
    now += 61 * 1000;
    g.document.visibilityState = 'hidden';
    onVisible();
    assert.equal(updates, 0, 'not when hidden');
    g.document.visibilityState = 'visible';
    onVisible();
    assert.equal(updates, 1);
    reg.update = async () => { throw new TypeError('Load failed'); };
    now += 61 * 1000;
    onVisible(); // quiet
    await new Promise((r) => setTimeout(r, 0));
  } finally {
    Date.now = realNow;
  }
});

// a page whose worker answers the check with `letGo`; `reached`: whether the page's own /health gets an answer
function checking({ reached = true, letGo = false, controlled = true } = {}) {
  const { g } = page();
  const sent = [];
  const store = {};
  let reloads = 0;
  g.location = { protocol: 'https:', origin: ORIGIN, href: `${ORIGIN}/cars/c1`, reload: () => { reloads += 1; } };
  g.localStorage = { getItem: (k) => store[k] ?? null, setItem: (k, v) => { store[k] = String(v); }, removeItem: (k) => { delete store[k]; } };
  g.fetch = async (url, o) => {
    sent.push(['fetch', url, o.cache]);
    if (!reached) throw new TypeError('Load failed');
    return new Response('', { status: 200 });
  };
  if (!controlled) g.navigator.serviceWorker.controller = null;
  const reg = { active: { postMessage: (m, ports) => {
    sent.push(['worker', m.type]);
    if (m.type === CHECK && ports) ports[0].postMessage({ type: `${CHECK}:done`, letGo });
  } } };
  g.navigator.serviceWorker.ready = Promise.resolve(reg);
  g.navigator.serviceWorker.register = async () => reg;
  return { g, sent, store, reloads: () => reloads };
}

test('the page reaches the server and so does the worker: nothing more', async () => {
  const p = checking();
  assert.ok(await registerServiceWorker(p.g));
  await new Promise((r) => setTimeout(r, 30));
  assert.deepEqual(p.sent, [['worker', 'sentry-mate:warm'], ['fetch', '/health', 'no-store'], ['worker', CHECK]]);
  assert.equal(p.reloads(), 0);
  assert.deepEqual(p.store, {});
});

test('offline the page reaches nothing and never asks the worker: the kept copy stays', async () => {
  const p = checking({ reached: false, letGo: true });
  await registerServiceWorker(p.g);
  await new Promise((r) => setTimeout(r, 30));
  assert.deepEqual(p.sent, [['worker', 'sentry-mate:warm'], ['fetch', '/health', 'no-store']]);
  assert.equal(p.reloads(), 0);
  assert.deepEqual(p.store, {});
});

test('a worker that cannot reach the server the page reached: no worker for a day, and the page loads itself past it', async () => {
  const p = checking({ letGo: true });
  await registerServiceWorker(p.g);
  await new Promise((r) => setTimeout(r, 30));
  assert.equal(p.reloads(), 1);
  const until = Number(p.store[HOLD_KEY]);
  assert.ok(until > Date.now() + 23 * 3600 * 1000 && until <= Date.now() + 24 * 3600 * 1000, String(until));
  // the next load registers no worker (it would only break the page's reads again)
  let registered = 0;
  p.g.navigator.serviceWorker.register = async () => { registered += 1; return null; };
  assert.equal(await registerServiceWorker(p.g), null);
  assert.equal(registered, 0);
  // once the day is over, it does again
  p.store[HOLD_KEY] = String(Date.now() - 1);
  await registerServiceWorker(p.g);
  assert.equal(registered, 1);
  // a page the worker does not control yet needs no reload
  const q = checking({ letGo: true, controlled: false });
  await registerServiceWorker(q.g);
  await new Promise((r) => setTimeout(r, 30));
  assert.equal(q.reloads(), 0);
  assert.ok(q.store[HOLD_KEY]);
});
