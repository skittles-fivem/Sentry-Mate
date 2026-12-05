// Car overview, The period: the Battery chart draws the battery % and the range, and under them, on the same time axis,
// the pack's own voltage and current (the current positive into the pack); no Usable line. The legend's chips say each
// one's lowest and highest, the hover says the values there, the Download CSV has the new columns and no Usable, and
// the panel fits a 390 px phone. Browser test in Chromium on the dev server with made-up data.
// Run: node --test ui/tools/overview-battery-chart.test.js. Skipped when Playwright is not installed.
'use strict';

const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const SKIP = !playwright && 'Playwright is not installed';

function devServer(extra) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'),
      '--port', '0', ...extra], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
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

let browser = null, server = null;
before(async () => {
  if (!playwright) return;
  browser = await playwright.chromium.launch();
  server = await devServer(['--freeze-clock']);
});
after(async () => {
  await browser?.close();
  await server?.stop();
});

const SIZES = [['desktop', { width: 1440, height: 900 }], ['phone', { width: 390, height: 844 }]];
const num = (s) => Number(s.replace(/[^\d.-]/g, '').replace(/^-?$/, 'NaN'));
const txt = async (loc) => (await loc.innerText()).replace(/\s+/g, ' ').trim(); // the units sit after a no-break space
const signed = (s) => (/[-−]/.test(s) ? -1 : 1) * Number(s.replace(/[^\d.]/g, ''));

for (const [name, viewport] of SIZES) {
  test(`Overview battery chart (${name}): no Usable; battery voltage and current with values under the battery and range`, { skip: SKIP, timeout: 120000 }, async () => {
    const context = await browser.newContext({ viewport, locale: 'en-US', timezoneId: 'America/Los_Angeles', isMobile: name === 'phone', hasTouch: name === 'phone', acceptDownloads: true });
    const page = await context.newPage();
    const faults = [];
    page.on('pageerror', (e) => faults.push(e.message));
    try {
      await page.goto(`${server.origin}/cars/c1`);
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 });
      const legend = page.locator('[aria-label="Battery chart series"]');
      await legend.locator('.legend-chip').first().waitFor({ timeout: 20000 });
      const keys = await legend.locator('.legend-chip').evaluateAll((els) => els.map((e) => e.dataset.series));
      assert.deepEqual(keys, ['soc', 'range', 'pack_v', 'pack_a'], keys.join(', '));
      const labels = await legend.locator('.legend-chip').evaluateAll((els) => els.map((e) => e.querySelector('span').textContent));
      assert.ok(!labels.some((l) => /usable/i.test(l)), `no Usable chip: ${labels.join(', ')}`);
      assert.deepEqual(labels.slice(2), ['Battery voltage', 'Battery current']);
      // each chip says the lowest and highest of the period, in V and A
      const idleV = await txt(legend.locator('[data-series="pack_v"] .legend-val:not(.steady-size)'));
      const idleA = await txt(legend.locator('[data-series="pack_a"] .legend-val:not(.steady-size)'));
      const mV = /^([\d,.]+) V – ([\d,.]+) V$/.exec(idleV);
      assert.ok(mV, `voltage chip: ${idleV}`);
      assert.ok(num(mV[1]) > 250 && num(mV[2]) < 500 && num(mV[1]) <= num(mV[2]), `a pack's voltage: ${idleV}`);
      const mA = /^([-−]?[\d,.]+) A – ([-−]?[\d,.]+) A$/.exec(idleA);
      assert.ok(mA, `current chip: ${idleA}`);
      assert.ok(signed(mA[1]) < 0, `the car drove in the period, so the current went out of the pack (below 0): ${idleA}`);

      // the pack's plot sits under the battery's, as wide, inside the screen, with the time axis
      const panel = page.locator('section:has(.chart--pack)');
      const batt = panel.locator('.chart--batt'), pack = panel.locator('.chart--pack');
      await pack.scrollIntoViewIfNeeded(); // the plots are drawn once they come into view
      await pack.locator('canvas').first().waitFor({ timeout: 15000 });
      const bb = await batt.boundingBox(), pb = await pack.boundingBox();
      assert.ok(pb && pb.width > 200 && pb.height > 60, `a plot of ${JSON.stringify(pb)}`);
      assert.ok(pb.y >= bb.y + bb.height - 1, `under the battery plot: ${JSON.stringify({ bb, pb })}`);
      assert.ok(Math.abs(pb.x - bb.x) < 1 && Math.abs(pb.width - bb.width) < 1, `as wide: ${JSON.stringify({ bb, pb })}`);
      assert.ok(pb.x >= 0 && pb.x + pb.width <= viewport.width + 1, `the plot fits the screen: ${JSON.stringify(pb)}`);
      const sideways = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
      assert.ok(sideways <= 0, `no sideways scroll: ${sideways} px`);

      // hover the pack's plot where the car sent readings: the chips say the voltage and current there
      const over = pack.locator('.u-over');
      await over.scrollIntoViewIfNeeded();
      const ob = await over.boundingBox();
      let v = '', a = '';
      for (let k = 1; k < 40 && !/\d V$/.test(v); k++) {
        await over.hover({ position: { x: (ob.width * k) / 40, y: ob.height / 2 } });
        v = await txt(legend.locator('[data-series="pack_v"] .legend-val:not(.steady-size)'));
        a = await txt(legend.locator('[data-series="pack_a"] .legend-val:not(.steady-size)'));
      }
      assert.match(v, /^[\d,.]+ V$/, `voltage at the cursor: ${v}`);
      assert.ok(num(v) > 250 && num(v) < 500, `voltage at the cursor: ${v}`);
      assert.match(a, /^[-−]?[\d,.]+ A$/, `current at the cursor: ${a}`);

      // Download CSV: the battery, the range, the pack's voltage and current; no Usable
      const csvBtn = panel.locator('.csv-btn');
      const [dl] = await Promise.all([page.waitForEvent('download', { timeout: 15000 }), csvBtn.click()]);
      const text = fs.readFileSync(await dl.path(), 'utf8').replace(/^﻿/, '');
      const head = text.split(/\r?\n/)[0];
      assert.ok(!/usable/i.test(head), `no Usable column: ${head}`);
      assert.match(head, /Battery voltage/);
      assert.match(head, /Battery current \(into the pack\)/);
      const cols = head.split(',');
      const vi = cols.findIndex((c) => /Battery voltage/.test(c));
      const rows = text.split(/\r?\n/).slice(1).filter(Boolean).map((r) => r.split(','));
      assert.ok(rows.some((r) => num(r[vi] || '') > 250), 'the CSV has voltages');
      assert.deepEqual(faults, []);
    } finally { await context.close(); }
  });
}
