// Days and years as the calendar has them, in Chromium on the dev API server with made-up data: the top bar's arrows
// step through whole years, also over a leap year and back to this year; the Wall Connector report names a bar by the
// day of the report's own time zone, as the axis under it does, where the page's zone is another; Data health's link
// from a stored day to the timeline spans that day, also one of 25 or 23 hours.
// Run: node --test ui/tools/calendar-days.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { atServerTime } = require('./page-clock');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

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

const ready = (page, id) => page.waitForFunction((x) => document.documentElement.dataset.ready === x, id, { timeout: 30000 });

test('years, days and bars keep to the calendar', { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async (t) => {
  const server = await devServer();
  const browser = await playwright.chromium.launch();
  try {
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: 'en-US', timezoneId: 'America/Chicago' });
    await atServerTime(context, server.origin);

    await t.test('the arrows step through whole years and back to this year', async () => {
      const page = await context.newPage();
      const errors = [];
      page.on('pageerror', (e) => errors.push(e.message));
      await page.goto(`${server.origin}/cars/c2/drives?preset=year`); // (c2's days are Chicago's)
      await ready(page, 'drives');
      const step = async (name, label) => {
        await page.locator(`.topbar .period-step[aria-label="${name}"]`).click();
        await page.waitForFunction((l) => document.querySelector('.topbar .period-label').textContent.includes(l), label, { timeout: 15000 });
        return Object.fromEntries(new URL(page.url()).searchParams);
      };
      const year = (y) => ({ from: String(Date.parse(`${y}-01-01T06:00:00Z`)), to: String(Date.parse(`${y + 1}-01-01T06:00:00Z`)) });
      for (const y of [2025, 2024, 2023]) assert.deepEqual(await step('Earlier period', String(y)), year(y));
      for (const y of [2024, 2025]) assert.deepEqual(await step('Later period', String(y)), year(y));
      assert.deepEqual(await step('Later period', 'This year'), { preset: 'year' });
      assert.deepEqual(await step('Earlier period', '2025'), year(2025), 'and a whole year back from there');
      assert.deepEqual(errors, []);
      await page.close();
    });

    await t.test('the Wall Connector report names a bar by the report\'s own day', async () => {
      for (const [group, before] of [['day', ''], ['week', 'Week of ']]) {
        const page = await context.newPage();
        const errors = [];
        page.on('pageerror', (e) => errors.push(e.message));
        const answer = page.waitForResponse((r) => new URL(r.url()).pathname === '/api/v1/wall-connector-report' && r.ok());
        await page.goto(`${server.origin}/reports/wall-connector?group=${group}`);
        const got = await answer, rep = await got.json();
        await ready(page, 'wall-connector-report');
        assert.equal(rep.time_zone, 'UTC', 'the report is in the server\'s zone, the page in a car\'s west of it');
        const n = rep.buckets.length;
        assert.ok(n > 0, `no bar in the answer to ${got.url()}: ${rep.from_ms} to ${rep.to_ms}`);
        const key = rep.buckets[n - 1].key;
        const day = new Intl.DateTimeFormat('en-US', { timeZone: 'UTC', weekday: 'short', month: 'short', day: 'numeric' }).format(Date.parse(key));
        for (const [i, what] of [[0, 'energy'], [1, 'peak power'], [2, 'temperatures']]) {
          // (a chart is drawn as it comes near the screen)
          const chart = page.locator('.wcr-chart').nth(i);
          await chart.scrollIntoViewIfNeeded();
          const over = chart.locator('.u-over');
          const size = await over.evaluate((el) => ({ w: el.clientWidth, h: el.clientHeight }));
          // the last bar: the axis runs from 0.6 before the first to 0.6 after the last
          const x = size.w * ((n - 0.4) / (n + 0.2));
          await over.hover({ position: { x: x - 2, y: size.h / 2 } });
          await over.hover({ position: { x, y: size.h / 2 } });
          const name = page.locator('.wcr-readout').nth(i).locator('b');
          await name.waitFor({ timeout: 10000 });
          assert.equal(await name.textContent(), before + day, `${what}, the bar of ${key}`);
        }
        assert.deepEqual(errors, []);
        await page.close();
      }
    });

    // (the files are kept per UTC day: the link was the car's local day before, and missed part of what it is of)
    await t.test('a stored day\'s link to the timeline spans that UTC day', async () => {
      const page = await context.newPage();
      const errors = [];
      page.on('pageerror', (e) => errors.push(e.message));
      const dates = ['2026-11-16', '2026-11-01', '2026-03-08'];
      await page.route((u) => u.pathname === '/api/v1/cars/c2/storage', async (route) => {
        const res = await route.fetch();
        const body = await res.json();
        await route.fulfill({ response: res, json: { ...body, items: dates.map((date) => ({ ...body.items[0], date })), next: null } });
      });
      await page.goto(`${server.origin}/cars/c2/health`);
      await ready(page, 'health');
      const links = page.locator('.hl-days a.main');
      await links.nth(dates.length - 1).waitFor({ state: 'attached', timeout: 15000 });
      const spans = await links.evaluateAll((as) => as.map((a) => {
        const q = new URL(a.href).searchParams;
        return [new Date(+q.get('from')).toISOString(), new Date(+q.get('to')).toISOString()];
      }));
      assert.deepEqual(spans, [
        ['2026-11-16T00:00:00.000Z', '2026-11-17T00:00:00.000Z'],
        ['2026-11-01T00:00:00.000Z', '2026-11-02T00:00:00.000Z'],
        ['2026-03-08T00:00:00.000Z', '2026-03-09T00:00:00.000Z'],
      ]);
      assert.match(await page.locator('.hl-days').innerText(), /Days are UTC days, as the files are kept/);
      assert.deepEqual(errors, []);
      await page.close();
    });
  } finally {
    await browser.close();
    await server.stop();
  }
});
