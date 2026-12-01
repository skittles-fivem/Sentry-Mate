// The Server health panel of Data health (/system) in every built-in pack, in Chromium on the dev API server, for an
// admin of some cars: the server gives them no counts of every car (`db`, `ingest.cached_cars`, the timings: null), so
// the panel leaves Cars open, Open stores take and Cars kept in memory out, never "0 of 0" or 0; the admin of every
// car still has them.
// Run: node --test ui/tools/health-some-cars.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const { BUILTIN_PACKS } = require('./builtin-packs');
const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
const H = { 'X-Sentry-Mate': '1' };
const ROWS = ['Cars open', 'Open stores take', 'Cars kept in memory'];
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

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

/** The Server health panel's text, once it is drawn. */
async function serverHealth(context, origin) {
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.goto(`${origin}/system`);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'health', null, { timeout: 30000 });
  await page.waitForSelector('.hl-srv-cols', { state: 'attached', timeout: 20000 });
  const text = await page.$eval('.hl-srv-panel', (el) => el.textContent || '');
  await page.close();
  return { text, errors };
}

for (const pack of BUILTIN_PACKS) {
  test(`${pack}: Server health shows an admin of some cars no count of every car, not even 0`, { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const base = `${server.origin}/api/v1`;
      const every = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const made = await every.request.post(`${base}/accounts`, { headers: H,
        data: { name: 'fleet', password: 'made-up-pass-9', role: 'admin', cars: ['c1'], confirm_password: 'sentry-mate-dev' } });
      assert.equal(made.status(), 201, await made.text());
      const some = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const signed = await some.request.post(`${base}/session`, { headers: H, data: { name: 'fleet', password: 'made-up-pass-9' } });
      assert.equal(signed.status(), 200, await signed.text());

      const all = await serverHealth(every, server.origin);
      for (const r of ROWS) assert.ok(all.text.includes(r), `${pack}: every car: ${r}`);
      assert.deepEqual(all.errors, []);
      const mine = await serverHealth(some, server.origin);
      for (const r of ROWS) assert.ok(!mine.text.includes(r), `${pack}: some cars: no ${r}`);
      assert.ok(!/\b0 of 0\b|\bnull\b|undefined|NaN/.test(mine.text), `${pack}: some cars: no invented figure: ${mine.text.slice(0, 600)}`);
      assert.ok(mine.text.includes('Upload memory') && mine.text.includes('Server version'), `${pack}: the rest is there`);
      assert.deepEqual(mine.errors, []);
      await some.close();
      await every.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });
}
