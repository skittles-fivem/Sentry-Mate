// Car overview, The period: the Battery chart draws the battery % and the range, and under them, on the same time axis,
// the pack's own voltage and current (the current positive into the pack); no Usable line. The legend's chips say each
// one's lowest and highest (from the buckets' `.min` and `.max`, not their means), the hover says the values there, the
// Download CSV has the new columns (mean, lowest, highest) and no Usable, and the panel fits a 390 px phone; with 1 s
// buckets (no `.min` or `.max`) the CSV's lowest and highest are the mean and the chips the means' own; with no
// pack readings in the period (a Tesla API only car) the pack's plot and chips are left out and the note says why.
// A chip keeps its width while the pointer crosses the chart.
// Browser test in Chromium on the dev server with made-up data.
// Run: node --test ui/tools/overview-battery-chart.test.js. Skipped when Playwright is not installed.
'use strict';

const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const { atServerTime } = require('./page-clock');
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
const nn = (a) => (a || []).filter((v) => v != null);

// the Overview's series read (the one with the pack's fields) answered by the dev server, changed by `edit`
async function editSeries(page, edit) {
  const got = {};
  await page.route((url) => /\/api\/v1\/cars\/c1\/series$/.test(url.pathname) && /pack_a/.test(url.search), async (route) => {
    const res = await route.fetch();
    const body = await res.json();
    got.before = JSON.parse(JSON.stringify(body));
    edit(body);
    got.after = body;
    await route.fulfill({ response: res, json: body });
  });
  return got;
}

// a bucket's lowest and highest current, well outside any bucket's mean: the chip must show these
const LOW_A = -876.4, HIGH_A = 543.2;
const spikes = (body) => {
  const v = body.values, at = v.pack_a.map((x, i) => (x == null ? -1 : i)).filter((i) => i >= 0);
  v['pack_a.min'][at[0]] = LOW_A;
  v['pack_a.max'][at[at.length - 1]] = HIGH_A;
};

for (const [name, viewport] of SIZES) {
  test(`Overview battery chart (${name}): no Usable; battery voltage and current with values under the battery and range`, { skip: SKIP, timeout: 120000 }, async () => {
    const context = await browser.newContext({ viewport, locale: 'en-US', timezoneId: 'America/Los_Angeles', isMobile: name === 'phone', hasTouch: name === 'phone', acceptDownloads: true, serviceWorkers: 'block' });
    await atServerTime(context, server.origin);
    const page = await context.newPage();
    const faults = [];
    page.on('pageerror', (e) => faults.push(e.message));
    const got = await editSeries(page, spikes);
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
      // the chips' lowest and highest are the buckets' own (.min, .max), not the lowest and highest of their means
      const raw = got.before.values;
      assert.ok(nn(raw['pack_v.min']).length && nn(raw['pack_a.max']).length, `the series has .min and .max: ${Object.keys(raw).join(', ')}`);
      assert.ok(Math.min(...nn(raw.pack_a)) > LOW_A && Math.max(...nn(raw.pack_a)) < HIGH_A, 'no mean reaches the spikes');
      assert.ok(Math.abs(signed(mA[1]) - LOW_A) <= 1 && Math.abs(signed(mA[2]) - HIGH_A) <= 1, `current chip from pack_a.min and .max (${LOW_A}, ${HIGH_A}): ${idleA}`);
      const vMin = Math.min(...nn(raw['pack_v.min'])), vMax = Math.max(...nn(raw['pack_v.max']));
      assert.ok(Math.abs(num(mV[1]) - vMin) <= 0.5 && Math.abs(num(mV[2]) - vMax) <= 0.5, `voltage chip from pack_v.min and .max (${vMin}, ${vMax}): ${idleV}`);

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
      const cols = head.split(',').map((c) => c.replace(/^"|"$/g, ''));
      const col = (re) => { const k = cols.findIndex((c) => re.test(c)); assert.ok(k >= 0, `a column ${re}: ${head}`); return k; };
      const vi = col(/^Battery voltage \(mean\)/), ai = col(/^Battery current into the pack \(mean\)/);
      col(/^Battery voltage lowest/); col(/^Battery voltage highest/);
      const alo = col(/^Battery current lowest/), ahi = col(/^Battery current highest/);
      const rows = text.split(/\r?\n/).slice(1).filter(Boolean).map((r) => r.split(','));
      assert.ok(rows.some((r) => num(r[vi] || '') > 250), 'the CSV has voltages');
      assert.ok(rows.some((r) => r[ai] && Number.isFinite(num(r[ai]))), 'the CSV has currents');
      assert.ok(rows.some((r) => Math.abs(num(r[alo] || '') - LOW_A) <= 1), 'the CSV has the bucket\'s lowest current');
      assert.ok(rows.some((r) => Math.abs(num(r[ahi] || '') - HIGH_A) <= 1), 'the CSV has the bucket\'s highest current');
      assert.deepEqual(faults, []);
    } finally { await context.close(); }
  });
}

test('Overview battery chart: preferences that come again leave the chart as it is, and another theme draws it again', { skip: SKIP, timeout: 120000 }, async () => {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: 'en-US', timezoneId: 'America/Los_Angeles', serviceWorkers: 'block' });
  await atServerTime(context, server.origin);
  const page = await context.newPage();
  const faults = [];
  page.on('pageerror', (e) => faults.push(e.message));
  // counts the `prefs` events the page has dealt with
  await page.addInitScript(() => {
    window.__prefs = 0;
    const add = EventSource.prototype.addEventListener;
    EventSource.prototype.addEventListener = function (type, f, o) {
      return add.call(this, type, type === 'prefs' ? (ev) => { f(ev); window.__prefs++; } : f, o);
    };
  });
  // another device of the same account changes a preference
  const change = async (patch) => {
    const n = await page.evaluate(() => window.__prefs);
    const r = await page.request.patch(`${server.origin}/api/v1/me/preferences`, { headers: { 'X-Sentry-Mate': '1' }, data: patch });
    assert.equal(r.status(), 200, await r.text());
    await page.waitForFunction((x) => window.__prefs > x, n, { timeout: 15000 });
  };
  const same = () => page.evaluate(() => window.__drawn === document.querySelector('.chart--pack .u-over'));
  try {
    await page.goto(`${server.origin}/cars/c1`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 });
    const pack = page.locator('.chart--pack');
    await pack.scrollIntoViewIfNeeded();
    await pack.locator('canvas').first().waitFor({ timeout: 15000 });
    await page.evaluate(() => { window.__drawn = document.querySelector('.chart--pack .u-over'); });
    await change({ last_car: 'c2' });
    assert.equal(await same(), true, 'another car opened elsewhere: the chart on screen stays');
    const theme = await page.evaluate(() => document.documentElement.dataset.theme);
    await change({ theme: theme === 'light' ? 'dark' : 'light' });
    assert.equal(await same(), false, 'another theme: drawn again in its colours');
    await pack.locator('canvas').first().waitFor({ timeout: 15000 });
    assert.deepEqual(faults, []);
  } finally { await context.close(); }
});

test('Overview battery chart: buckets of 1 s (a period of 720 s or less) have no .min or .max, and the CSV\'s lowest and highest are the mean', { skip: SKIP, timeout: 120000 }, async () => {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: 'en-US', timezoneId: 'America/Los_Angeles', acceptDownloads: true, serviceWorkers: 'block' });
  await atServerTime(context, server.origin);
  const page = await context.newPage();
  const faults = [];
  page.on('pageerror', (e) => faults.push(e.message));
  // the server sends `.min` and `.max` only for buckets over 1 s: a short period's series has the plain columns alone
  const got = await editSeries(page, (body) => { for (const k of Object.keys(body.values)) if (/^pack_[va]\.(min|max)$/.test(k)) delete body.values[k]; });
  try {
    await page.goto(`${server.origin}/cars/c1`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 });
    const legend = page.locator('[aria-label="Battery chart series"]');
    await legend.locator('.legend-chip').first().waitFor({ timeout: 20000 });
    assert.ok(!Object.keys(got.after.values).some((k) => /^pack_[va]\./.test(k)), `no .min or .max sent: ${Object.keys(got.after.values).join(', ')}`);
    // the chips fall back to the means' lowest and highest
    const raw = got.after.values;
    const idleA = await txt(legend.locator('[data-series="pack_a"] .legend-val:not(.steady-size)'));
    const mA = /^([-−]?[\d,.]+) A – ([-−]?[\d,.]+) A$/.exec(idleA);
    assert.ok(mA, `current chip: ${idleA}`);
    assert.ok(Math.abs(signed(mA[1]) - Math.min(...nn(raw.pack_a))) <= 1 && Math.abs(signed(mA[2]) - Math.max(...nn(raw.pack_a))) <= 1, `current chip from the means: ${idleA}`);

    const panel = page.locator('section:has(.chart--pack)');
    const [dl] = await Promise.all([page.waitForEvent('download', { timeout: 15000 }), panel.locator('.csv-btn').click()]);
    const text = fs.readFileSync(await dl.path(), 'utf8').replace(/^﻿/, '');
    const lines = text.split(/\r?\n/).filter(Boolean);
    const cols = lines[0].split(',').map((c) => c.replace(/^"|"$/g, ''));
    const col = (re) => { const k = cols.findIndex((c) => re.test(c)); assert.ok(k >= 0, `a column ${re}: ${lines[0]}`); return k; };
    const vi = col(/^Battery voltage \(mean\)/), vlo = col(/^Battery voltage lowest/), vhi = col(/^Battery voltage highest/);
    const ai = col(/^Battery current into the pack \(mean\)/), alo = col(/^Battery current lowest/), ahi = col(/^Battery current highest/);
    const rows = lines.slice(1).map((r) => r.split(','));
    const withV = rows.filter((r) => r[vi]), withA = rows.filter((r) => r[ai]);
    assert.ok(withV.length && withA.length, 'the CSV has voltages and currents');
    // every row with a mean has its lowest and highest, the same as the mean; a row without one has neither
    for (const r of withV) assert.ok(r[vlo] === r[vi] && r[vhi] === r[vi], `voltage lowest and highest are the mean: ${r.join(',')}`);
    for (const r of withA) assert.ok(r[alo] === r[ai] && r[ahi] === r[ai], `current lowest and highest are the mean: ${r.join(',')}`);
    for (const r of rows.filter((x) => !x[ai])) assert.ok(!r[alo] && !r[ahi], `no current, no lowest or highest: ${r.join(',')}`);
    assert.deepEqual(faults, []);
  } finally { await context.close(); }
});

test('Overview battery chart: no pack readings in the period (Tesla API only) leaves the plot and chips out and says why', { skip: SKIP, timeout: 120000 }, async () => {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: 'en-US', timezoneId: 'America/Los_Angeles', serviceWorkers: 'block' });
  await atServerTime(context, server.origin);
  const page = await context.newPage();
  const faults = [];
  page.on('pageerror', (e) => faults.push(e.message));
  await editSeries(page, (body) => { for (const k of Object.keys(body.values)) if (/^pack_[va]/.test(k)) body.values[k] = body.values[k].map(() => null); });
  try {
    await page.goto(`${server.origin}/cars/c1`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 });
    const legend = page.locator('[aria-label="Battery chart series"]');
    await legend.locator('.legend-chip').first().waitFor({ timeout: 20000 });
    const keys = await legend.locator('.legend-chip').evaluateAll((els) => els.map((e) => e.dataset.series));
    assert.deepEqual(keys, ['soc', 'range'], keys.join(', '));
    const panel = page.locator('section:has(.chart--pack)');
    assert.equal(await panel.locator('.chart--pack').isVisible(), false, 'no empty plot with a made-up scale');
    const batt = panel.locator('.chart--batt');
    await batt.scrollIntoViewIfNeeded();
    await batt.locator('canvas').first().waitFor({ timeout: 15000 });
    const note = await txt(panel.locator('p.note'));
    assert.match(note, /Battery voltage and current: none in this period/);
    assert.match(note, /car’s own logs/);
    assert.deepEqual(faults, []);
  } finally { await context.close(); }
});

test('Overview battery chart: a chip keeps its width while the pointer crosses the chart', { skip: SKIP, timeout: 120000 }, async () => {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: 'en-US', timezoneId: 'America/Los_Angeles', serviceWorkers: 'block' });
  await atServerTime(context, server.origin);
  const page = await context.newPage();
  const faults = [];
  page.on('pageerror', (e) => faults.push(e.message));
  // currents of every shape one after the other: a sign, one to four digits, with and without a decimal
  const AMPS = [-0.04, 5.5, -5.5, 9.96, -42, 123.4, -1234];
  await editSeries(page, (body) => { const a = body.values.pack_a; a.forEach((x, i) => { if (x != null) a[i] = AMPS[i % AMPS.length]; }); });
  try {
    await page.goto(`${server.origin}/cars/c1`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 });
    const pack = page.locator('.chart--pack');
    await pack.scrollIntoViewIfNeeded();
    await pack.locator('canvas').first().waitFor({ timeout: 15000 });
    const over = pack.locator('.u-over');
    await over.scrollIntoViewIfNeeded();
    await page.waitForTimeout(500); // (the page is on whole pixels)
    const chips = () => page.locator('[aria-label="Battery chart series"] .legend-chip').evaluateAll((els) => els.map((e) => ({ width: e.getBoundingClientRect().width, text: e.querySelector('.legend-val').textContent })));
    const first = (await chips()).map((c) => c.width);
    const box = await over.boundingBox(), said = new Set();
    for (let x = 2; x < box.width - 2; x += 7) {
      await page.mouse.move(box.x + x, box.y + box.height / 2);
      const now = await chips();
      said.add(now[3].text.replace(/\d/g, '0'));
      assert.deepEqual(now.map((c) => c.width), first, `at ${x} px: ${now.map((c) => c.text).join(', ')}`);
    }
    assert.ok(said.size > 3, `currents of several shapes were pointed at: ${[...said].join(', ')}`);
    assert.deepEqual(faults, []);
  } finally { await context.close(); }
});
