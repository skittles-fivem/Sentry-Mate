// Charges: the fast-charging curve shows every DC session of the car (all time) by default, whatever the period,
// and its toggle switches to the period's sessions alone and back.
// Browser test in Chromium on the dev server with made-up data.
// Run: node --test ui/tools/dc_curve_all_time.test.js. Skipped when Playwright is not installed.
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
const DAY = 86400000;
// the dev server's frozen "now" (ui/devserver/tests/helpers.py NOW, 2026-11-16T17:30:00Z)
const NOW = 1794850200000;

test('Charges: the fast-charging curve is all time by default and its toggle shows the period alone', { skip: SKIP, timeout: 120000 }, async () => {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: 'en-US', timezoneId: 'UTC' });
  const page = await context.newPage();
  try {
    // a car with DC sessions, none of them in the last 7 days (the made-up data's frozen clock)
    const all = await (await page.request.get(`${server.origin}/api/v1/cars/c2/charging-stats/dc-curve`)).json();
    assert.ok(all.total > 0 && all.sessions.length === Math.min(all.total, 200), JSON.stringify({ total: all.total, n: all.sessions.length }));
    assert.equal(all.since_ms, all.sessions[0].start_ms);
    const newest = Math.max(...all.sessions.map((s) => s.start_ms));
    assert.ok(newest < NOW - 7 * DAY, 'the made-up car fast-charged in the last 7 days; pick another');

    await page.goto(`${server.origin}/cars/c2/charges?preset=7d`);
    await ready(page, 'charges');
    const panel = page.locator('section.curve-panel');
    await panel.scrollIntoViewIfNeeded();
    const allBtn = panel.locator('.curve-span button', { hasText: 'All time' });
    const periodBtn = panel.locator('.curve-span button', { hasText: 'This period' });
    // all time: every session, with how many and since when, and a chart
    assert.equal(await allBtn.getAttribute('aria-pressed'), 'true');
    await panel.locator('.curve-chart canvas').first().waitFor({ timeout: 15000 });
    const title = await panel.locator('.chart-title').innerText();
    assert.match(title, /all time/);
    assert.match(title, new RegExp(`${all.total} DC sessions? since`), title);
    assert.match(await panel.locator('.chart-read').innerText(), /\(0 in the period\)/);
    assert.equal(await panel.locator('.map-fallback').count(), 0, 'no "did not fast-charge" while all time');

    // this period: the last 7 days have no DC session
    await periodBtn.click();
    await panel.locator('.map-fallback', { hasText: 'did not fast-charge in this period' }).waitFor({ timeout: 15000 });
    assert.equal(await periodBtn.getAttribute('aria-pressed'), 'true');
    assert.match(page.url(), /curve_span=period/);
    assert.match(await panel.locator('.chart-title').innerText(), /last 7 days/i);

    // and back: the address no longer names it, and the chart is there again
    await panel.locator('.curve-span button', { hasText: 'All time' }).click();
    await panel.locator('.curve-chart canvas').first().waitFor({ timeout: 15000 });
    assert.doesNotMatch(page.url(), /curve_span=/);
    assert.equal(await panel.locator('.map-fallback').count(), 0);

    // a link with the period's span opens on it
    await page.goto(`${server.origin}/cars/c2/charges?preset=7d&curve_span=period`);
    await ready(page, 'charges');
    await page.locator('section.curve-panel .map-fallback', { hasText: 'did not fast-charge in this period' }).waitFor({ timeout: 15000 });
  } finally { await context.close(); }
});
