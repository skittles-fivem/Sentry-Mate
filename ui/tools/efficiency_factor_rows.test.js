// The Efficiency page's Energy factor table: one row when the car gives the same figure for rated and ideal range
// (a Model 3 or Y: dev server car c2, Maple), two rows when they differ (c1, Comet). Desktop and phone. Made-up data only.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* skip */ }

function devServer(pack, extra = []) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', pack),
      '--port', '0', '--freeze-clock', ...extra], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
    let out = '', err = '';
    const timer = setTimeout(() => { child.kill('SIGKILL'); reject(new Error(`no dev server: ${err}`)); }, 60000);
    child.stderr.on('data', (d) => { err = (err + d).slice(-5000); });
    child.stdout.on('data', (d) => {
      out += d;
      const m = /listening on (http:\/\/\S+?)\/?\s/.exec(out);
      if (m) { clearTimeout(timer); resolve({ origin: m[1], stop: () => new Promise((r) => { child.once('exit', r); child.kill('SIGTERM'); }) }); }
    });
    child.once('exit', (code) => { clearTimeout(timer); reject(new Error(`dev server stopped (${code}): ${err}`)); });
  });
}

const SIZES = { desktop: { width: 1440, height: 900 }, phone: { width: 390, height: 844 } };

test('instrument: Energy factor has one row when ideal is the same as rated, two when they differ', { skip: !playwright && 'no Playwright', timeout: 240000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer('instrument');
  try {
    for (const [name, viewport] of Object.entries(SIZES)) {
      const context = await browser.newContext({ viewport });
      const page = await context.newPage();
      for (const [car, same, rows] of [['c2', true, 1], ['c1', false, 2]]) {
        let answer = null;
        page.removeAllListeners('response');
        page.on('response', async (r) => { if (new URL(r.url()).pathname === `/api/v1/cars/${car}/efficiency` && r.ok()) answer = await r.json().catch(() => null); });
        await page.goto(`${server.origin}/cars/${car}/efficiency`);
        await page.waitForFunction(() => document.documentElement.dataset.ready === 'efficiency', null, { timeout: 30000 });
        await page.locator('.ef-factor-tbl tbody tr').first().waitFor({ timeout: 10000 });
        assert.equal(answer?.factor?.ideal_same_as_rated, same, `${name} ${car}: the flag from the server`);
        const heads = await page.$$eval('.ef-factor-tbl tbody tr .ef-rowhead', (n) => n.map((x) => x.textContent.trim()));
        assert.equal(heads.length, rows, `${name} ${car}: rows ${heads.join(' | ')}`);
        if (same) {
          assert.match(heads[0], /^Rated \(this car gives the same figure for ideal\)$/, `${name} ${car}`);
          assert.ok(!heads.some((h) => /^Ideal/.test(h)), `${name} ${car}: no Ideal row`);
        } else {
          assert.ok(/^Rated/.test(heads[0]) && /^Ideal/.test(heads[1]), `${name} ${car}: ${heads.join(' | ')}`);
        }
      }
      await context.close();
    }
  } finally {
    await server.stop();
    await browser.close();
  }
});

test('instrument: an imported or typed energy factor says so, with no readings counted behind it', { skip: !playwright && 'no Playwright', timeout: 240000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer('instrument');
  try {
    for (const [source, words] of [['imported', 'an import'], ['owner', 'typed by the owner']]) {
      const page = await browser.newPage({ viewport: SIZES.desktop });
      await page.route((u) => u.pathname === '/api/v1/cars/c1/efficiency', async (route) => {
        const res = await route.fetch();
        if (res.status() === 304) return route.fulfill({ response: res });
        const body = await res.json();
        Object.assign(body.factor, { source, readings: 0, as_of_ms: null });
        return route.fulfill({ response: res, json: body });
      });
      await page.goto(`${server.origin}/cars/c1/efficiency`);
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'efficiency', null, { timeout: 30000 });
      await page.locator('.ef-factor-tbl tbody tr').first().waitFor({ timeout: 10000 });
      const rows = await page.$$eval('.ef-factor-tbl tbody tr', (n) => n.map((x) => [...x.children].map((c) => c.textContent.trim())));
      assert.equal(rows.length, 2);
      assert.deepEqual(rows.map((r) => r[2]), ['—', '—'], source);
      assert.ok(rows.every((r) => r.length === 3), 'the source stands under the kind, not in a column of its own');
      const from = await page.$$eval('.ef-factor-tbl tbody tr td:first-child .sub', (n) => n.map((x) => x.textContent.trim()));
      assert.equal(from[0], words);
      assert.match(from[1], /the rated value and the car’s own ratio/);
      assert.doesNotMatch(await page.locator('.panel', { has: page.locator('.ef-factor-tbl') }).innerText(), /Each reading is one second/);
      await page.close();
    }
  } finally {
    await server.stop();
    await browser.close();
  }
});
