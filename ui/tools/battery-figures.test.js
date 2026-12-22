// The Battery page of every built-in pack (Instrument; the others are archived) in Chromium on the dev API server, with an answer of `/battery` the made-up
// cars do not give: a capacity that reads above the value when new (the server then answers no loss, full health
// and the note `reading_above_new`), and logged charges of no known kind (`lifetime.unknown_kwh`). Every pack says
// why no loss is shown, and shows the charges of no known kind as their own part of the energy into the pack,
// not as AC. Without them the page says neither.
// Its list of parked spells starts with 20 of them and loads the rest as its box is scrolled to its end.
// Run: node --test ui/tools/battery-figures.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const { BUILTIN_PACKS } = require('./builtin-packs');
const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

function devServer(pack) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', pack),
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

const ABOVE = /reads above the value when new/i;
const UNKNOWN = /kind not known/i;

/** The Battery page's text once it is ready and `wanted` (or nothing more) has been drawn. */
async function batteryText(context, origin, car, change, wanted) {
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  if (change) {
    await page.route((u) => u.pathname === `/api/v1/cars/${car}/battery`, async (route) => {
      const res = await route.fetch();
      if (res.status() === 304) return route.fulfill({ response: res }); // (an unchanged answer, 304, has no body: the page keeps the one it has, this test's)
      const body = await res.json();
      change(body);
      await route.fulfill({ response: res, json: body });
    });
  }
  await page.goto(`${origin}/cars/${encodeURIComponent(car)}/battery`);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'battery', null, { timeout: 30000 });
  if (wanted.length) {
    await page.waitForFunction((res) => res.every((r) => new RegExp(r, 'i').test(document.body.innerText)), wanted.map((r) => r.source), { timeout: 20000 });
  } else {
    await page.waitForLoadState('networkidle', { timeout: 20000 });
  }
  const text = await page.evaluate(() => document.body.innerText);
  assert.deepEqual(errors, []);
  await page.close();
  return text;
}

for (const pack of BUILTIN_PACKS) {
  test(`${pack}: Battery says why no loss is shown, and shows charges of no known kind as their own part`, { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const cars = await (await context.request.get(`${server.origin}/api/v1/cars`)).json();
      const car = (cars.items || cars)[0].id;

      // as the made-up car is: a loss, every charge AC or DC
      const plain = await batteryText(context, server.origin, car, null, []);
      assert.doesNotMatch(plain, ABOVE);
      assert.doesNotMatch(plain, UNKNOWN);

      const text = await batteryText(context, server.origin, car, (b) => {
        Object.assign(b.capacity, { difference_kwh: -4, degradation_pct: 0, health_pct: 100 });
        b.notes = [...(b.notes || []), 'reading_above_new'];
        b.lifetime.unknown_kwh = 4321;
        b.lifetime.charged_kwh += 4321;
      }, [ABOVE, UNKNOWN]);
      assert.match(text, ABOVE);
      assert.match(text, UNKNOWN);
      // the energy of those charges is on the page (4,321 kWh, or 4.32 MWh, however the pack writes it)
      assert.match(text.replace(/[\s,.\u00a0\u202f]/g, ''), /432/, 'the energy of the charges of no known kind');
      await context.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });
}

for (const pack of BUILTIN_PACKS) {
  test(`${pack}: Battery's parked spells come a first page at a time, and the rest as their box is scrolled to its end`, { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: 'block' });
      const api = `${server.origin}/api/v1/cars/c1/parked`;
      const newest = (await (await context.request.get(`${api}?limit=60`)).json()).items;
      assert.equal(newest.length, 60, 'the made-up car has more than two pages of spells');
      const page = await context.newPage();
      const errors = [], asked = [];
      page.on('pageerror', (e) => errors.push(e.message));
      page.on('request', (r) => { const u = new URL(r.url()); if (u.pathname === '/api/v1/cars/c1/parked') asked.push(u); });
      // a period of about 50 spells
      await page.goto(`${server.origin}/cars/c1/battery?from=${newest[49].start_ms}&to=${newest[0].start_ms}`);
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'battery', null, { timeout: 30000 });
      assert.equal(asked.length, 1, `one read of the spells before the page is ready: ${asked.map((u) => u.search).join(' ')}`);
      const all = new URL(asked[0]);
      all.searchParams.set('limit', '500');
      const total = (await (await context.request.get(all.href)).json()).items.length;
      assert.ok(total > 40, `a list of three pages: ${total}`);
      const rows = page.locator('.vd-table .tbl-box tbody tr');
      assert.equal(await rows.count(), 20, 'the first page');
      assert.match(await page.locator('.vd-table .tbl-count').innerText(), /^20 shown$/);
      const until = Date.now() + 30000;
      while (await rows.count() < total && Date.now() < until) {
        await page.locator('.vd-table .tbl-box').evaluate((e) => { e.scrollTop = e.scrollHeight; });
        await page.waitForTimeout(50);
      }
      assert.equal(await rows.count(), total, 'every spell, once');
      await page.waitForFunction((n) => document.querySelector('.vd-table .tbl-count').textContent === `${n} rows`, total, { timeout: 5000 });
      assert.deepEqual(errors, []);
      await context.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });
}
