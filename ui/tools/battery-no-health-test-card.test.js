// The Battery page has no battery health test card, whatever the car's tests: the test's data stays in the API, the
// Timeline keeps its row as history (it links nowhere) and the car overview's banner shows the live status, with no
// link to a card. The dev server gives c1 a test going on, c2 two that ran through.
// Run: node --test ui/tools/battery-no-health-test-card.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

function devServer() {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'),
      '--port', '0', '--freeze-clock', '--health-test', 'ongoing'], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
    let out = '', err = '';
    const timer = setTimeout(() => { child.kill('SIGKILL'); reject(new Error(`no dev server in 60 s: ${err}`)); }, 60000);
    child.stderr.on('data', (d) => { err = (err + d).slice(-5000); });
    child.stdout.on('data', (d) => {
      out += d;
      const m = /listening on (http:\/\/\S+?)\/?\s/.exec(out);
      if (m) { clearTimeout(timer); resolve({ origin: m[1], stop: () => new Promise((r) => { child.once('exit', r); child.kill('SIGTERM'); }) }); }
    });
    child.once('exit', (code) => { clearTimeout(timer); reject(new Error(`the dev server stopped (${code}): ${err}`)); });
  });
}

const open = async (context, origin, p, ready) => {
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.goto(origin + p);
  await page.waitForFunction((id) => document.documentElement.dataset.ready === id, ready, { timeout: 30000 });
  return { page, errors };
};

test('instrument: no battery health test card on Battery, no link to one anywhere', { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
  const server = await devServer();
  const browser = await playwright.chromium.launch();
  try {
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    for (const car of ['c1', 'c2']) {
      const { page, errors } = await open(context, server.origin, `/cars/${car}/battery`, 'battery');
      assert.equal(await page.locator('#health-test').count(), 0, `${car}: no card`);
      assert.doesNotMatch(await page.locator('main, body').first().innerText(), /Battery health test|Service mode/, `${car}: no words of the card`);
      assert.deepEqual(errors, []);
      await page.close();
      // the data is still served: only the card is gone
      const bat = await (await context.request.get(`${server.origin}/api/v1/cars/${car}/battery`)).json();
      assert.ok(bat.health_tests.length > 0 || bat.current_test, `${car}: the API still has its tests`);
    }
    {
      // the Timeline keeps the row as history, with no link to the removed card
      const { page, errors } = await open(context, server.origin, '/cars/c2/timeline?preset=all&kinds=health_test', 'timeline');
      const rows = page.locator('.tl-kind', { hasText: 'Battery health test' });
      assert.ok(await rows.count() > 0, 'the health test rows are listed');
      assert.equal(await page.locator('a[href*="health-test"], a[href*="test="]').count(), 0, 'no link to a card');
      assert.equal(await rows.evaluateAll((els) => els.filter((e) => e.tagName === 'A').length), 0, 'the kind label is not a link');
      assert.deepEqual(errors, []);
      await page.close();
    }
    {
      // the overview banner of the test going on is status only
      const { page, errors } = await open(context, server.origin, '/cars/c1', 'car');
      assert.equal(await page.locator('.ht-banner a').count(), 0, 'the banner links nowhere');
      assert.equal(await page.locator('a[href*="health-test"]').count(), 0);
      assert.deepEqual(errors, []);
      await page.close();
    }
  } finally {
    await browser.close();
    await server.stop();
  }
});