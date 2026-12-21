// A page opened without a link that warmed it (Back, Forward, another period: here the history API) sends its first
// reads side by side, in Chromium on the dev API server: with the list of cars (Statistics, Charges) or of places
// (Drives) held back, the reads that depend on nothing in it are asked for all the same, and once everything is in no
// address was asked for twice. Battery's history is asked for while the chart library is held back (until the car opened
// last was saved: that outdates none of it), and Settings:
// Integrations' Stream Deck link with its first reads. A page's module and style sheet are asked for while its car is
// held back (Back, Forward) or, on the first page of a browser with no note that it was signed in, while the session
// is; Charges asks for the chart library as it mounts. A browser that was signed in at its last page also has its session's reads under way
// from boot.js, each sent once; so has one that lost the note but whose page the server marks as a session's
// (Server-Timing). A drive's series and route are asked for beside the drive, and the map library once the page is ready.
// Run: node --test ui/tools/reads-ahead.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const { pathToFileURL } = require('url');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const OPTS = { skip: !playwright && 'Playwright is not installed', timeout: 180000 };

function devServer() {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'),
      '--port', '0', '--freeze-clock'], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
    let out = '', err = '';
    const timer = setTimeout(() => { child.kill('SIGKILL'); reject(new Error(`no dev server in 60 s: ${err}`)); }, 60000);
    child.stderr.on('data', (d) => { err = (err + d).slice(-5000); });
    child.stdout.on('data', (d) => {
      out += d;
      const m = /listening on (http:\/\/\S+?)\/?\s/.exec(out);
      if (m) {
        clearTimeout(timer);
        resolve({ origin: m[1], stop: () => new Promise((r) => { child.once('exit', r); child.kill('SIGTERM'); }) });
      }
    });
    child.once('exit', (code) => { clearTimeout(timer); reject(new Error(`the dev server stopped (${code}): ${err}`)); });
  });
}

const readyAs = (page, id) => page.waitForFunction((want) => document.documentElement.dataset.ready === want, id, { timeout: 30000 });
const twice = (urls) => urls.filter((u, i) => urls.indexOf(u) !== i);

// [the address, its page, the read held back, the paths asked for meanwhile, whether to hold it until last_car was saved]
const PAGES = [
  ['/cars/c1/statistics', 'statistics', (u) => u.pathname === '/api/v1/cars' && u.searchParams.get('sort') === 'name',
    ['cars/c1/statistics', 'cars/c1/mileage', 'cars/c1/drives']],
  ['/cars/c1/charges', 'charges', (u) => u.pathname === '/api/v1/cars' && u.searchParams.get('sort') === 'name',
    ['cars/c1/charges', 'cars/c1/charging-stats', 'charging-stats/places', 'cars/c1/charging-stats/dc-curve']],
  ['/cars/c1/drives', 'drives', (u) => u.pathname === '/api/v1/places', ['cars/c1/drives', 'cars/c1/drive-stats']],
  // (a car no page before opened: opening it saves it as last_car, 1.5 s later)
  ['/cars/c2/battery', 'battery', (u) => u.pathname.endsWith('/uPlot.iife.min.js'),
    ['cars/c2/battery/capacity', 'cars/c2/battery-level', 'cars/c2/projected-range', 'cars/c2/parked'], true],
  ['/settings/integrations', 'settings-integrations', (u) => u.pathname === '/api/v1/cars' && u.searchParams.get('sort') === 'name',
    ['integrations/stream-deck']],
];

// the router asks for pages/<id>.css beside pages/<id>.js, without knowing what the module says
test('every page of the menu has its module and its style sheet, and says so', async () => {
  const web = path.join(UI_DIR, 'packs', 'instrument', 'web');
  const { PAGES: pages } = await import(pathToFileURL(path.join(web, 'core', 'pages.js')).href);
  assert.ok(pages.length > 20);
  for (const { id } of pages) {
    assert.ok(fs.existsSync(path.join(web, 'pages', `${id}.css`)), `pages/${id}.css`);
    assert.match(fs.readFileSync(path.join(web, 'pages', `${id}.js`), 'utf8'), /^export const css = true;/m, `pages/${id}.js`);
  }
});

test('a page opened without a warmed link asks for its first reads side by side, each once', OPTS, async (t) => {
  const server = await devServer();
  const browser = await playwright.chromium.launch();
  try {
    for (const [address, id, held, want, saves] of PAGES) {
      await t.test(id, async () => {
        const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, serviceWorkers: 'block' });
        const page = await context.newPage();
        const errors = [], asked = [];
        page.on('pageerror', (e) => errors.push(e.message));
        await page.goto(`${server.origin}/help`);
        await readyAs(page, 'help');
        await page.waitForTimeout(500); // (never idle: the live stream stays open)
        let letGo;
        const gate = new Promise((r) => { letGo = r; });
        await page.route(held, async (route) => { await gate; await route.continue(); });
        page.on('request', (r) => { const u = new URL(r.url()); if (u.pathname.startsWith('/api/v1/')) asked.push(u.pathname.slice(8) + u.search); });
        const saved = saves ? page.waitForResponse((r) => r.request().method() === 'PATCH' && new URL(r.url()).pathname === '/api/v1/me/preferences', { timeout: 30000 }) : null;
        saved?.catch(() => {}); // (awaited below)
        await page.evaluate((to) => {
          delete document.documentElement.dataset.ready;
          history.pushState(null, '', to);
          window.dispatchEvent(new PopStateEvent('popstate', { state: null }));
        }, address);
        const until = Date.now() + 15000;
        const missing = () => want.filter((p) => !asked.some((u) => u.split('?')[0] === p));
        while (missing().length && Date.now() < until) await page.waitForTimeout(50);
        assert.deepEqual(missing(), [], 'asked for while the first read is still held back');
        await saved;
        letGo();
        await readyAs(page, id);
        assert.deepEqual(twice(asked.filter((u) => want.includes(u.split('?')[0]))), [], 'no address twice');
        assert.deepEqual(errors, []);
        await context.close();
      });
    }

    // the files of a page asked for so far (the dev server serves them at their own paths)
    const filesOf = (page) => {
      const got = [];
      page.on('request', (r) => { const p = new URL(r.url()).pathname; if (!p.startsWith('/api/')) got.push(p); });
      return got;
    };
    const waitFor = async (page, got, want) => {
      const until = Date.now() + 15000;
      const missing = () => want.filter((p) => !got.includes(p));
      while (missing().length && Date.now() < until) await page.waitForTimeout(50);
      assert.deepEqual(missing(), [], 'asked for while the answer before it is held back');
    };
    const hold = async (page, pathname) => {
      let letGo;
      const gate = new Promise((r) => { letGo = r; });
      await page.route((u) => u.pathname === pathname, async (route) => { await gate; await route.continue(); });
      return letGo;
    };
    const sheetOn = (page, id) => page.evaluate((x) => [...document.querySelectorAll('link[data-page-css]')].filter((l) => l.media === 'all').map((l) => l.dataset.pageCss).join() === x, id);
    const EFFICIENCY = ['/pages/efficiency.js', '/pages/efficiency.css']; // (no main section: nothing loads it on idle)

    await t.test('the first page’s files load while the session is checked', async () => {
      const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, serviceWorkers: 'block' });
      const page = await context.newPage();
      const errors = [], got = filesOf(page), api = [];
      page.on('pageerror', (e) => errors.push(e.message));
      page.on('request', (r) => { const p = new URL(r.url()).pathname; if (p.startsWith('/api/v1/cars/')) api.push(p); });
      const letGo = await hold(page, '/api/v1/setup');
      await page.goto(`${server.origin}/cars/c1/efficiency`, { waitUntil: 'commit' });
      await waitFor(page, got, EFFICIENCY);
      assert.deepEqual(api, [], 'nothing of a car is read by a browser that may be signed out');
      letGo();
      await readyAs(page, 'efficiency');
      assert.equal(got.filter((p) => p === EFFICIENCY[0]).length, 1, 'the module once'); // (a sheet turned on may be named again from the cache)
      assert.ok(await sheetOn(page, 'efficiency'), 'its style sheet alone is on');
      assert.deepEqual(errors, []);
      await context.close();
    });

    await t.test('a page’s files load while its car is read, and the page before keeps its style sheet meanwhile', async () => {
      const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, serviceWorkers: 'block' });
      const page = await context.newPage();
      const errors = [], got = filesOf(page);
      page.on('pageerror', (e) => errors.push(e.message));
      await page.goto(`${server.origin}/help`);
      await readyAs(page, 'help');
      // (past the seconds a kept answer of the car is taken for: the read goes out and is held)
      await page.evaluate(async () => { (await import('/shared/api.js')).clearApiCache(); });
      const letGo = await hold(page, '/api/v1/cars/c1');
      const car = page.waitForRequest((r) => new URL(r.url()).pathname === '/api/v1/cars/c1', { timeout: 15000 });
      await page.evaluate(() => {
        delete document.documentElement.dataset.ready;
        history.pushState(null, '', '/cars/c1/efficiency');
        window.dispatchEvent(new PopStateEvent('popstate', { state: null }));
      });
      await car;
      await waitFor(page, got, EFFICIENCY);
      assert.ok(await sheetOn(page, 'help'), 'the new sheet is off until the page is mounted');
      letGo();
      await readyAs(page, 'efficiency');
      assert.equal(got.filter((p) => p === EFFICIENCY[0]).length, 1, 'the module once'); // (a sheet turned on may be named again from the cache)
      assert.ok(await sheetOn(page, 'efficiency'), 'its style sheet alone is on');
      assert.deepEqual(errors, []);
      await context.close();
    });

    await t.test('a style sheet that failed while the car was read is asked for again', async () => {
      const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, serviceWorkers: 'block' });
      const page = await context.newPage();
      await page.goto(`${server.origin}/help`);
      await readyAs(page, 'help');
      await page.evaluate(async () => { (await import('/shared/api.js')).clearApiCache(); });
      const letGo = await hold(page, '/api/v1/cars/c1');
      let asked = 0;
      await page.route((u) => u.pathname === EFFICIENCY[1], (route) => (asked++ === 0 ? route.abort('failed') : route.continue()));
      const failed = page.waitForEvent('requestfailed', { predicate: (r) => new URL(r.url()).pathname === EFFICIENCY[1], timeout: 15000 });
      await page.evaluate(() => {
        delete document.documentElement.dataset.ready;
        history.pushState(null, '', '/cars/c1/efficiency');
        window.dispatchEvent(new PopStateEvent('popstate', { state: null }));
      });
      await failed;
      await page.waitForFunction(() => !document.querySelector('link[data-page-css="efficiency"]'), null, { timeout: 15000 });
      letGo();
      await readyAs(page, 'efficiency');
      assert.ok(await sheetOn(page, 'efficiency'));
      assert.ok(await page.evaluate(() => document.querySelector('link[data-page-css="efficiency"]').sheet?.cssRules.length > 0), 'the page has its style');
      await context.close();
    });

    await t.test('Charges asks for the chart library with its first reads', async () => {
      const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, serviceWorkers: 'block' });
      const page = await context.newPage();
      const got = filesOf(page);
      const letGo = await hold(page, '/api/v1/cars/c1/charging-stats');
      await page.goto(`${server.origin}/cars/c1/charges`, { waitUntil: 'commit' });
      await waitFor(page, got, ['/vendor/uplot/uPlot.iife.min.js']);
      letGo();
      await readyAs(page, 'charges');
      await context.close();
    });

    await t.test('a drive’s series and route are asked for beside the drive, the map library once the page is ready', async () => {
      const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, serviceWorkers: 'block' });
      const page = await context.newPage();
      const list = await (await page.request.get(`${server.origin}/api/v1/cars/c1/drives?limit=50`)).json();
      const drive = list.items.find((x) => x.end_ms != null).id;
      const errors = [], got = filesOf(page), asked = [];
      page.on('pageerror', (e) => errors.push(e.message));
      page.on('request', (r) => { const u = new URL(r.url()); if (u.pathname.startsWith('/api/v1/cars/c1/')) asked.push(u.pathname.slice(16) + u.search); });
      // (when the library is asked for: whether the page was ready then)
      let readyThen = null;
      await page.route((u) => u.pathname.endsWith('/maplibre-gl.mjs'), async (route) => {
        readyThen ??= await page.evaluate(() => document.documentElement.dataset.ready ?? 'not ready');
        await route.continue();
      });
      const letGo = await hold(page, `/api/v1/cars/c1/drives/${drive}`);
      await page.goto(`${server.origin}/cars/c1/drives/${drive}`, { waitUntil: 'commit' });
      await waitFor(page, got, ['/vendor/maplibre-gl/maplibre-gl.css', '/vendor/uplot/uPlot.iife.min.js']);
      const until = Date.now() + 15000;
      const want = ['series', `drives/${drive}/track`];
      const missing = () => want.filter((p) => !asked.some((u) => u.split('?')[0] === p));
      while (missing().length && Date.now() < until) await page.waitForTimeout(50);
      assert.deepEqual(missing(), [], 'asked for while the drive is held back');
      assert.ok(!got.some((p) => p.endsWith('/maplibre-gl.mjs')), 'the library waits');
      letGo();
      await readyAs(page, 'drive');
      const till = Date.now() + 15000;
      while (readyThen === null && Date.now() < till) await page.waitForTimeout(50);
      assert.equal(readyThen, 'drive');
      assert.deepEqual(twice(asked.filter((u) => want.includes(u.split('?')[0]))), [], 'no address twice');
      assert.deepEqual(errors, []);
      await context.close();
    });

    await t.test('MQTT publishing opened before its preview is in shows what is published once it is', async () => {
      const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, serviceWorkers: 'block' });
      const page = await context.newPage();
      const errors = [];
      page.on('pageerror', (e) => errors.push(e.message));
      const letGo = await hold(page, '/api/v1/settings/mqtt/preview');
      await page.goto(`${server.origin}/settings/integrations`);
      await readyAs(page, 'settings-integrations'); // (the Overview does not wait for it)
      await page.locator('#si-overview .co-row[href$="conn=mqtt"]').click();
      await page.locator('#si-conn #si-ha').waitFor({ state: 'attached' });
      letGo();
      for (const part of ['#si-topics .si-tree', '#si-values .si-values > *', '#si-ha-setup > *', '#si-entities .si-ents > *']) {
        await page.locator(`#si-conn ${part}`).first().waitFor({ state: 'attached', timeout: 15000 });
      }
      // opened again: the same parts, drawn once
      await page.locator('#si-conn .cd-back').click();
      await page.locator('#si-overview .co-row[href$="conn=mqtt"]').click();
      await page.locator('#si-conn #si-topics .si-tree').waitFor({ state: 'attached' });
      assert.equal(await page.locator('#si-topics .si-tree').count(), 1);
      assert.deepEqual(errors, []);
      await context.close();
    });

    await t.test('a browser with a session but no note of it sends its first reads when the server says so', async () => {
      for (const says of [true, false]) {
        const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, serviceWorkers: 'block' });
        const page = await context.newPage();
        const asked = [];
        page.on('request', (r) => { const p = new URL(r.url()).pathname; if (p.startsWith('/api/v1/')) asked.push(p.slice(8)); });
        await page.route((u) => u.pathname === '/cars/c1/drives', async (route) => {
          if (!route.request().isNavigationRequest()) { await route.continue(); return; }
          const res = await route.fetch();
          await route.fulfill({ response: res, headers: { ...res.headers(), ...(says ? { 'server-timing': 'signed-in' } : {}) } });
        });
        const letGo = await hold(page, '/core/app.js');
        await page.goto(`${server.origin}/cars/c1/drives`, { waitUntil: 'commit' });
        const first = ['cars/c1', 'maps/config', 'me', 'me/preferences', 'notices', 'setup'];
        const until = Date.now() + (says ? 15000 : 1500);
        while (asked.length < first.length && Date.now() < until) await page.waitForTimeout(50);
        assert.deepEqual([...asked].sort(), says ? first : [], says ? 'before the modules are in' : 'no note and no word of the server: nothing');
        letGo();
        await readyAs(page, 'drives');
        await context.close();
      }
    });

    await t.test('the reads boot.js sends are the ones the page takes', async () => {
      const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, serviceWorkers: 'block' });
      const page = await context.newPage();
      const errors = [], asked = [];
      page.on('pageerror', (e) => errors.push(e.message));
      await page.goto(`${server.origin}/cars/c1/drives`);
      await readyAs(page, 'drives');
      page.on('request', (r) => {
        if (r.isNavigationRequest()) { asked.length = 0; return; } // (what the page before still sent)
        const u = new URL(r.url());
        if (u.pathname.startsWith('/api/v1/')) asked.push(u.pathname.slice(8) + u.search);
      });
      await page.reload();
      await readyAs(page, 'drives');
      const first = ['setup', 'me', 'me/preferences', 'notices', 'cars/c1', 'maps/config'];
      assert.deepEqual(asked.slice(0, first.length).sort(), [...first].sort(), 'before any other read');
      for (const p of first) assert.equal(asked.filter((u) => u === p).length, 1, `${p} once`);
      assert.deepEqual(errors, []);
      await context.close();
    });
  } finally {
    await browser.close();
    await server.stop();
  }
});
