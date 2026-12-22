// The Overview's charging, in Chromium on the dev server with made-up charges: "Last 24 hours" shows the part inside it
// of a slow charge that began 40 hours ago, and counts only that part's energy; "usually starts at" of a car plugged in
// at a saved place is written in the account's language (23:30 for English, United Kingdom), not the browser's.
// Run: node --test ui/tools/overview-charging.test.js. Skipped when Playwright is not installed.
'use strict';

const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { atServerTime, serverTime } = require('./page-clock');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const skip = !playwright && 'Playwright is not installed';
const HOUR = 3600e3, MIN = 60e3;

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

let browser = null, server = null;
before(async () => {
  if (!playwright) return;
  browser = await playwright.chromium.launch();
  server = await devServer();
});
after(async () => {
  await browser?.close();
  await server?.stop();
});

// Before the page's own scripts: a stream that opens and sends nothing, so the Now is the one the test serves.
function quietStream() {
  window.EventSource = class extends EventTarget {
    constructor(url) {
      super();
      this.url = String(url);
      this.readyState = 0;
      setTimeout(() => {
        if (this.readyState === 2) return;
        this.readyState = 1;
        this.dispatchEvent(new Event('open'));
        this.dispatchEvent(new MessageEvent('nows', { data: '{}' }));
      }, 0);
    }
    close() { this.readyState = 2; }
  };
}

async function open() {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: 'en-US', timezoneId: 'America/Los_Angeles', serviceWorkers: 'block' });
  await atServerTime(context, server.origin);
  await context.addInitScript(quietStream);
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  return { context, page, errors };
}

/** Answers a path of the API with `make(what the dev server says for `from`, the address asked)`. */
const answer = (page, pathname, make, from = pathname) => page.route((u) => u.pathname === pathname, async (route) => {
  const res = await route.fetch({ url: `${server.origin}${from}`, headers: { accept: 'application/json' } });
  await route.fulfill({ response: res, json: make(await res.json(), new URL(route.request().url())) });
});

test('a charge that began long before the period shows the part inside it', { skip, timeout: 120000 }, async () => {
  const now = await serverTime(server.origin);
  const { context, page, errors } = await open();
  try {
    // 1 kW from 40 hours ago to 2 hours ago: 38 kWh, 22 of them in the last 24 hours
    const start = now - 40 * HOUR, end = now - 2 * HOUR;
    await answer(page, '/api/v1/cars/c1/charges', (d, url) => {
      const from = Number(url.searchParams.get('from_ms') || 0), to = Number(url.searchParams.get('to_ms') || now + 1);
      const c = { ...d.items.find((x) => x.end_ms), id: 'slow1', start_ms: start, end_ms: end, kind: 'ac', energy_added_kwh: 38 };
      // (as the server: by the charge's start)
      return { ...d, items: start >= from && start < to ? [c] : [], next: null };
    });
    const t = [];
    for (let x = start; x <= end; x += 10 * MIN) t.push(x);
    const all = (v) => t.map(() => v);
    await answer(page, '/api/v1/cars/c1/charges/slow1/curve', () => ({ car: 'c1', charge: 'slow1', kind: 'ac', t_ms: t, step_ms: 10 * MIN,
      values: { power_kw: all(1), volts_v: all(120), amps_a: all(9), heater_kw: all(0), dc_volts_v: all(null), dc_amps_a: all(null) } }), '/api/v1/cars/c1');
    await page.goto(`${server.origin}/cars/c1?preset=24h`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 });
    const panel = page.locator('section:has(.chart--chg)').last();
    const note = panel.locator('p.note').last();
    await note.waitFor({ timeout: 20000 });
    assert.match(await note.innerText(), /^1 charge in the period/);
    assert.equal(await panel.locator('.chart--chg').isVisible(), true);
    const added = await panel.locator('[data-series="energy"] .legend-val:not(.steady-size)').innerText();
    assert.match(added, /kWh/);
    assert.ok(Math.abs(parseFloat(added) - 22) < 0.5, `only the part inside the period: ${added}`);
    assert.deepEqual(errors, []);
  } finally { await context.close(); }
});

test('the charging chart of an AC charge shows the line\'s volts and amps, never the battery\'s', { skip, timeout: 120000 }, async () => {
  const now = await serverTime(server.origin);
  const { context, page, errors } = await open();
  try {
    const start = now - 5 * HOUR, end = now - 2 * HOUR;
    await answer(page, '/api/v1/cars/c1/charges', (d) => ({ ...d, items: [{ ...d.items.find((x) => x.end_ms), id: 'ac1', start_ms: start, end_ms: end, kind: 'ac', energy_added_kwh: 3 }], next: null }));
    const t = [];
    for (let x = start; x <= end; x += 10 * MIN) t.push(x);
    const all = (v) => t.map(() => v);
    const asked = [];
    await answer(page, '/api/v1/cars/c1/charges/ac1/curve', (d, url) => {
      const have = { power_kw: all(1), volts_v: all(380), amps_a: all(3), heater_kw: all(0), ac_volts_v: all(120), ac_amps_a: all(12), dc_volts_v: all(null), dc_amps_a: all(null) };
      const fields = (url.searchParams.get('fields') || '').split(',');
      asked.push(fields);
      // (as the server: what is asked for)
      return { car: 'c1', charge: 'ac1', kind: 'ac', t_ms: t, step_ms: 10 * MIN, values: Object.fromEntries(Object.entries(have).filter(([k]) => fields.includes(k))) };
    }, '/api/v1/cars/c1');
    await page.goto(`${server.origin}/cars/c1?preset=24h`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 });
    const panel = page.locator('section:has(.chart--chg)').last();
    const chip = (key) => panel.locator(`[data-series="${key}"] .legend-val:not(.steady-size)`).innerText();
    await panel.locator('[data-series="volts"]').waitFor({ timeout: 20000 });
    assert.ok(asked.length >= 1, 'the curve is read');
    assert.match(await chip('volts'), /120/);
    assert.doesNotMatch(await chip('volts'), /380/);
    assert.match(await chip('amps'), /12/);
    assert.match(await panel.locator('p.note').last().innerText(), /the line’s for an AC charge/);
    assert.deepEqual(errors, []);
  } finally { await context.close(); }
});

test('"usually starts at" is written in the account\'s language', { skip, timeout: 120000 }, async () => {
  const { context, page, errors } = await open();
  const language = (v) => page.request.patch(`${server.origin}/api/v1/me/preferences`, { headers: { 'X-Sentry-Mate': '1' }, data: { language: v } });
  try {
    assert.equal((await language('en-GB')).status(), 200);
    const pair = (value) => ({ value, at_ms: Date.now(), sources: [{ kind: 'smo', label: 'SMO' }] });
    await answer(page, '/api/v1/cars/c1/now', (d) => ({ ...d, state: 'parked', driving: false, drive: null, live: null, wall_connector: null,
      location: { ...(d.location || {}), place: { id: 'p1', name: 'Home', kind: 'home' } }, charge: { ...d.charge, status: null, plugged: pair(true) },
      off_can: { ...d.off_can, scheduled_charge_start_ms: null } })); // (the car's own schedule would be said instead)
    // five evenings at 23:30 in Los Angeles, the car's zone
    await answer(page, '/api/v1/cars/c1/charges', (d, url) => (url.searchParams.get('places')
      ? { ...d, items: [10, 11, 12, 13, 14].map((day) => ({ ...d.items[0], id: `e${day}`, start_ms: Date.UTC(2026, 10, day, 7, 30), end_ms: Date.UTC(2026, 10, day, 9) })), next: null } : d));
    await page.goto(`${server.origin}/cars/c1`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 });
    await page.locator('.charge-word', { hasText: 'usually starts at' }).waitFor({ timeout: 15000 });
    assert.match((await page.locator('.charge-word').innerText()).replace(/\s+/g, ' '), /usually starts at 23:30 here/);
    assert.deepEqual(errors, []);
  } finally {
    await language('auto');
    await context.close();
  }
});

test('the amps of a charge name the limit now, not what the station allows', { skip, timeout: 120000 }, async () => {
  const { context, page, errors } = await open();
  try {
    const pair = (value) => ({ value, at_ms: Date.now(), sources: [{ kind: 'smo', label: 'SMO' }] });
    await answer(page, '/api/v1/cars/c1/now', (d) => ({ ...d, state: 'charging', driving: false, drive: null, live: null, wall_connector: null,
      charge: { ...d.charge, status: pair('charging'), plugged: pair(true), kind: pair('ac'), amps_a: pair(16), phases: pair(1), pilot_a: pair(24), limit_source: null } }));
    await page.goto(`${server.origin}/cars/c1`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 });
    const line = page.locator('.explain', { hasText: '1 phase' }).first();
    await line.waitFor({ timeout: 15000 });
    const words = (await line.innerText()).replace(/\s+/g, ' ');
    assert.match(words, /^1 phase, limit 24\S* ?A$/);
    assert.deepEqual(errors, []);
  } finally { await context.close(); }
});
