// A page opened without a link that warmed it (Back, Forward, another period: here the history API) sends its first
// reads side by side, in Chromium on the dev API server: with the list of cars (Statistics, Charges) or of places
// (Drives) held back, the reads that depend on nothing in it are asked for all the same, and once everything is in no
// address was asked for twice. A browser that was signed in at its last page also has its session's reads under way
// from boot.js, each sent once.
// Run: node --test ui/tools/reads-ahead.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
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

// [the address, its page, the read held back, the paths asked for meanwhile]
const PAGES = [
  ['/cars/c1/statistics', 'statistics', (u) => u.pathname === '/api/v1/cars' && u.searchParams.get('sort') === 'name',
    ['cars/c1/statistics', 'cars/c1/mileage', 'cars/c1/drives']],
  ['/cars/c1/charges', 'charges', (u) => u.pathname === '/api/v1/cars' && u.searchParams.get('sort') === 'name',
    ['cars/c1/charges', 'cars/c1/charging-stats', 'charging-stats/places', 'cars/c1/charging-stats/dc-curve']],
  ['/cars/c1/drives', 'drives', (u) => u.pathname === '/api/v1/places', ['cars/c1/drives', 'cars/c1/drive-stats']],
];

test('a page opened without a warmed link asks for its first reads side by side, each once', OPTS, async (t) => {
  const server = await devServer();
  const browser = await playwright.chromium.launch();
  try {
    for (const [address, id, held, want] of PAGES) {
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
        await page.evaluate((to) => {
          delete document.documentElement.dataset.ready;
          history.pushState(null, '', to);
          window.dispatchEvent(new PopStateEvent('popstate', { state: null }));
        }, address);
        const until = Date.now() + 15000;
        const missing = () => want.filter((p) => !asked.some((u) => u.split('?')[0] === p));
        while (missing().length && Date.now() < until) await page.waitForTimeout(50);
        assert.deepEqual(missing(), [], 'asked for while the first read is still held back');
        letGo();
        await readyAs(page, id);
        assert.deepEqual(twice(asked.filter((u) => want.includes(u.split('?')[0]))), [], 'no address twice');
        assert.deepEqual(errors, []);
        await context.close();
      });
    }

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
