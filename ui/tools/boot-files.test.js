// Instrument's boot.js asks for the first page's own files before the router runs (Node only, no browser: the script runs
// in a made-up document):
//   - every address of ui/shared/state.js ROUTES gives the page the router opens for it, and an address of no page none;
//   - they are asked for once every core module is in (loaded or failed) and the server's list of chunks is read, or,
//     without preloads, once app.css is in (first.css says nothing); never twice, never when the router was first or a
//     service worker has them;
//   - the style sheet's link is the one the router's pageSheet() (ui/shared/prefetch.js) finds, stands behind app.css, and
//     goes when it failed;
//   - what the first paint takes from the address is what the router says of it later: the pages with a period, the
//     screens without the frame; and index.html's bars show in a browser known to be signed in alone.
// And what the router sends beside a page's module (core/first-reads.js) brings no page and no chart or map code into the
// core.
// Run: node --test ui/tools/boot-files.test.js
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const vm = require('vm');
const { pathToFileURL } = require('url');

const UI_DIR = path.dirname(__dirname);
const WEB = path.join(UI_DIR, 'packs', 'instrument', 'web');
const BOOT = fs.readFileSync(path.join(WEB, 'boot.js'), 'utf8');
const BASE = 'https://h.example/_v/abc/';
const FILES = 'CHART MAP;car 0 1;drives 0;help';

class Link {
  constructor(rel = '', href = '') { this.tagName = 'LINK'; this.rel = rel; this.href = href; this.attrs = {}; this.on = {}; this.gone = false; }
  setAttribute(k, v) { this.attrs[k] = v; }
  addEventListener(type, f) { (this.on[type] ??= []).push(f); }
  remove() { this.gone = true; }
  get relList() { return { supports: () => true }; }
}

/**
 * boot.js run at an address. core: the preloads in the document; meta: the server's list; appIn: app.css is read already;
 * says(link, type) tells an event; root: the attributes of <html>.
 */
function run(pathname, { core = ['core/c-A.js', 'core/c-B.js'], meta = FILES, worker = false, supports = true, appIn = true, signedIn = false, storage = true } = {}) {
  const first = new Link('stylesheet', `${BASE}first.css`), app = new Link('stylesheet', `${BASE}app.css`), attrs = {}, behind = [];
  app.nextSibling = null;
  app.parentNode = { insertBefore(l, next) { assert.equal(next, app.nextSibling); behind.push(l); added.push(l); links.push(l); } };
  const links = core.map((c) => new Link('modulepreload', BASE + c)), added = [], heard = { load: new Set(), error: new Set() };
  const root = { style: { setProperty() {}, getPropertyValue: () => '' }, setAttribute(k, v) { attrs[k] = v; }, removeAttribute() {}, getAttribute: () => null, clientWidth: 0 };
  const doc = {
    documentElement: root, currentScript: { src: `${BASE}boot.js` }, meta, appIn,
    head: { appendChild(l) { added.push(l); links.push(l); } },
    createElement: () => { const l = new Link(); if (!supports) Object.defineProperty(l, 'relList', { value: { supports: () => false } }); return l; },
    addEventListener(type, f, capture) { assert.equal(capture, true, 'link events do not bubble'); heard[type].add(f); },
    removeEventListener(type, f) { heard[type].delete(f); },
    querySelector(s) {
      if (s.startsWith('meta')) return doc.meta == null ? null : { content: doc.meta };
      return links.find((l) => 'data-page-css' in l.attrs && !l.gone) ?? null;
    },
    querySelectorAll: (s) => (s.includes('modulepreload') ? links.filter((l) => l.rel === 'modulepreload') : doc.appIn ? [first, app] : [first]),
  };
  vm.runInNewContext(BOOT, {
    window: { addEventListener() {}, dispatchEvent() {}, innerWidth: 390, innerHeight: 844, matchMedia: () => ({ matches: false }) },
    CustomEvent: class {}, document: doc, screen: { width: 390, height: 844 }, location: { pathname },
    navigator: { userAgent: '', serviceWorker: { controller: worker ? {} : null } },
    localStorage: { getItem(k) { if (!storage) throw new Error('blocked'); return signedIn && k === 'sentrymate.signed-in' ? '1' : null; }, setItem() {} },
  });
  const says = (target, type = 'load') => { for (const f of [...heard[type]]) f({ target, type }); };
  return {
    doc, links, says, sheet: app, first, behind, root: attrs, listens: () => heard.load.size > 0,
    asked: () => added.map((l) => `${l.rel} ${l.href.slice(BASE.length)}`), added,
  };
}
const pageOf = (pathname) => {
  const r = run(pathname);
  for (const l of [...r.links]) r.says(l);
  return /^modulepreload pages\/(.+)\.js$/.exec(r.asked()[0] || '')?.[1] ?? null;
};

test('every address gives the page the router opens for it', async () => {
  const { ROUTES, parseUrl } = await import(pathToFileURL(path.join(UI_DIR, 'shared', 'state.js')).href);
  const left = new Set(['sign-in', 'setup', 'two-step-setup']); // (the router's alone: core/router.js BARE)
  for (const { page, pattern } of ROUTES) {
    const at = pattern.replace(/:\w+/g, 'c%201');
    assert.equal(parseUrl(at).page, page);
    for (const p of [at, at === '/' ? '/' : `${at}/`]) assert.equal(pageOf(p), left.has(page) ? null : page, p);
  }
  for (const p of ['/no/such/page', '/cars', '/cars/c1/nothing', '/cars/c1/drives/1/2', '/constructor', '/cars/%E0%A4%A']) {
    assert.equal(parseUrl(p).page, 'not-found', p);
    assert.equal(pageOf(p), null, p);
  }
});

test('they are asked for once the core is in, with the page\'s chunks, and once', () => {
  const r = run('/cars/c1');
  r.says(r.sheet);
  r.says(r.links[0]);
  r.says(r.links[0]);
  assert.deepEqual(r.asked(), [], 'a core module is still on its way');
  r.says(r.links[1], 'error');
  assert.deepEqual(r.asked(), ['modulepreload pages/car.js', 'stylesheet pages/car.css', 'modulepreload core/c-CHART.js', 'modulepreload core/c-MAP.js']);
  assert.equal(r.listens(), false);
  // a page that needs no chunk of its own
  const h = run('/help');
  for (const l of [...h.links]) h.says(l);
  assert.deepEqual(h.asked(), ['modulepreload pages/help.js', 'stylesheet pages/help.css']);
});

test('not before the server\'s list of chunks is read', () => {
  const r = run('/cars/c1/drives', { meta: null });
  for (const l of [...r.links]) r.says(l);
  assert.deepEqual(r.asked(), []);
  r.doc.meta = FILES;
  r.says(new Link('preload', `${BASE}fonts/x.woff2`));
  assert.deepEqual(r.asked(), ['modulepreload pages/drives.js', 'stylesheet pages/drives.css', 'modulepreload core/c-CHART.js']);
});

test('without preloads app.css is what tells it', () => {
  for (const opts of [{ core: [], meta: null }, { supports: false }]) {
    const r = run('/cars/c1/drives', opts);
    r.says(new Link('preload', `${BASE}fonts/x.woff2`));
    r.says(r.sheet, 'error');
    assert.deepEqual(r.asked(), []);
    r.says(r.sheet);
    assert.deepEqual(r.asked().slice(0, 2), ['modulepreload pages/drives.js', 'stylesheet pages/drives.css']);
  }
});

test('first.css is not what tells it', () => {
  for (const opts of [{}, { core: [], meta: null }, { supports: false }]) {
    const r = run('/cars/c1/drives', opts);
    r.says(r.first);
    assert.deepEqual(r.asked(), []);
    assert.ok(r.listens());
  }
});

test('the page\'s style sheet stands behind app.css, and waits for it to be there', () => {
  const r = run('/cars/c1/drives', { appIn: false });
  for (const l of [...r.links]) r.says(l);
  assert.deepEqual(r.asked(), [], 'the core is in before the end of the page was read');
  r.doc.appIn = true;
  r.says(r.sheet);
  assert.deepEqual(r.asked(), ['modulepreload pages/drives.js', 'stylesheet pages/drives.css', 'modulepreload core/c-CHART.js']);
  assert.deepEqual(r.behind.map((l) => l.href), [`${BASE}pages/drives.css`]);
  // (a pack of its own whose app.css stands in the head: at the head's end, as pageSheet() has it)
  const h = run('/cars/c1/drives');
  h.sheet.parentNode = h.doc.head;
  for (const l of [...h.links]) h.says(l);
  assert.equal(h.asked().length, 3);
  assert.deepEqual(h.behind, []);
});

test('the address says before the first paint what the router says of its page later', async () => {
  const { ROUTES } = await import(pathToFileURL(path.join(UI_DIR, 'shared', 'state.js')).href);
  const { PAGES, showsPeriod } = await import(pathToFileURL(path.join(WEB, 'core', 'pages.js')).href);
  assert.ok(showsPeriod(PAGES.find((p) => p.id === 'health'), 'c1') && !showsPeriod(PAGES.find((p) => p.id === 'health'), null), 'the whole server has no period');
  for (const worker of [false, true]) {
    for (const { page, pattern } of ROUTES) {
      const info = PAGES.find((p) => p.id === page);
      for (const end of pattern === '/' ? [''] : ['', '/']) {
        const { root } = run(pattern.replace(/:\w+/g, 'c%201') + end, { worker });
        assert.equal('data-has-period' in root, showsPeriod(info, pattern.includes(':car')), `${pattern}: a period`);
        assert.equal(root['data-screen'], info.bare ? 'bare' : undefined, `${pattern}: without the frame`);
      }
    }
  }
  for (const p of ['/no/such/page', '/cars/%E0%A4%A']) {
    const { root } = run(p);
    assert.ok(!('data-has-period' in root) && !('data-screen' in root), p);
  }
});

test('index.html\'s bars show in a browser known to be signed in alone', () => {
  assert.equal(run('/cars/c1').root['data-frame'], 'empty');
  assert.equal(run('/cars/c1', { storage: false }).root['data-frame'], 'empty');
  assert.equal(run('/cars/c1', { signedIn: true }).root['data-frame'], undefined);
  assert.equal(run('/cars/c1', { signedIn: true, worker: true }).root['data-frame'], undefined);
});

test('nothing with a service worker, nor once the router asked', () => {
  const w = run('/cars/c1', { worker: true });
  assert.equal(w.listens(), false);
  const r = run('/cars/c1');
  const own = new Link('stylesheet', `${BASE}pages/car.css`);
  own.setAttribute('data-page-css', 'car');
  r.links.push(own);
  for (const l of [...r.links]) r.says(l);
  assert.deepEqual(r.asked(), []);
  assert.equal(r.listens(), false);
});

test('the style sheet is off, says when it is in, and goes when it failed', () => {
  const sheetOf = () => { const r = run('/cars/c1'); for (const l of [...r.links]) r.says(l); return r.added.find((l) => l.rel === 'stylesheet'); };
  const ok = sheetOf();
  assert.deepEqual([ok.media, ok.attrs], ['not all', { 'data-page-css': 'car' }]);
  for (const f of ok.on.load) f();
  assert.ok('data-loaded' in ok.attrs && !ok.gone);
  const bad = sheetOf();
  for (const f of bad.on.error) f();
  assert.ok('data-loaded' in bad.attrs && bad.gone);
});

test('the first reads bring only units and time into the core', async () => {
  const src = fs.readFileSync(path.join(WEB, 'core', 'first-reads.js'), 'utf8');
  assert.deepEqual([...src.matchAll(/^(?:import|export)\b.*\bfrom '([^']+)'/gm)].map((m) => m[1]).sort(), ['../shared/time.js', '../shared/units.js']);
  const { DECK_BASE } = await import(pathToFileURL(path.join(UI_DIR, 'shared', 'streamdeck.js')).href);
  assert.ok(src.includes(`ctx.api.get('${DECK_BASE}')`), 'the Stream Deck link is warmed at the address its page reads');
  // Statistics' groupings: the words are in the page, the ids here
  const groups = /const GROUPS = \[([\s\S]*?)\r?\n\];/.exec(fs.readFileSync(path.join(WEB, 'pages', 'statistics.js'), 'utf8'))[1];
  const ids = /const GROUP_IDS = \[([^\]]*)\]/.exec(src)[1];
  assert.deepEqual([...groups.matchAll(/^ {2}\['(\w+)'/gm)].map((m) => m[1]), [...ids.matchAll(/'(\w+)'/g)].map((m) => m[1]));
  // Timeline's kinds of entry the same way
  const looks = /const KIND = \{([\s\S]*?)\r?\n\};/.exec(fs.readFileSync(path.join(WEB, 'pages', 'timeline.js'), 'utf8'))[1];
  const kinds = /const TIMELINE_KINDS = \[([^\]]*)\]/.exec(src)[1];
  assert.deepEqual([...looks.matchAll(/^ {2}(\w+): \{/gm)].map((m) => m[1]), [...kinds.matchAll(/'(\w+)'/g)].map((m) => m[1]));
});

test('a page\'s first reads go out once for one ctx, and a page with none has none', async () => {
  const { firstReads } = await import(pathToFileURL(path.join(WEB, 'core', 'first-reads.js')).href);
  const asked = [];
  const api = { get: (p, q) => { asked.push([p, q]); return Promise.resolve({ ok: true }); } };
  const ctx = { api, carId: 'c 1' };
  await Promise.all([firstReads('thermal', ctx), firstReads('thermal', ctx)]);
  assert.deepEqual(asked, [['cars/c%201/thermal', { watch: 1 }]]);
  await firstReads('thermal', { ...ctx });
  assert.equal(asked.length, 2, 'another opening asks for itself');
  assert.equal(await firstReads('help', { api }), null);
  // (one that cannot be built is a failed read, not an error thrown at the router)
  await assert.rejects(firstReads('car', { api }));
});
