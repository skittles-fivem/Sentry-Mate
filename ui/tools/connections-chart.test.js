// Settings: Integrations, Overview tab, in Chromium on the dev API server, every built-in pack (Instrument; the others
// are archived): a CAN Bridge row's 24 hour chart is scaled against the 90th percentile of the hours that had any, so a
// day of logs that came in one hour (31 000) does not leave the other hours (a few hundred) slivers: the lump is drawn
// full height and the others are clearly visible; an hour with none is the flat line; an hour with errors is red.
// Run: node --test ui/tools/connections-chart.test.js. `PACKS=a,b` runs only those. Skipped when Playwright is not installed.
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

const PACKS = (process.env.PACKS || BUILTIN_PACKS.join(',')).split(',').filter(Boolean);
const SP_H = 24;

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

/** The first CAN Bridge row's 24 bars (class and height), with the first CAN Bridge's hourly counts set to `counts`. */
async function bars(context, origin, counts, errorsAt = []) {
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  // (no live updates: they bring the dev server's own values over the ones put in here)
  await page.route('**/api/v1/events*', (route) => route.abort());
  await page.route((u) => u.pathname === '/api/v1/integrations/overview', async (route) => {
    // the page reads it more than once (the Overview and the All settings list): ask in full each time, never "not
    // modified" with an empty body
    const headers = { ...route.request().headers() };
    delete headers['if-none-match'];
    const res = await route.fetch({ headers });
    const body = await res.json();
    const smo = body.connections.find((c) => c.kind === 'smo');
    smo.hourly = counts.map((count, i) => ({ hour_ms: smo.hourly[i].hour_ms, count, errors: errorsAt.includes(i) ? 1 : 0 }));
    await route.fulfill({ response: res, json: body });
  });
  await page.goto(`${origin}/settings/integrations`);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-integrations', null, { timeout: 30000 });
  await page.waitForSelector('.co-row', { timeout: 30000 });
  // the chart of the hours read (a first draw before the overview is read has no bars yet)
  await page.waitForFunction((n) => document.querySelector('.co-row .co-spark')?.getAttribute('aria-label')
    && document.querySelector('.co-row').querySelectorAll('.co-spark rect').length === n, counts.length, { timeout: 30000 });
  const got = await page.locator('.co-row').first().locator('.co-spark rect').evaluateAll((rs) => rs.map((r) => ({
    cls: r.getAttribute('class'), h: Number(r.getAttribute('height')),
  })));
  await page.close();
  return { got, errors };
}

for (const pack of PACKS) {
  test(`${pack}: one hour with 31 000 logs does not hide the other hours of a CAN Bridge's chart`, { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      // (no service worker: the next page of the context would be drawn first from the answer it kept of the one before)
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: 'block' });
      // 21 hours of a few hundred, one lump, two hours with nothing
      const counts = Array.from({ length: 24 }, (_, i) => 200 + 10 * i);
      counts[3] = 31000;
      counts[10] = 0;
      counts[11] = 0;
      const { got, errors } = await bars(context, server.origin, counts);
      assert.equal(got.length, 24, JSON.stringify(got));
      assert.equal(got[3].cls, 'co-sp-bar');
      assert.equal(got[3].h, SP_H, `${pack}: the lump is full height`);
      for (const i of [10, 11]) assert.deepEqual(got[i], { cls: 'co-sp-zero', h: 1 }, `${pack}: no logs, the flat line`);
      counts.forEach((n, i) => {
        if (i === 3 || !n) return;
        assert.equal(got[i].cls, 'co-sp-bar', `${pack}: hour ${i}`);
        assert.ok(got[i].h >= 10, `${pack}: hour ${i} (${n} logs) is clearly visible, not a sliver: ${got[i].h}`);
        assert.ok(got[i].h <= SP_H, `${pack}: hour ${i} fits: ${got[i].h}`);
      });
      // the busier of the ordinary hours is taller than the quieter (the bars still tell them apart)
      assert.ok(got[23].h > got[0].h, `${pack}: ${got[23].h} vs ${got[0].h}`);

      // an hour with errors is red, at least 8 high, and never taller than the chart
      const withErrors = await bars(context, server.origin, counts, [0, 3]);
      assert.equal(withErrors.got[0].cls, 'co-sp-err');
      assert.ok(withErrors.got[0].h >= 8);
      assert.equal(withErrors.got[3].cls, 'co-sp-err');
      assert.equal(withErrors.got[3].h, SP_H);

      // a quiet day (a few logs in few hours) is scaled to its own busiest hour, not drawn flat
      const quiet = Array.from({ length: 24 }, () => 0);
      quiet[5] = 3;
      quiet[20] = 6;
      const q = await bars(context, server.origin, quiet);
      assert.equal(q.got[20].h, SP_H);
      assert.equal(q.got[5].h, SP_H / 2);
      assert.deepEqual([...errors, ...withErrors.errors, ...q.errors], []);
      await context.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });

  test(`${pack}: a lump of 31 000 logs beside only a few busy hours does not hide them either`, { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      // (no service worker: the next page of the context would be drawn first from the answer it kept of the one before)
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: 'block' });
      // a car that drove 3 hours (60 logs each) and then sent its stored backlog in one hour: 4 hours with any, so the
      // 90th percentile alone would be the lump itself
      const counts = Array.from({ length: 24 }, () => 0);
      counts[18] = counts[19] = counts[20] = 60;
      counts[21] = 31000;
      const { got, errors } = await bars(context, server.origin, counts);
      assert.equal(got.length, 24, JSON.stringify(got));
      assert.equal(got[21].cls, 'co-sp-bar');
      assert.equal(got[21].h, SP_H, `${pack}: the lump is full height`);
      for (const i of [18, 19, 20]) {
        assert.equal(got[i].cls, 'co-sp-bar', `${pack}: hour ${i}`);
        assert.ok(got[i].h >= 6 && got[i].h < SP_H, `${pack}: hour ${i} (60 logs) is clearly visible, not a sliver: ${got[i].h}`);
      }
      assert.equal(got[18].h, got[20].h, `${pack}: equal hours, equal bars`);
      for (const i of [0, 10, 22, 23]) assert.deepEqual(got[i], { cls: 'co-sp-zero', h: 1 }, `${pack}: hour ${i}, the flat line`);
      assert.deepEqual(errors, []);
      await context.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });
}
