// Tests for build.js: which build the server runs, and loading a page's files across an update.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { define } from './fake-browser.js';
import * as api from '../api.js';
import * as shared from '../build.js';

// a module of its own (its own "first build seen"), so the order of the test files does not matter
const fresh = async (tag) => import(`../build.js?${tag}`);

// a stand-in address for one test (taken away again after it: other files read globalThis.location)
let cleanup = null;
function fakeLocation(href, t) {
  if (t && !cleanup) { const before = Object.getOwnPropertyDescriptor(globalThis, 'location'); cleanup = () => { if (before) Object.defineProperty(globalThis, 'location', before); else delete globalThis.location; cleanup = null; }; t.after(cleanup); }
  const loc = { href, replaced: [], replace(u) { this.replaced.push(u); } };
  define('location', loc);
  return loc;
}
const flush = () => new Promise((r) => setTimeout(r, 5));

test('the first build seen is the loaded one; another one later means the server was updated', async () => {
  const b = await fresh('first');
  assert.equal(b.buildChanged(), false);
  b.observeBuild(null);
  b.observeBuild('');
  assert.equal(b.loadedBuild(), null);
  b.observeBuild('aaaa1111aaaa1111');
  b.observeBuild(' aaaa1111aaaa1111 ');
  assert.equal(b.buildChanged(), false);
  b.observeBuild('bbbb2222bbbb2222');
  assert.equal(b.buildChanged(), true);
  assert.deepEqual([b.loadedBuild(), b.serverBuild()], ['aaaa1111aaaa1111', 'bbbb2222bbbb2222']);
});

test('the API client hands each answer\'s build header over', async () => {
  const fetch = async () => new Response('{}', { status: 200, headers: { 'Content-Type': 'application/json', [shared.BUILD_HEADER]: 'cccc3333cccc3333' } });
  await api.createClient({ fetch }).get('cars');
  assert.equal(shared.serverBuild(), 'cccc3333cccc3333');
});

test('checkBuild asks /health without the cache and never rejects', async () => {
  const b = await fresh('check');
  const asked = [];
  await b.checkBuild({ fetch: async (u, o) => { asked.push([u, o.cache]); return new Response(null, { headers: { [b.BUILD_HEADER]: 'dddd' } }); } });
  assert.deepEqual(asked, [['/health', 'no-store']]);
  assert.equal(b.serverBuild(), 'dddd');
  assert.equal(await b.checkBuild({ fetch: async () => { throw new TypeError('Failed to fetch'); } }), 'dddd');
});

test('after an update the next page loads its address in full, not as a module', async (t) => {
  const b = await fresh('changed');
  const loc = fakeLocation('https://sm.example/cars/c1/health?x=1#keys', t);
  b.observeBuild('old');
  b.observeBuild('new');
  let imported = false;
  const p = b.loadPage(async () => { imported = true; return {}; });
  let settled = false;
  p.then(() => { settled = true; }, () => { settled = true; });
  await flush();
  assert.equal(imported, false);
  assert.equal(settled, false, 'the tab is going away: the router waits');
  assert.equal(loc.replaced.length, 1);
  const u = new URL(loc.replaced[0]);
  assert.equal(u.pathname, '/cars/c1/health');
  assert.equal(u.searchParams.get('x'), '1');
  assert.ok(u.searchParams.get(b.FRESH_PARAM), 'past the cache');
  assert.equal(u.hash, '#keys', 'the same place');
});

test('a page file that fails is tried once with a full load; a second failure is page_failed, not "no answer"', async (t) => {
  const b = await fresh('retry');
  sessionStorage.clear();
  const loc = fakeLocation('https://sm.example/cars/c1/health', t);
  const fail = () => Promise.reject(new TypeError('Failed to fetch dynamically imported module'));
  const up = { fetch: async () => ({ ok: true, headers: { get: () => null } }) };   // the server answers /health
  b.loadPage(fail, up);
  await flush();
  assert.equal(loc.replaced.length, 1, 'one more try, in full');
  // the page after that full load fails again
  fakeLocation('https://sm.example/cars/c1/health');
  await assert.rejects(b.loadPage(fail, up), (e) => e.code === 'page_failed' && e.status === 0 && b.isPageFailed(e)
    && /updated or a file could not load/.test(e.message) && e.cause instanceof TypeError);
  assert.equal(sessionStorage.getItem('sentrymate.page-retry'), null, 'Reload tries again from the start');
  // another page that fails gets its own try
  const loc2 = fakeLocation('https://sm.example/cars/c1/drives');
  b.loadPage(fail, up);
  await flush();
  assert.equal(loc2.replaced.length, 1);
  // and one that loads forgets the try
  const mod = { mount() {} };
  assert.equal(await b.loadPage(async () => mod), mod);
  assert.equal(sessionStorage.getItem('sentrymate.page-retry'), null);
});

test('a page file that fails while the server gives no answer is "no answer from the server": the tab stays, and tries afresh later', async (t) => {
  const b = await fresh('away');
  sessionStorage.clear();
  const loc = fakeLocation('https://sm.example/cars/c1/health', t);
  const fail = () => Promise.reject(new TypeError('Failed to fetch dynamically imported module'));
  const asked = [];
  const away = async (url, init) => { asked.push([url, init?.cache]); throw new TypeError('Failed to fetch'); };
  // the server is away (a restart, the network gone): a full load would put the browser's own error page there
  await assert.rejects(b.loadPage(fail, { fetch: away }), (e) => e.status === 0 && e.code === 'network' && !b.isPageFailed(e)
    && /server/i.test(e.message) && e.cause instanceof TypeError);
  assert.deepEqual(asked, [['/health', 'no-store']]);
  assert.equal(loc.replaced.length, 0, 'no full load while the server does not answer');
  assert.equal(sessionStorage.getItem('sentrymate.page-retry'), null, 'and it does not count as the one try');
  // one that never answers is given up on, too
  await assert.rejects(b.loadPage(fail, { fetch: () => new Promise(() => {}), awayAfterMs: 20 }), (e) => e.code === 'network');
  assert.equal(loc.replaced.length, 0);
  // the server is back and the file still fails: now the one full load
  b.loadPage(fail, { fetch: async () => ({ ok: true, headers: { get: () => null } }) });
  await flush();
  assert.equal(loc.replaced.length, 1);
  // an answer that is an error is an answer: the server is there
  sessionStorage.clear();
  const loc2 = fakeLocation('https://sm.example/cars/c1/drives');
  b.loadPage(fail, { fetch: async () => ({ ok: false, status: 503, headers: { get: () => null } }) });
  await flush();
  assert.equal(loc2.replaced.length, 1);
});

// a page that names its build (index.html's <meta name="sentry-mate-build">), for the modules imported while it is set
function namedPage(build, t) {
  const doc = globalThis.document;
  const had = Object.prototype.hasOwnProperty.call(doc, 'querySelector');
  const before = doc.querySelector;
  doc.querySelector = (sel) => (sel === `meta[name="${shared.BUILD_META}"]` ? { getAttribute: (a) => (a === 'content' ? build : null) } : null);
  t.after(() => { if (had) doc.querySelector = before; else delete doc.querySelector; });
}

test('a page drawn from a copy of an older build loads itself in full once while starting, never again for the same builds', async (t) => {
  sessionStorage.clear();
  namedPage('old0old0old0old0', t);
  const b = await fresh('named');
  assert.equal(b.loadedBuild(), 'old0old0old0old0', 'the page\'s own build, before any answer');
  const loc = fakeLocation('https://sm.example/settings/integrations?tab=x', t);
  b.observeBuild('old0old0old0old0');
  assert.equal(loc.replaced.length, 0, 'the same build: nothing to do');
  b.observeBuild('new1new1new1new1');
  assert.equal(loc.replaced.length, 1, 'the server runs another build: one full load');
  const u = new URL(loc.replaced[0]);
  assert.equal(u.pathname, '/settings/integrations');
  assert.equal(u.searchParams.get('tab'), 'x');
  assert.ok(u.searchParams.get(b.FRESH_PARAM), 'past the cache (the service worker asks the network first)');
  b.observeBuild('new1new1new1new1');
  assert.equal(loc.replaced.length, 1, 'once');

  // the document that comes back is the same old build (a cache that stays old): no second load, no loop
  const again = await fresh('named-again');
  const loc2 = fakeLocation('https://sm.example/settings/integrations', t);
  again.observeBuild('new1new1new1new1');
  assert.equal(loc2.replaced.length, 0);
  // the first page the router loads while starting: as a module (a load again would only bring the old copy back, in a loop)
  const mod = { mount() {} };
  assert.equal(await again.loadPage(async () => mod), mod, 'the first page loads as a module, as before');
  assert.equal(loc2.replaced.length, 0);
  // once it is drawn, the next page the person asks for is loaded in full (once per click: the guard is for the
  // load by itself only), never imported into the old page, so the two builds don't mix
  again.firstPageDrawn();
  let imported = false;
  again.loadPage(async () => { imported = true; return {}; });
  await flush();
  assert.equal(imported, false, 'not imported into the old page');
  assert.equal(loc2.replaced.length, 1, 'the page asked for loads in full');
  assert.ok(new URL(loc2.replaced[0]).searchParams.get(again.FRESH_PARAM));
  again.loadPage(async () => ({}));
  await flush();
  assert.equal(loc2.replaced.length, 2, 'and again for the next click, within the minute too');
});

test('a page that names its build waits for the next page once it is drawn or the person did something', async (t) => {
  sessionStorage.clear();
  namedPage('old2old2old2old2', t);
  const b = await fresh('named-drawn');
  const loc = fakeLocation('https://sm.example/settings/integrations', t);
  b.firstPageDrawn();
  b.observeBuild('new3new3new3new3');
  assert.equal(loc.replaced.length, 0, 'the page shown stays (a form may be half filled)');
  assert.equal(b.buildChanged(), true);
  // the next page: a full load, once
  b.loadPage(async () => ({}));
  await flush();
  assert.equal(loc.replaced.length, 1);
});

test('without storage a page that names its build loads nothing by itself (it could not tell it already did)', async (t) => {
  namedPage('old4old4old4old4', t);
  const b = await fresh('named-nostore');
  const loc = fakeLocation('https://sm.example/cars/c1/health', t);
  const desc = Object.getOwnPropertyDescriptor(globalThis, 'sessionStorage');
  Object.defineProperty(globalThis, 'sessionStorage', { configurable: true, get() { throw new Error('blocked'); } });
  t.after(() => Object.defineProperty(globalThis, 'sessionStorage', desc));
  b.observeBuild('new5new5new5new5');
  assert.equal(loc.replaced.length, 0);
  // the first page the router loads while starting: a module (it could not tell it already loaded for these builds)
  const mod = {};
  assert.equal(await b.loadPage(async () => mod), mod);
  assert.equal(loc.replaced.length, 0);
  // but once the first page is drawn, the next page the person asks for loads in full, as it does with storage:
  // a tab open across an update never imports a page module of the new build into the old page
  b.firstPageDrawn();
  let imported = false;
  b.loadPage(async () => { imported = true; return {}; });
  await flush();
  assert.equal(imported, false);
  assert.equal(loc.replaced.length, 1);
  assert.equal(new URL(loc.replaced[0]).pathname, '/cars/c1/health');
});

// a navigator.serviceWorker that records its 'message' listener, for the modules imported while it is set
function fakeServiceWorker(t) {
  const before = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
  const listeners = [];
  Object.defineProperty(globalThis, 'navigator', { configurable: true, value: { serviceWorker: { addEventListener: (type, fn) => { if (type === 'message') listeners.push(fn); } } } });
  t.after(() => { if (before) Object.defineProperty(globalThis, 'navigator', before); else delete globalThis.navigator; });
  return { send: (data) => listeners.forEach((fn) => fn({ data })), listeners };
}

test('a new service worker\'s message loads a tab that is still starting in full once, past the cache', async (t) => {
  const sw = fakeServiceWorker(t);
  const b = await fresh('worker-starting');
  assert.equal(sw.listeners.length, 1, 'the page listens to its worker');
  const loc = fakeLocation('https://sm.example/settings/integrations?tab=x', t);
  sw.send({ type: 'something-else' });
  sw.send(null);
  assert.equal(loc.replaced.length, 0, 'other messages are none of its business');
  sw.send({ type: b.WORKER_UPDATED });
  assert.equal(loc.replaced.length, 1, 'nothing drawn, nothing touched: nothing to lose');
  const u = new URL(loc.replaced[0]);
  assert.equal(u.pathname, '/settings/integrations');
  assert.equal(u.searchParams.get('tab'), 'x');
  assert.ok(u.searchParams.get(b.FRESH_PARAM), 'past the cache');
});

test('a new service worker\'s message leaves a drawn tab as it is and loads its next page in full', async (t) => {
  const sw = fakeServiceWorker(t);
  const b = await fresh('worker-drawn');
  const loc = fakeLocation('https://sm.example/cars/c1/health', t);
  b.firstPageDrawn(); // drawn (or clicked or typed in: the same flag)
  sw.send({ type: b.WORKER_UPDATED });
  assert.equal(loc.replaced.length, 0, 'the page shown stays (a form may be half filled)');
  assert.equal(b.buildChanged(), false, 'no new build was named: only the worker was replaced');
  let imported = false;
  b.loadPage(async () => { imported = true; return {}; });
  await flush();
  assert.equal(imported, false, 'the next page is not imported into the page the old worker kept');
  assert.equal(loc.replaced.length, 1);
  assert.equal(new URL(loc.replaced[0]).pathname, '/cars/c1/health');
  assert.ok(new URL(loc.replaced[0]).searchParams.get(b.FRESH_PARAM));
});

test('without a message from the worker a tab loads its pages as modules', async (t) => {
  fakeServiceWorker(t);
  const b = await fresh('worker-quiet');
  const loc = fakeLocation('https://sm.example/cars/c1', t);
  b.firstPageDrawn();
  const mod = {};
  assert.equal(await b.loadPage(async () => mod), mod);
  assert.equal(loc.replaced.length, 0);
});

test('the words of a page that could not load', () => {
  assert.equal(shared.PAGE_FAILED.code, 'page_failed');
  assert.equal(shared.PAGE_FAILED.title, 'Sentry Mate was updated or a file could not load');
  assert.equal(shared.PAGE_FAILED.action, 'Reload');
  assert.equal(shared.pageFailedError().status, 0);
});
