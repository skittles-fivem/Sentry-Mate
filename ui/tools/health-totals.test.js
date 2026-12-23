// Data health of every built-in pack (Instrument; the others are archived) in Chromium on the dev API server, for a
// car with more chain gaps, dropped frames and unknown spans than its health lists (`--health-list-max 3`; the
// real server lists the newest 500): the page's counts are the answer's `*_total`, not the length of the lists.
// Run: node --test ui/tools/health-totals.test.js. Skipped when Playwright is not installed.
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
      '--port', '0', '--freeze-clock', '--health-list-max', '3'], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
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

for (const pack of BUILTIN_PACKS) {
  test(`${pack}: Data health counts every dropped frame and unknown span, not only the ones listed`, { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const page = await context.newPage();
      const errors = [];
      page.on('pageerror', (e) => errors.push(e.message));
      // the health answers the page reads; the newest one is what it shows
      const answers = [];
      page.on('response', async (res) => {
        const u = new URL(res.url());
        if (u.pathname === '/api/v1/cars/c1/health' && res.ok()) answers.push(await res.json().catch(() => null));
      });
      await page.goto(`${server.origin}/cars/c1/health?preset=all`);
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'health', null, { timeout: 30000 });
      await page.waitForLoadState('networkidle', { timeout: 20000 });
      const hl = answers.filter(Boolean).pop();
      assert.ok(hl, 'the page read the car\'s health');
      assert.equal(hl.dropped_frames.length, 3);
      assert.ok(hl.dropped_frames_total > 3 && hl.unknown_spans_total > 3, 'more than the lists hold');

      const figure = (label) => page.evaluate((l) => {
        const m = [...document.querySelectorAll('.metric')].find((x) => x.querySelector('.metric-label')?.textContent.trim() === l);
        return m ? { value: m.querySelector('.metric-value').textContent.trim(), explain: m.querySelector('.explain')?.textContent || '' } : null;
      }, label);
      assert.equal((await figure('Dropped frames')).value, String(hl.dropped_frames_total));
      assert.equal((await figure('Chain gaps')).value, String(hl.chain_gaps_total));
      assert.match((await figure('Unknown time')).explain, new RegExp(`\\b${hl.unknown_spans_total} spans of a minute or more\\b`));
      assert.deepEqual(errors, []);
      await context.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });

  test(`${pack}: Data health tells a sold car, older logs coming in, a log not signed and every live input apart`, { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const page = await context.newPage();
      const errors = [];
      page.on('pageerror', (e) => errors.push(e.message));
      const ready = async (path) => {
        await page.goto(`${server.origin}${path}`);
        await page.waitForFunction(() => document.documentElement.dataset.ready === 'health', null, { timeout: 30000 });
        await page.waitForLoadState('networkidle', { timeout: 20000 });
      };
      const rewrite = async (pattern, change) => page.route(pattern, async (route) => {
        const res = await route.fetch();
        await route.fulfill({ response: res, json: change(await res.json(), new URL(route.request().url())) });
      });

      // the list of every car: only a car with live data within a day is arriving
      await rewrite((u) => u.pathname === '/api/v1/cars', (body) => {
        const [sold, imported] = body.items;
        Object.assign(sold, { sold: true, attention: [] });
        Object.assign(imported, { sold: false, attention: [], now: { ...imported.now, received_ms: null } });
        return body;
      });
      await ready('/system');
      const cells = await page.locator('.hl-cars tbody tr').evaluateAll((rows) => rows.map((tr) => tr.lastElementChild.textContent.trim()));
      assert.equal(cells[0], 'Sold');
      assert.equal(await page.locator('.hl-cars tbody tr').first().locator('td').nth(1).innerText(), 'Sold', 'a sold car has no state of now');
      assert.equal(cells[1], 'No uploads expected');
      assert.ok(cells.some((c) => c === 'Arriving'), `a car with new data says so: ${cells.join(' | ')}`);
      await page.unrouteAll({ behavior: 'wait' });

      // one car: a log the bridge could not sign, and a silence while older logs come in (no live events: they carry
      // the health as the server has it)
      await page.route('**/api/v1/events**', (route) => route.abort());
      await rewrite((u) => u.pathname === '/api/v1/cars/c1/health', (body) => ({
        ...body, healthy: false, reasons: ['upload_silence'], newest_log_ms: body.newest_log_ms, last_log_trust: { result: 'could_not_sign', reason: null, log_start_ms: null },
      }));
      // and a TeslaFi input beside the others
      await rewrite((u) => u.pathname === '/api/v1/cars/c1', (body) => ({ ...body, sources: [...(body.sources || []), { kind: 'teslafi_api', label: 'Data from TeslaFi' }] }));
      await rewrite((u) => u.pathname === '/api/v1/cars/c1/totals', (body, u) => (u.searchParams.get('source') === 'teslafi_api' ? { ...body, drives: 77 } : body));
      await ready('/cars/c1/health');
      const text = (await page.locator('body').innerText()).replace(/\s+/g, ' ');
      assert.match(text, /Could not sign/);
      assert.ok(!/No log checked yet/.test(text));
      assert.match(text, /Only older data has arrived/);
      assert.match(text, /may still be sending what it kept/, 'the server does not know that the bridge has more');
      assert.match(text, /check that the CAN Bridge is recording/);
      assert.ok(!/No log has arrived for a while/.test(text));
      assert.match(text, /77 with TeslaFi data/);
      assert.deepEqual(errors, []);
      await context.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });

  test(`${pack}: Data health: a side read that fails says so in its own place, and Try again brings it`, { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: 'block' });
      const page = await context.newPage();
      const errors = [];
      page.on('pageerror', (e) => errors.push(e.message));
      // (no live events: they would bring the failed figures by themselves)
      await page.route('**/api/v1/events**', (route) => route.abort());
      const broken = new Set();
      await page.route((u) => broken.has(u.pathname), (route) => route.fulfill({ status: 500, json: { error: { code: 'server_error', message: 'Made to fail.' } } }));
      const rewrite = async (path, change) => page.route((u) => u.pathname === path && !broken.has(path), async (route) => {
        // (a read cut off by the next page: nothing to answer)
        const res = await route.fetch().catch(() => null);
        const body = await res?.json().catch(() => null);
        await (body ? route.fulfill({ response: res, json: change(body) }) : route.abort()).catch(() => {});
      });
      const ready = async (path) => {
        await page.goto(`${server.origin}${path}`);
        await page.waitForFunction(() => document.documentElement.dataset.ready === 'health', null, { timeout: 30000 });
      };

      // (in one go: a part also tries again by itself, which may take its button away)
      const tryAgain = (where) => page.locator(where).locator('[role="alert"] button').evaluateAll((all) => { for (const b of all) b.click(); });

      // a car: the health stands; totals, storage and signals each say that they could not be read
      for (const p of ['totals', 'storage', 'signals/latest']) broken.add(`/api/v1/cars/c1/${p}`);
      await rewrite('/api/v1/cars/c1/health', (hl) => ({ ...hl, healthy: false, reasons: ['upload_silence'], newest_log_ms: hl.last_upload_ms - 48 * 3600e3 }));
      await ready('/cars/c1/health');
      assert.ok(await page.locator('.hl-figs .metric').count() > 3, 'the health is there');
      assert.match(await page.locator('.hl-fix').first().innerText(), /in touch/, 'a bridge in touch is not said to be silent');
      for (const box of ['.hl-totals', '.hl-storage', '.hl-signals']) await page.locator(`${box} [role="alert"]`).waitFor({ timeout: 10000 });
      assert.doesNotMatch(await page.locator('main').innerText(), /No signals yet|0 signals/);
      assert.equal(await page.locator('.hl-signals .tbl-count').innerText(), '', 'no false 0');
      broken.clear();
      // (signals the car says it has no reading of)
      await rewrite('/api/v1/cars/c1/signals/latest', (d) => ({ ...d, items: d.items.map((s) => ({ ...s, available: false, value: null, value_name: 'SNA' })) }));
      await tryAgain('.hl-totals, .hl-signals');
      await page.locator('.hl-totals .metric').first().waitFor({ timeout: 10000 });
      await page.locator('.hl-storage .hl-kinds').waitFor({ timeout: 30000 }); // (nobody pressed there: it is tried again by itself)
      await page.locator('.hl-signals tbody button[data-plot]').first().waitFor({ timeout: 10000 });
      assert.match(await page.locator('.hl-signals .tbl-count').innerText(), /\d/);
      assert.equal(await page.locator('.hl-signals .hl-sig-val').first().innerText(), 'Not available');
      for (const box of ['.hl-totals', '.hl-storage', '.hl-signals']) assert.equal(await page.locator(`${box} [role="alert"]`).count(), 0, box);

      // the server: its health stands beside a storage that could not be read; no work is "none" twice; a disk that
      // lasts for centuries has no count of days
      broken.add('/api/v1/system/storage');
      await rewrite('/api/v1/system/health', (sh) => ({ ...sh, engine: { ...sh.engine, holds: { cars: [], working: [] } } }));
      await ready('/system');
      await page.locator('.hl-store [role="alert"]').waitFor({ timeout: 10000 });
      const row = (label) => page.locator('.hl-srv .kv-row', { hasText: label }).locator('dd').innerText();
      assert.deepEqual([await row('Cars held'), await row('Work running')], ['none', 'none']);
      await rewrite('/api/v1/system/storage', (st) => ({ ...st, full_in_days: 123456 }));
      broken.clear();
      await tryAgain('.hl-store');
      await page.locator('.hl-store .metric', { hasText: 'Over 10 years' }).waitFor({ timeout: 10000 });
      assert.doesNotMatch(await page.locator('.hl-store').innerText(), /123,?456/);
      assert.deepEqual(errors, []);
      await context.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });
}
