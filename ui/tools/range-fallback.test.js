// A viewer who chose ideal range, on a car whose history gives ideal range in some samples and not in others (a Model
// 3/Y's CAN gives none; an API input may): the Overview's battery chart and its CSV take the rated range sample by
// sample where there is no ideal one (no gaps), name the line as that, and the CSV says where each value came from.
// The Efficiency page says "this car gives no ideal range" only from the server's `has_ideal_range`, never from a
// blank ideal factor; with ideal range but no ideal factor its headline is the rated one, with that reason; and its
// temperature table names the range its figures are of. Chromium on the dev server, desktop and phone, made-up data
// only. Run: node --test ui/tools/range-fallback.test.js. Skipped without Playwright.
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

async function contextFor(name, viewport) {
  const context = await browser.newContext({ viewport, locale: 'en-US', timezoneId: 'America/Los_Angeles', isMobile: name === 'phone', hasTouch: name === 'phone', acceptDownloads: true, serviceWorkers: 'block' });
  const saved = await context.request.patch(`${server.origin}/api/v1/me/preferences`, { headers: { 'X-Sentry-Mate': '1' }, data: { range: 'ideal' } });
  assert.ok(saved.ok(), `preference saved: ${saved.status()}`);
  return context;
}

// a CSV line split into its cells (no cell of these files holds a comma inside quotes but the range's name)
const cells = (line) => (line.match(/("([^"]|"")*"|[^,]*)(,|$)/g) || []).map((c) => c.replace(/,$/, '').replace(/^"|"$/g, '').replace(/""/g, '"')).slice(0, -1);

for (const [name, viewport] of SIZES) {
  test(`Overview battery chart (${name}): ideal range with rated where the car gives none, no gaps, named as that`, { skip: SKIP, timeout: 120000 }, async () => {
    const context = await contextFor(name, viewport);
    const page = await context.newPage();
    const faults = [];
    page.on('pageerror', (e) => faults.push(e.message));
    const got = {};
    // the period's second half from a car that gives no ideal range
    await page.route((url) => /\/api\/v1\/cars\/c1\/series$/.test(url.pathname) && /ideal_range_km/.test(url.search), async (route) => {
      const res = await route.fetch();
      const body = await res.json();
      const ideal = body.values.ideal_range_km || [];
      for (let i = Math.floor(ideal.length / 2); i < ideal.length; i++) ideal[i] = null;
      got.body = body;
      await route.fulfill({ response: res, json: body });
    });
    try {
      await page.goto(`${server.origin}/cars/c1`);
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 });
      const legend = page.locator('[aria-label="Battery chart series"]');
      await legend.locator('.legend-chip').first().waitFor({ timeout: 20000 });
      assert.ok(got.body, 'the series read asks for ideal and rated range');
      const v = got.body.values;
      const ideals = (v.ideal_range_km || []).filter((x) => x != null).length;
      const rateds = (v.range_km || []).filter((x, i) => x != null && v.ideal_range_km[i] == null).length;
      assert.ok(ideals > 0 && rateds > 0, `mixed history: ${ideals} ideal, ${rateds} rated only`);
      const label = await legend.locator('[data-series="range"] span').first().textContent();
      assert.equal(label, 'Ideal range (rated where the car gives none)');

      const panel = page.locator('section:has(.chart--batt)');
      const [dl] = await Promise.all([page.waitForEvent('download', { timeout: 15000 }), panel.locator('.csv-btn').click()]);
      const lines = fs.readFileSync(await dl.path(), 'utf8').replace(/^﻿/, '').split(/\r?\n/).filter(Boolean);
      const head = cells(lines[0]);
      const ri = head.findIndex((c) => /^Ideal range \(rated where the car gives none\)/.test(c));
      const fi = head.indexOf('Range from');
      assert.ok(ri >= 0 && fi === ri + 1, `the range column and where its values came from: ${lines[0]}`);
      const rows = lines.slice(1).map(cells);
      const filled = (word) => rows.filter((r) => r[fi] === word);
      assert.equal(filled('Ideal range').length, ideals, 'a row per ideal value');
      assert.equal(filled('Rated range (the car gave no ideal range)').length, rateds, 'a row per rated value standing in');
      for (const r of rows) assert.equal(r[ri] !== '', r[fi] !== '', `a value where it came from is said, and only there: ${r.join(',')}`);
      assert.deepEqual(faults, []);
    } finally { await context.close(); }
  });

  test(`Efficiency (${name}): "gives no ideal range" from has_ideal_range, and the temperature table names its range`, { skip: SKIP, timeout: 120000 }, async () => {
    const context = await contextFor(name, viewport);
    const page = await context.newPage();
    const faults = [];
    page.on('pageerror', (e) => faults.push(e.message));
    page.on('console', (m) => { if (m.type() === 'error' || m.type() === 'warning') faults.push(`console: ${m.text()}`); });
    let edit = null;
    await page.route((url) => url.pathname === '/api/v1/cars/c1/efficiency', async (route) => {
      const res = await route.fetch();
      const body = await res.json();
      if (edit) edit(body.factor);
      await route.fulfill({ response: res, json: body });
    });
    const open = async () => {
      await page.goto(`${server.origin}/cars/c1/efficiency`);
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'efficiency', null, { timeout: 30000 })
        .catch((e) => { throw new Error(`${e.message}; page errors: ${faults.join(' | ')}`); });
      await page.locator('.ef-factor-tbl tbody tr').first().waitFor({ timeout: 10000 });
      const heads = await page.$$eval('.ef-factor-tbl tbody tr .ef-rowhead', (n) => n.map((x) => x.textContent.trim()));
      const cols = await page.$$eval('.ef-bytemp-tbl thead th', (n) => n.map((x) => x.textContent.trim()));
      const note = await page.locator('.ef-bytemp-slot').evaluate((n) => n.textContent);
      const head = page.locator('.metric[data-cover~="ef.stat.current_factor"]');
      const headline = { label: (await head.locator('.metric-label').textContent()).trim(), value: (await head.locator('.metric-value').textContent()).trim(),
        explain: (await head.locator('.explain').textContent()).trim() };
      return { heads, cols, note, headline };
    };
    try {
      // the car gives ideal range and has an ideal factor: two rows, the table of ideal range
      let p = await open();
      assert.deepEqual(p.heads, ['Rated', 'Ideal (yours)'], p.heads.join(' | '));
      assert.ok(p.cols.some((c) => /^Of ideal range/.test(c)), p.cols.join(' | '));
      // ideal readings, but no ideal factor a car can have: still two rows (the ideal one blank), and the table's
      // figures, the server's rated ones, named rated
      edit = (f) => { f.ideal_wh_per_km = null; f.has_ideal_range = true; };
      p = await open();
      assert.deepEqual(p.heads, ['Rated', 'Ideal (yours)'], `a car that gives ideal range is not told it gives none: ${p.heads.join(' | ')}`);
      assert.ok(p.cols.some((c) => /^Of rated range/.test(c)) && !p.cols.some((c) => /ideal/i.test(c)), p.cols.join(' | '));
      assert.match(p.note, /these are of rated range/);
      // the headline: the rated factor, named as that, with the reason the ideal row gives, not a blank "not worked
      // out yet"
      assert.match(p.headline.label, /of rated range$/, p.headline.label);
      assert.match(p.headline.value, /\d/, `the rated figure, not a blank: ${p.headline.value}`);
      assert.doesNotMatch(p.headline.value + p.headline.explain, /Not worked out yet/);
      assert.match(p.headline.explain, /no reading gives an ideal factor a car can have/, p.headline.explain);
      assert.doesNotMatch(p.headline.explain, /gives no ideal range/, p.headline.explain);
      // no ideal readings at all (a Model 3/Y's CAN): the rated row alone, said as that
      edit = (f) => { f.ideal_wh_per_km = null; f.has_ideal_range = false; };
      p = await open();
      assert.deepEqual(p.heads, ['Rated (this car gives no ideal range)'], p.heads.join(' | '));
      assert.match(p.headline.label, /of rated range$/, p.headline.label);
      assert.match(p.headline.explain, /this car gives no ideal range/, p.headline.explain);
      assert.ok(p.cols.some((c) => /^Of rated range/.test(c)), p.cols.join(' | '));
      assert.deepEqual(faults, []);
    } finally { await context.close(); }
  });
}
