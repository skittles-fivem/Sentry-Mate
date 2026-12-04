// Charge page: the battery's own voltage and current under Charging power in "Through the charge", drawn for a
// logged charge (with the hover value at the right) and said to be missing, with no plot, for an imported one.
// Browser test in Chromium on the dev server with made-up data, on a desktop and a phone.
// Run: node --test ui/tools/charge-pack-charts.test.js. Skipped when Playwright is not installed.
'use strict';

const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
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

const ready = (page, id) => page.waitForFunction((x) => document.documentElement.dataset.ready === x, id, { timeout: 30000 });

// a finished charge of each source: a logged DC one (SMO saw it), one the Tesla API alone saw, and an imported one
async function charges(page) {
  const out = {};
  for (const car of ['c1', 'c2', 'c3', 'c0']) {
    const res = await page.request.get(`${server.origin}/api/v1/cars/${car}/charges?limit=500`);
    if (!res.ok()) continue;
    for (const c of (await res.json()).items) {
      if (c.end_ms == null) continue;
      const kinds = (c.sources || []).map((x) => x.kind);
      if (!out.logged && kinds.includes('smo') && c.kind === 'dc') out.logged = c;
      if (!out.api && kinds.length === 1 && kinds[0] === 'tesla_api') out.api = c;
      if (!out.imported && c.source === 'teslamate') out.imported = c;
    }
  }
  assert.ok(out.logged && out.api && out.imported, 'the made-up data has a logged DC charge, a Tesla API one and an imported one');
  return out;
}

const SIZES = [['desktop', { width: 1440, height: 900 }], ['phone', { width: 390, height: 844 }]];

for (const [name, viewport] of SIZES) {
  test(`Charge page (${name}): battery voltage and current are drawn after Charging power, with a hover value`, { skip: SKIP, timeout: 90000 }, async () => {
    const context = await browser.newContext({ viewport, locale: 'en-US', timezoneId: 'America/Los_Angeles', isMobile: name === 'phone', hasTouch: name === 'phone' });
    const page = await context.newPage();
    const faults = [];
    page.on('pageerror', (e) => faults.push(e.message));
    try {
      const { logged } = await charges(page);
      await page.goto(`${server.origin}/cars/${logged.car}/charges/${logged.id}`);
      await ready(page, 'charge');
      const panel = page.locator('section[aria-label="Through the charge"]');
      const order = await panel.locator('.chart-block').evaluateAll((els) => els.map((e) => e.dataset.series));
      assert.deepEqual(order.slice(0, 4), ['soc', 'power', 'pack_volts', 'pack_amps'], order.join(', '));
      const volts = panel.locator('.chart-block[data-series="pack_volts"]');
      const amps = panel.locator('.chart-block[data-series="pack_amps"]');
      assert.match(await volts.locator('.name').innerText(), /^Battery voltage\s*·\s*V$/);
      assert.match(await amps.locator('.name').innerText(), /^Battery current\s*·\s*A$/);
      for (const b of [volts, amps]) {
        await b.locator('canvas').first().waitFor({ timeout: 15000 });
        const box = await b.locator('.chart').boundingBox();
        assert.ok(box && box.width > 200 && box.height > 40, `a plot of ${JSON.stringify(box)}`);
        assert.ok(box.x >= 0 && box.x + box.width <= viewport.width + 1, `the plot fits the screen: ${JSON.stringify(box)}`);
      }
      assert.match(await amps.locator('.chart-note').innerText(), /positive while charging/);
      // hover in the middle of the battery current plot: every chart says its value there, the pack's in V and A
      const over = amps.locator('.u-over');
      await over.scrollIntoViewIfNeeded();
      const ob = await over.boundingBox();
      await over.hover({ position: { x: ob.width * 0.4, y: ob.height / 2 } });
      await page.waitForFunction(() => /\d V$/.test(document.querySelector('[data-series="pack_volts"] .val')?.textContent || ''), null, { timeout: 5000 });
      const v = await volts.locator('.val').innerText(), a = await amps.locator('.val').innerText();
      assert.ok(+v.replace(/[^\d.]/g, '') > 300 && +v.replace(/[^\d.]/g, '') < 500, `pack volts ${v}`);
      assert.match(a, /^[\d,.]+ A$/, `pack amps ${a}`);
      assert.deepEqual(faults, []);
    } finally { await context.close(); }
  });

  test(`Charge page (${name}): an imported charge says its battery voltage and current are not in imported history`, { skip: SKIP, timeout: 90000 }, async () => {
    const context = await browser.newContext({ viewport, locale: 'en-US', timezoneId: 'America/Los_Angeles', isMobile: name === 'phone', hasTouch: name === 'phone' });
    const page = await context.newPage();
    try {
      const { imported } = await charges(page);
      await page.goto(`${server.origin}/cars/${imported.car}/charges/${imported.id}`);
      await ready(page, 'charge');
      const panel = page.locator('section[aria-label="Through the charge"]');
      for (const [key, what] of [['pack_volts', 'Battery voltage'], ['pack_amps', 'Battery current']]) {
        const b = panel.locator(`.chart-block[data-series="${key}"]`);
        assert.equal(await b.count(), 1, `${key} is on the page`);
        assert.equal(await b.locator('.chart').count(), 0, `${key} draws nothing`);
        assert.equal(await b.locator('.chart-note').innerText(), `${what} is not in imported history.`);
      }
      // the charger's own figures stay in their own panel, never under the battery's name
      const supply = await page.locator('section[aria-label="The supply"] .chart-block .name').allInnerTexts();
      assert.ok(supply.length && supply.every((s) => !/^Battery/.test(s)), supply.join(', '));
    } finally { await context.close(); }
  });
}

test('Charge page: a charge the Tesla API alone saw says its battery voltage and current do not come from the Tesla API', { skip: SKIP, timeout: 90000 }, async () => {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: 'en-US', timezoneId: 'America/Los_Angeles' });
  const page = await context.newPage();
  try {
    const { api } = await charges(page);
    await page.goto(`${server.origin}/cars/${api.car}/charges/${api.id}`);
    await ready(page, 'charge');
    const panel = page.locator('section[aria-label="Through the charge"]');
    for (const [key, what] of [['pack_volts', 'Battery voltage'], ['pack_amps', 'Battery current']]) {
      const b = panel.locator(`.chart-block[data-series="${key}"]`);
      assert.equal(await b.locator('.chart').count(), 0, `${key} draws nothing`);
      assert.equal(await b.locator('.chart-note').innerText(), `${what} does not come from the Tesla API.`);
    }
  } finally { await context.close(); }
});

test('Charge page: a charge of unknown kind draws the battery voltage and current once, never again in the supply panel', { skip: SKIP, timeout: 90000 }, async () => {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: 'en-US', timezoneId: 'America/Los_Angeles' });
  const page = await context.newPage();
  const faults = [];
  page.on('pageerror', (e) => faults.push(e.message));
  try {
    const { logged } = await charges(page);
    // the same logged charge, its kind not known (no place or charger told it)
    const detail = `/api/v1/cars/${logged.car}/charges/${logged.id}`;
    await page.route((u) => u.pathname === detail, async (route) => {
      const res = await route.fetch();
      const body = await res.json();
      await route.fulfill({ response: res, json: { ...body, kind: null } });
    });
    await page.goto(`${server.origin}/cars/${logged.car}/charges/${logged.id}`);
    await ready(page, 'charge');
    const charge = page.locator('section[aria-label="Through the charge"]');
    for (const key of ['pack_volts', 'pack_amps']) await charge.locator(`.chart-block[data-series="${key}"] canvas`).first().waitFor({ timeout: 15000 });
    const supply = page.locator('section[aria-label="The supply"]');
    for (const [key, what] of [['volts', 'voltage'], ['amps', 'current']]) {
      const b = supply.locator(`.chart-block[data-series="${key}"]`);
      assert.equal(await b.count(), 1, `${key} is on the page`);
      assert.equal(await b.locator('.chart').count(), 0, `the supply's ${key} draws nothing`);
      assert.equal(await b.locator('.key').count(), 0, `the supply's ${key} has no series`);
      assert.equal(await b.locator('.chart-note').innerText(), `The supply’s own ${what} is not known for this charge; the battery’s is under Through the charge.`);
    }
    assert.deepEqual(faults, []);
  } finally { await context.close(); }
});
