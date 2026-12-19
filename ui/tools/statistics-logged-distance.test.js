// Statistics of every built-in pack (Instrument; the others are archived) in Chromium on the dev API server, given a
// `/statistics` answer the made-up cars do not give: periods with drives logged but every odometer reading left out
// (`distance_odometer_km` null, `completeness.odometer_dropped` above 0). Each such row shows the logged distance
// with a note that it is the logged one, and the period's Distance total is the logged distance and says so: never
// a blank or 0 by odometer. And with one row, the Totals' net and gross consumption are that row's own: over the
// distance of its drives with energy, not over every logged km. Made-up data only.
// Run: node --test ui/tools/statistics-logged-distance.test.js. Skipped when Playwright is not installed.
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

/** The number of a cell or figure as shown, its unit and spaces left out. */
const figure = (text) => (/[\d.,]+/.exec(text) || [''])[0];

const ROW_NOTE = 'logged; no odometer';
const TOTAL_NOTE = 'logged distance: no odometer reading was usable';

for (const pack of BUILTIN_PACKS) {
  test(`${pack}: Statistics shows the logged distance, and says so, where no odometer reading was usable`, { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const cars = await (await context.request.get(`${server.origin}/api/v1/cars`)).json();
      const car = (cars.items || cars)[0].id;
      const page = await context.newPage();
      const errors = [];
      page.on('pageerror', (e) => errors.push(e.message));
      // every period with drives: its odometer readings all left out
      let changed = 0, logged = 0;
      await page.route((u) => u.pathname === `/api/v1/cars/${car}/statistics`, async (route) => {
        const res = await route.fetch();
        const body = await res.json();
        for (const r of body.items || []) {
          if ((r.distance_logged_km ?? 0) > 0) {
            r.distance_odometer_km = null;
            r.completeness = { ...(r.completeness || {}), odometer_dropped: 2 };
            changed += 1;
            logged += r.distance_logged_km;
          }
        }
        await route.fulfill({ response: res, json: body });
      });
      await page.goto(`${server.origin}/cars/${encodeURIComponent(car)}/statistics`);
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'statistics', null, { timeout: 30000 });
      assert.ok(changed > 0 && logged > 0, 'the made-up car has periods with drives');

      // the rows: the logged distance with the note, never a blank by odometer
      const notes = await page.locator('.st-table .sub', { hasText: ROW_NOTE }).count();
      assert.ok(notes > 0, `no row says "${ROW_NOTE}"`);
      const cell = page.locator('.st-table .cell-text', { has: page.locator('.sub', { hasText: ROW_NOTE }) }).first();
      assert.match(await cell.getAttribute('title'), /logged drives/);
      assert.doesNotMatch(await cell.locator('.main').textContent(), /^\s*—\s*$/);

      // the total: the logged distance, saying so, and the readings left out
      const total = page.locator('.st-totals .metric', { has: page.locator('.metric-label', { hasText: /^Distance$/ }) });
      const explain = await total.locator('.explain').textContent();
      assert.ok(explain.includes(TOTAL_NOTE), explain);
      assert.match(explain, /odometer readings? left out/);
      assert.doesNotMatch(await total.locator('.metric-value').textContent(), /—|No odometer reading/);
      assert.deepEqual(errors, []);
      await context.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });
}

for (const pack of BUILTIN_PACKS) {
  test(`${pack}: Statistics totals of one row are that row's own net and gross consumption`, { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const cars = await (await context.request.get(`${server.origin}/api/v1/cars`)).json();
      const car = (cars.items || cars)[0].id;
      const page = await context.newPage();
      // one period: 1,000 km logged, 900 of them in drives with energy (180 kWh driving, 18 kWh parked)
      await page.route((u) => u.pathname === `/api/v1/cars/${car}/statistics`, async (route) => {
        const res = await route.fetch();
        const body = await res.json();
        const one = (body.items || []).slice(0, 1).map((r) => ({
          ...r, drives: 10, distance_logged_km: 1000, distance_with_energy_km: 900, energy_used_kwh: 180, energy_standing_kwh: 18,
          net_wh_per_km: 200, gross_wh_per_km: 220, overhead_pct: 10,
        }));
        await route.fulfill({ response: res, json: { ...body, items: one, next: null } });
      });
      await page.goto(`${server.origin}/cars/${encodeURIComponent(car)}/statistics`);
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'statistics', null, { timeout: 30000 });
      for (const [label, column] of [['Net consumption', 'Net'], ['Gross consumption', 'Gross']]) {
        const total = page.locator('.st-totals .metric', { has: page.locator('.metric-label', { hasText: new RegExp(`^${label}$`) }) });
        const cell = page.locator(`.st-table tbody td[data-label="${column}"]`).first();
        const [inTotal, inRow] = [figure(await total.locator('.metric-value').textContent()), figure(await cell.textContent())];
        assert.ok(inRow, `no ${label} in the row`);
        assert.equal(inTotal, inRow, label);
      }
      await context.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });
}
