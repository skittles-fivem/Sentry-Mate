// A page opened without a link that warmed it (Back, Forward, another period: here the history API) sends its first
// reads side by side, in Chromium on the dev API server: with the list of cars (Statistics, Charges, Places, the Wall
// Connector report), of places (Drives) or a slow answer of the page itself (Trip) held back, the reads that
// depend on nothing in it are asked for all the same, and once everything is in no address was asked for twice;
// Back to Drives or Charges with more rows or another order reads the list once, as it was left. Battery's history is asked for while the chart library is held back (until the car opened
// last was saved: that outdates none of it), and Settings:
// Integrations' Stream Deck link with its first reads. A page's module and style sheet are asked for while its car is
// held back (Back, Forward) or, on the first page of a browser with no note that it was signed in, while the session
// is; Charges asks for the chart library as it mounts. A browser that was signed in at its last page also has its session's reads under way
// from boot.js, each sent once; so has one that lost the note but whose page the server marks as a session's
// (Server-Timing). A drive's series and route are asked for beside the drive, and the map library once the page is ready.
// On the first page of a browser that was signed in, the page's first reads and the chart library are asked for while the
// page's own module is still held back (core/first-reads.js), but nothing of the page before the session is known, nor for
// a signed-out browser or an account that may only set two-step sign-in up; and boot.js asks for the page's module and
// style sheet while core/app.js is held back. A press on a row of a table or on a period gets the page it opens ready,
// each address asked for once; a finger that scrolls over a row asks for nothing.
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
const OPTS = { skip: !playwright && 'Playwright is not installed', timeout: 420000 };

function devServer(...extra) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'),
      '--port', '0', '--freeze-clock', ...extra], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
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
// a path, or a path with some of its parameters ('places?sort=name'), against an address that was asked for
const asks = (url, want) => {
  const [a, b] = [url, want].map((x) => new URL(x, 'http://api/'));
  return a.pathname === b.pathname && [...b.searchParams].every(([k, v]) => a.searchParams.get(k) === v);
};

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
  // (the drives of every car together, the stops, and the table's first page, which is drawn after them)
  ['/places', 'places', (u) => u.pathname === '/api/v1/cars' && u.searchParams.get('sort') === 'name',
    ['places/suggestions', 'places?sort=drives', 'visits/places?cars=all', 'places?sort=name&dir=asc&limit=50']],
  // (the tables at the end of Trip; the Wall Connector's report beside the cars an admin may pick)
  ['/cars/c1/trip', 'trip', (u) => u.pathname === '/api/v1/cars/c1/trip',
    ['cars/c1/drives?sort=start&dir=asc&limit=50', 'cars/c1/charges?sort=start&dir=asc&limit=50']],
  ['/reports/wall-connector', 'wall-connector-report', (u) => u.pathname === '/api/v1/cars' && u.searchParams.get('sort') === 'name',
    ['wall-connector-report']],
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
        const missing = () => want.filter((p) => !asked.some((u) => asks(u, p)));
        while (missing().length && Date.now() < until) await page.waitForTimeout(50);
        assert.deepEqual(missing(), [], 'asked for while the first read is still held back');
        await saved;
        letGo();
        await readyAs(page, id);
        assert.deepEqual(twice(asked.filter((u) => want.some((p) => asks(u, p)))), [], 'no address twice');
        // (a warmed page of another length than the table's is another address: twice() does not see it)
        if (id === 'battery') assert.equal(asked.filter((u) => u.split('?')[0] === 'cars/c2/parked').length, 1, 'the parked spells once');
        assert.deepEqual(errors, []);
        await context.close();
      });
    }

    // Back to a list that was loaded on and put in another order: read ahead as the table asks for it (its rows and its
    // order), so once, not beside a first page nobody wants
    for (const [car, id, item, sort, by, held] of [
      ['c1', 'drives', 'drive', 'distance:desc', 'distance', (u) => u.pathname === '/api/v1/places'],
      ['c2', 'charges', 'charge', 'added:desc', 'energy', (u) => u.pathname === '/api/v1/cars' && u.searchParams.get('sort') === 'name'],
    ]) {
      await t.test(`Back to ${id} that were loaded on`, async () => {
        const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, serviceWorkers: 'block' });
        const page = await context.newPage();
        const errors = [], asked = [];
        page.on('pageerror', (e) => errors.push(e.message));
        // (the table's reads alone have a sort)
        page.on('request', (r) => { const u = new URL(r.url()); if (u.pathname === `/api/v1/cars/${car}/${id}` && u.searchParams.has('sort')) asked.push(u.searchParams); });
        const table = `.${id}-table tbody tr:not(.tbl-skel)`;
        const rows = (n) => page.waitForFunction(([x, least]) => document.querySelectorAll(x).length >= least, [table, n], { timeout: 30000 });
        await page.goto(`${server.origin}/cars/${car}/${id}?preset=all`);
        await readyAs(page, id);
        const sorted = page.waitForResponse((r) => new URL(r.url()).searchParams.get('sort') === by, { timeout: 30000 });
        await page.evaluate(([x, v]) => { const s = document.querySelector(`.${x}-table .tbl-sort-pick`); s.value = v; s.dispatchEvent(new Event('change')); }, [id, sort]);
        await sorted;
        await rows(25);
        await page.locator(`.${id}-table .tbl-foot button`).click();
        await rows(26); // (more than a page, however many there are)
        const n = await page.locator(table).count();
        await page.locator(`.${id}-table a.main:not(.place-link):not(.cost-link)`).nth(1).evaluate((a) => a.click());
        await readyAs(page, item);
        asked.length = 0;
        let letGo;
        const gate = new Promise((r) => { letGo = r; });
        await page.route(held, async (route) => { await gate; await route.continue().catch(() => {}); });
        await page.goBack();
        const until = Date.now() + 15000;
        while (!asked.length && Date.now() < until) await page.waitForTimeout(50);
        assert.equal(asked.length, 1, 'the list is asked for while the first read is held back');
        letGo();
        await readyAs(page, id);
        await rows(n);
        await page.waitForTimeout(500);
        assert.deepEqual(asked.map((q) => [q.get('sort'), q.get('dir'), q.get('limit')]), [[by, 'desc', String(n)]], 'and once');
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

    // a browser that was signed in at its last page: { page, got (files), asked (reads) }
    const signedIn = async (origin = server.origin) => {
      const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, serviceWorkers: 'block' });
      await context.addInitScript(() => { try { localStorage.setItem('sentrymate.signed-in', '1'); } catch { /* a frame without one */ } });
      const page = await context.newPage(), asked = [], errors = [];
      page.on('pageerror', (e) => errors.push(e.message));
      page.on('request', (r) => { const u = new URL(r.url()); if (u.pathname.startsWith('/api/v1/')) asked.push(u.pathname.slice(8) + u.search); });
      return { context, page, got: filesOf(page), asked, errors, open: (to) => page.goto(`${origin}${to}`, { waitUntil: 'commit' }) };
    };
    const drives = await (await fetch(`${server.origin}/api/v1/cars/c1/drives?limit=50`)).json();
    const drive = drives.items.find((x) => x.end_ms != null).id;
    const charges = await (await fetch(`${server.origin}/api/v1/cars/c1/charges?limit=50`)).json();
    const charge = charges.items.find((x) => x.end_ms != null).id;
    // [the address, its page, reads of its own, whether it draws with the chart library]
    const FIRST = [
      ['/', 'fleet', ['fleet/summary', 'fleet/attention', 'cars'], false],
      ['/?sort=name&state=parked', 'fleet', ['fleet/summary', 'fleet/attention', 'cars'], false],
      ['/cars/c1', 'car', ['cars/c1/now', 'cars/c1/statistics', 'cars/c1/series', 'cars/c1/activity', 'cars/c1/charges', 'cars/c1/timeline', 'cars/c1/charging-stats/curves'], true],
      ['/cars/c1/drives', 'drives', ['places', 'cars/c1/drives', 'cars/c1/drive-stats'], false],
      [`/cars/c1/drives/${drive}`, 'drive', [`cars/c1/drives/${drive}`, `cars/c1/drives/${drive}/track`, 'cars/c1/series'], true],
      ['/cars/c1/charges', 'charges', ['cars/c1/charges', 'cars/c1/charging-stats', 'charging-stats/places', 'cars/c1/charging-stats/dc-curve'], true],
      ['/charges', 'charges', ['charges', 'charging-stats', 'charging-stats/places'], true],
      [`/cars/c1/charges/${charge}`, 'charge', [`cars/c1/charges/${charge}`, `cars/c1/charges/${charge}/curve`], true],
      ['/cars/c1/battery', 'battery', ['cars/c1/battery', 'cars/c1/efficiency', 'cars/c1/battery/capacity', 'cars/c1/projected-range', 'cars/c1/parked'], true],
      ['/cars/c1/statistics', 'statistics', ['cars/c1/statistics', 'cars/c1/mileage', 'cars/c1/drives'], true],
      ['/statistics', 'statistics', ['statistics', 'cars/c1/mileage'], true],
      ['/cars/c1/timeline', 'timeline', ['cars/c1/states', 'cars/c1/activity', 'cars/c1/overlaps', 'cars/c1/timeline'], false],
      ['/cars/c1/thermal', 'thermal', ['cars/c1/thermal'], false],
      ['/settings/display', 'settings-display', ['about', 'ui-packs'], false],
      ['/settings/integrations', 'settings-integrations', ['settings/mqtt/status', 'integrations/stream-deck'], false],
    ];
    // (read again by the page itself: the car now, a health test under way, and readings that came in a while before)
    const AGAIN = new Set(['cars/c1/now', 'cars/c1/battery', 'cars/c1/thermal']);
    for (const [address, id, want, charts] of FIRST) {
      await t.test(`first page ${address}: its first reads do not wait for its module`, async () => {
        const { context, page, got, asked, errors, open } = await signedIn();
        const letGo = await hold(page, `/pages/${id}.js`);
        await open(address);
        const until = Date.now() + 15000;
        const missing = () => want.filter((p) => !asked.some((u) => u.split('?')[0] === p));
        while (missing().length && Date.now() < until) await page.waitForTimeout(50);
        assert.deepEqual(missing(), [], 'asked for while the module is held back');
        if (charts) await waitFor(page, got, ['/vendor/uplot/uPlot.iife.min.js', '/vendor/uplot/uPlot.min.css']);
        else assert.ok(!got.some((p) => p.includes('/uplot/')), 'no chart library for a page without a chart');
        letGo();
        await readyAs(page, id);
        assert.deepEqual(twice(asked.filter((u) => want.includes(u.split('?')[0]) && !AGAIN.has(u.split('?')[0]))), [], 'no address twice');
        assert.deepEqual(errors, []);
        await context.close();
      });
    }

    await t.test('nothing of the page is read before the account’s preferences are in', async () => {
      const { context, page, asked, errors, open } = await signedIn();
      const letGo = await hold(page, '/api/v1/me/preferences');
      await open('/cars/c1/statistics');
      const until = Date.now() + 15000;
      while (!asked.includes('cars/c1') && Date.now() < until) await page.waitForTimeout(50);
      await page.waitForTimeout(1500);
      assert.deepEqual(asked.filter((u) => u.startsWith('cars')), ['cars/c1'], 'the zone and the units are in the addresses');
      letGo();
      await readyAs(page, 'statistics');
      assert.deepEqual(twice(asked.filter((u) => /^cars\/c1\/(statistics|mileage)/.test(u))), []);
      assert.deepEqual(errors, []);
      await context.close();
    });

    await t.test('a signed-out browser with an old note, and an account that must set two-step sign-in up, read nothing of the page', async () => {
      const out = await devServer('--signed-out');
      try {
        const { context, page, asked, open } = await signedIn(out.origin);
        await open('/cars/c1/drives');
        await readyAs(page, 'sign-in');
        await page.waitForTimeout(500);
        assert.deepEqual(asked.filter((u) => u.startsWith('cars/c1/') || u.startsWith('places')), []);
        await context.close();
      } finally { await out.stop(); }
      const { context, page, asked, open } = await signedIn();
      await page.route((u) => u.pathname === '/api/v1/me', async (route) => {
        const res = await route.fetch();
        await route.fulfill({ response: res, json: { ...(await res.json()), two_step_setup_only: true } });
      });
      await open('/cars/c1/drives');
      await readyAs(page, 'two-step-setup');
      await page.waitForTimeout(500);
      assert.deepEqual(asked.filter((u) => u.startsWith('cars/c1/') || u.startsWith('places')), []);
      await context.close();
    });

    // a press that is held: what the page asked for by then, and that opening it asks for none of it again
    const wanted = async (page, asked, paths, what) => {
      const until = Date.now() + 15000;
      const missing = () => paths.filter((p) => !asked.some((u) => u.split('?')[0] === p));
      while (missing().length && Date.now() < until) await page.waitForTimeout(50);
      assert.deepEqual(missing(), [], what);
    };
    const DRIVE = [`cars/c1/drives/${drive}`, `cars/c1/drives/${drive}/track`, 'cars/c1/series'];
    // a point of the drive's row with no link or button on it, in view
    const rowPoint = async (page) => {
      const row = page.locator(`tr[data-href$="/drives/${drive}"]`).first();
      await row.scrollIntoViewIfNeeded();
      const at = await row.evaluate((tr) => {
        for (const td of tr.cells) {
          const r = td.getBoundingClientRect(), x = r.left + 4, y = r.top + r.height / 2, hit = document.elementFromPoint(x, y);
          if (hit && tr.contains(hit) && !hit.closest('a, button, input, select, label')) return { x, y };
        }
        return null;
      });
      assert.ok(at, 'a free point in the row');
      return { row, at };
    };

    await t.test('a drive’s row pressed with the mouse gets the drive ready, once', async () => {
      const { context, page, asked, errors, open } = await signedIn();
      await open('/cars/c1/drives');
      await readyAs(page, 'drives');
      const { at } = await rowPoint(page);
      asked.length = 0;
      await page.mouse.move(at.x, at.y);
      await page.waitForTimeout(300);
      assert.deepEqual(asked.filter((u) => DRIVE.includes(u.split('?')[0])), [], 'a pointer that passes warms no row');
      await page.mouse.down();
      await wanted(page, asked, DRIVE, 'asked for while the button is still down');
      await page.mouse.up();
      await readyAs(page, 'drive');
      assert.deepEqual(twice(asked.filter((u) => DRIVE.includes(u.split('?')[0]))), [], 'no address twice');
      assert.deepEqual(errors, []);
      await context.close();
    });

    await t.test('a finger on a drive’s row: a scroll reads nothing, one that stays gets the drive ready', async () => {
      const { context, page, asked, errors, open } = await signedIn();
      await open('/cars/c1/drives');
      await readyAs(page, 'drives');
      const { row, at } = await rowPoint(page);
      const touch = (...events) => row.evaluate((tr, list) => {
        for (const [type, x, y] of list) tr.cells[0].dispatchEvent(new PointerEvent(type, { bubbles: true, isPrimary: true, pointerId: 7, pointerType: 'touch', clientX: x, clientY: y }));
      }, events);
      asked.length = 0;
      await touch(['pointerdown', at.x, at.y], ['pointermove', at.x, at.y - 30]);
      await page.waitForTimeout(400);
      await touch(['pointerdown', at.x, at.y], ['pointercancel', at.x, at.y]);
      await page.waitForTimeout(400);
      assert.deepEqual(asked.filter((u) => DRIVE.includes(u.split('?')[0])), [], 'a scroll');
      await touch(['pointerdown', at.x, at.y]);
      await wanted(page, asked, DRIVE, 'a finger that stays');
      await page.mouse.click(at.x, at.y);
      await readyAs(page, 'drive');
      assert.deepEqual(twice(asked.filter((u) => DRIVE.includes(u.split('?')[0]))), [], 'no address twice');
      assert.deepEqual(errors, []);
      await context.close();
    });

    // [the address, its page, a period that is not the one shown, reads of its own that go by the period]
    for (const [address, id, preset, want] of [
      ['/cars/c1/timeline', 'timeline', '30d', ['cars/c1/states', 'cars/c1/activity', 'cars/c1/timeline']],
      ['/cars/c1/drives', 'drives', '7d', ['cars/c1/drives', 'cars/c1/drive-stats']],
    ]) {
      await t.test(`a period pressed on ${address} gets the page ready with it, once`, async () => {
        const { context, page, asked, errors, open } = await signedIn();
        await open(address);
        await readyAs(page, id);
        await page.locator('.topbar .period-btn').click();
        await page.waitForTimeout(500); // (the picker is open and still)
        const box = await page.locator(`.period-preset[data-href*="preset=${preset}"]`).boundingBox();
        await page.evaluate(() => { window.__old = document.querySelector('main').querySelector('h1'); });
        asked.length = 0;
        await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
        await page.mouse.down();
        await wanted(page, asked, want, 'asked for while the button is still down');
        await page.mouse.up();
        await page.waitForURL((u) => u.searchParams.get('preset') === preset, { timeout: 15000 });
        await page.waitForFunction((x) => !window.__old.isConnected && document.documentElement.dataset.ready === x, id, { timeout: 30000 });
        assert.deepEqual(twice(asked.filter((u) => want.includes(u.split('?')[0]))), [], 'no address twice');
        assert.equal(asked.filter((u) => u.split('?')[0] === want.at(-1)).length, 1, 'nor one that differs by its end');
        assert.deepEqual(errors, []);
        await context.close();
      });
    }

    await t.test('Statistics asks for the chart library with its first reads', async () => {
      const { context, page, got, open } = await signedIn();
      const letGo = await hold(page, '/api/v1/cars/c1/statistics');
      await open('/cars/c1/statistics');
      await waitFor(page, got, ['/vendor/uplot/uPlot.iife.min.js']);
      letGo();
      await readyAs(page, 'statistics');
      await context.close();
    });

    await t.test('boot.js asks for the first page’s module and style sheet before the router is in', async () => {
      const { context, page, got, errors, open } = await signedIn();
      const letGo = await hold(page, '/core/app.js');
      await open('/cars/c1/efficiency');
      await waitFor(page, got, EFFICIENCY);
      letGo();
      await readyAs(page, 'efficiency');
      assert.equal(got.filter((p) => p === EFFICIENCY[0]).length, 1, 'the module once');
      assert.equal(await page.evaluate(() => document.querySelectorAll('link[data-page-css="efficiency"]').length), 1, 'one style sheet');
      assert.ok(await sheetOn(page, 'efficiency'), 'its style sheet alone is on');
      assert.deepEqual(errors, []);
      await context.close();
    });

    await t.test('a style sheet boot.js asked for that failed is asked for again', async () => {
      const { context, page, open } = await signedIn();
      const letGo = await hold(page, '/core/app.js');
      let n = 0;
      await page.route((u) => u.pathname === EFFICIENCY[1], (route) => (n++ === 0 ? route.abort('failed') : route.continue()));
      const failed = page.waitForEvent('requestfailed', { predicate: (r) => new URL(r.url()).pathname === EFFICIENCY[1], timeout: 15000 });
      await open('/cars/c1/efficiency');
      await failed;
      await page.waitForFunction(() => !document.querySelector('link[data-page-css="efficiency"]'), null, { timeout: 15000 });
      letGo();
      await readyAs(page, 'efficiency');
      assert.ok(await page.evaluate(() => document.querySelector('link[data-page-css="efficiency"]').sheet?.cssRules.length > 0), 'the page has its style');
      await context.close();
    });
  } finally {
    await browser.close();
    await server.stop();
  }
});
