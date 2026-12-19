// A page left open whose period ends now ("Last 24 hours", "Last 30 days"): the period moves on by itself. The Overview
// draws its charts again for it (also when no drive or charge starts or ends), not while they are being read, and a read
// that fails leaves the charts on screen; a custom period with an end stays; lists read again ask up to now; the other
// pages are built again once the page is open into another day. Browser test in Chromium on the dev server with made-up
// data; the server's clock and the page's are moved together. Run: node --test ui/tools/open-page-period.test.js
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

function devServer(extra) {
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

const skip = !playwright && 'Playwright is not installed';
const MIN = 60_000, HOUR = 60 * MIN;

async function run(body) {
  const browser = await playwright.chromium.launch();
  const server = await devServer([]);
  try {
    const open = async (url, id, { live = true } = {}) => {
      const page = await browser.newPage({ viewport: { width: 1440, height: 900 }, serviceWorkers: 'block' });
      const errors = [], asked = [];
      page.on('pageerror', (e) => errors.push(e.message));
      page.on('request', (r) => { const u = new URL(r.url()); if (u.pathname.startsWith('/api/v1/')) asked.push({ path: u.pathname.slice(8), q: Object.fromEntries(u.searchParams) }); });
      // (what the page reads while the two clocks are moved waits: an answer told between them would move its clock twice)
      let held = null;
      await page.route(/\/api\/v1\/(?!events)/, async (route) => { await held; await route.fallback(); });
      if (!live) await page.route(/\/api\/v1\/events/, (route) => route.abort());
      await page.addInitScript(() => {
        window.__skew = 0;
        const d = Date.now.bind(Date), p = performance.now.bind(performance);
        Date.now = () => d() + window.__skew;
        performance.now = () => p() + window.__skew;
      });
      await page.goto(`${server.origin}${url}`);
      await page.waitForFunction((x) => document.documentElement.dataset.ready === x, id, { timeout: 30000 });
      const pass = async (ms, on = null) => {
        let go;
        held = new Promise((r) => { go = r; });
        await page.waitForTimeout(300); // (what was asked before is answered)
        for (let left = ms; left > 0; left -= 24 * HOUR) { // (a day at a time at most)
          const res = await page.request.post(`${server.origin}/__dev/advance-clock`, { data: { ms: Math.min(left, 24 * HOUR) } });
          assert.ok(res.ok(), 'the server\'s clock moves');
        }
        asked.length = 0;
        // on: the pointer moves there at that very moment
        await page.evaluate(([x, sel]) => {
          window.__skew += x;
          if (sel) document.querySelector(sel).dispatchEvent(new PointerEvent('pointermove', { bubbles: true }));
        }, [ms, on]);
        held = null;
        go();
      };
      const until = async (f, what, ms = 20_000) => {
        for (const end = Date.now() + ms; Date.now() < end;) { const r = await f(); if (r) return r; await page.waitForTimeout(200); }
        assert.fail(`${what}; asked: ${JSON.stringify(asked.slice(-8))}`);
      };
      return { page, errors, asked, pass, until };
    };
    await body({ open, server });
  } finally { await server.stop(); await browser.close(); }
}
const days = (page) => page.locator('.topbar .period-sub').textContent();
const series = (asked) => asked.filter((a) => a.path === 'cars/c1/series' && a.q.fields?.includes('soc_pct'));
const axis = (page) => page.evaluate(() => { const u = document.querySelector('.chart--batt')?.__smPlot?.u; return u ? { min: u.scales.x.min * 1000, max: u.scales.x.max * 1000 } : null; });
const showCharts = (page) => page.locator('.chart--batt').scrollIntoViewIfNeeded();

test('the Overview\'s last 24 hours move on while the page is open, with no reload and nothing lost', { skip, timeout: 180000 }, async () => {
  await run(async ({ open }) => {
    const { page, errors, asked, pass, until } = await open('/cars/c1', 'car');
    await showCharts(page);
    const was = await until(() => axis(page), 'the battery chart is drawn');
    const wasDays = await days(page);
    // a line hidden by the viewer stays hidden
    await page.locator('.legend-chip[data-series="range"]').click();
    await page.mouse.move(5, 5);
    await page.evaluate(() => { window.__mark = document.querySelector('.car-page'); });
    await pass(8 * HOUR);
    const now = await until(async () => { const a = await axis(page); return a && a.max - was.max > 7.9 * HOUR ? a : null; }, 'the charts reach now');
    assert.ok(Math.abs(now.max - was.max - 8 * HOUR) < 2 * MIN && Math.abs(now.max - now.min - 24 * HOUR) < 1000, JSON.stringify({ was, now }));
    assert.equal(await page.locator('.legend-chip[data-series="range"]').getAttribute('aria-pressed'), 'false');
    assert.equal(await page.evaluate(() => document.querySelector('.chart--batt').__smPlot.u.series[2].show), false, 'the hidden line stays hidden');
    assert.ok(await page.evaluate(() => window.__mark.isConnected), 'the page itself was not built again');
    // again a day later: the top bar's days follow
    await pass(24 * HOUR);
    await until(async () => (await days(page)) !== wasDays, 'the top bar names the new days');
    await until(() => series(asked).length, 'the charts are read again');
    // not more often than the step: once the day's new rows are in (the server tells of them a little later, and they
    // are read then), nothing is read for 12 s
    let quiet = false;
    for (let i = 0; i < 4 && !quiet; i++) {
      asked.length = 0;
      await page.waitForTimeout(12_000);
      quiet = !series(asked).length;
    }
    assert.ok(quiet, 'the charts are read again and again before the next step');
    assert.deepEqual(errors, []);
  });
});

test('the Overview waits while its charts are read, and keeps them when the new reads fail', { skip, timeout: 180000 }, async () => {
  await run(async ({ open }) => {
    const { page, errors, asked, pass, until } = await open('/cars/c1', 'car', { live: false });
    await showCharts(page);
    const was = await until(() => axis(page), 'the battery chart is drawn');
    const wasDays = await days(page);
    let fail = true;
    await page.route(/\/api\/v1\/cars\/c1\/statistics/, (route) => (fail ? route.fulfill({ status: 500, contentType: 'application/json', body: '{"error":{"code":"internal","message":"made up"}}' }) : route.continue()));
    await pass(24 * HOUR, '.chart--batt');
    const box = await page.locator('.chart--batt').boundingBox();
    for (let i = 0; i < 8; i++) { await page.mouse.move(box.x + 100 + i * 10, box.y + 40); await page.waitForTimeout(1000); }
    assert.equal(series(asked).length, 0, 'not read while the pointer moves over the charts');
    await page.mouse.move(5, 5);
    await page.evaluate(() => { window.__skew += 31_000; });
    await until(() => series(asked).length, 'read once the charts rest');
    await page.waitForTimeout(2500);
    assert.equal((await axis(page)).max, was.max, 'the charts on screen stay');
    assert.equal(await days(page), wasDays, 'and so do the days named above them');
    assert.equal(await page.getByText('Could not be loaded').count(), 0);
    fail = false;
    await page.evaluate(() => { window.__skew += 61_000; });
    await until(async () => (await axis(page))?.max - was.max > 23 * HOUR, 'the next try draws them');
    assert.deepEqual(errors, []);
  });
});

test('a custom period with an end stays as it was chosen', { skip, timeout: 180000 }, async () => {
  await run(async ({ open }) => {
    const to = 1794700800000, from = to - 2 * 24 * HOUR;
    const { page, errors, asked, pass } = await open(`/cars/c1?from=${from}&to=${to}`, 'car', { live: false });
    const was = await days(page);
    await pass(30 * HOUR);
    await page.waitForTimeout(12_000);
    assert.equal(series(asked).length, 0, 'not read again');
    assert.equal(await days(page), was);
    assert.deepEqual(errors, []);
  });
});

test('other pages are built again for the new days once the page is open into another day and nobody uses it', { skip, timeout: 240000 }, async () => {
  await run(async ({ open }) => {
    for (const [url, id, read] of [['/cars/c1/health', 'health', /^cars\/c1\/gaps$/], ['/cars/c1/battery', 'battery', /^cars\/c1\//], ['/cars/c1/drives', 'drives', /^cars\/c1\/drives$/], ['/cars/c1/logbook', 'logbook', /^cars\/c1\/logbook$/]]) {
      const { page, errors, asked, pass, until } = await open(url, id, { live: id !== 'drives' }); // (a live change would read the drives again, up to now)
      const was = await days(page);
      // a field being typed in holds it back
      if (id === 'drives') {
        await page.locator('main input[type="search"], main input[type="text"]').first().focus();
        await pass(24 * HOUR, 'main');
        await page.evaluate(() => { window.__skew += 2 * 60_000; });
        await page.waitForTimeout(17_000);
        assert.equal(await days(page), was, 'not while a field is in use');
        // (the focus stays in it: after ten minutes unused it holds nothing back)
        // the server cannot be reached (a computer just woken): the page stays as it is, never an error in its place
        await page.route(/\/api\/v1\//, (route) => route.abort());
        await page.evaluate(() => { window.__skew += 10 * 60_000; });
        await page.waitForTimeout(17_000);
        assert.equal(await page.evaluate(() => document.documentElement.dataset.ready), id, 'no error in its place');
        assert.equal(await days(page), was, 'nor the new days');
        await page.unroute(/\/api\/v1\//);
      } else await pass(24 * HOUR);
      if (id === 'health') {
        await page.locator('button[data-plot]').first().click();
        await page.waitForSelector('.hl-plot .scrub-chip');
        await page.evaluate(() => document.activeElement?.blur?.());
        await page.evaluate(() => { window.__skew += 2 * 60_000; });
      }
      await until(async () => (await days(page)) !== was, `${id}: the top bar names the new days`, 30_000);
      const now = await page.evaluate(() => Date.now());
      await until(() => asked.some((a) => read.test(a.path) && a.q.to_ms && Math.abs(+a.q.to_ms - asked.reduce((m, x) => Math.max(m, +x.q.to_ms || 0), 0)) < MIN), `${id}: read up to now`);
      assert.ok(now);
      if (id === 'health') {
        await page.waitForTimeout(2000);
        assert.equal(await page.locator('.hl-plot .scrub-chip').count(), 1, 'the signal on the chart stays');
        assert.ok(await page.locator('.hl-plot .hl-scrub canvas').count() > 0, 'and is drawn');
      }
      await page.waitForTimeout(1500);
      assert.equal(await page.evaluate(() => document.documentElement.dataset.ready), id);
      assert.deepEqual(errors, [], id);
      await page.close();
    }
  });
});
