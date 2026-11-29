// The battery health test card of the Battery page in Chromium on the dev server (c1 has a test going on with the CAN
// Bridge unpowered, c2 two that ran through): the CAN-silent wording stands where the live pack load would be, the
// Service mode % field PUTs and shows the server's 422 under the field, and a past test opens from the history.
// Run: node --test ui/tools/battery-health-test.test.js. Skipped when Playwright is not installed.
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

const open = async (context, origin, p) => {
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.goto(origin + p);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'battery', null, { timeout: 30000 });
  await page.waitForSelector('#health-test .ht-body');
  return { page, errors };
};

test('instrument: the battery health test card', { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
  const server = await devServer();
  const browser = await playwright.chromium.launch();
  try {
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    // the test going on, CAN silent: the wording, and no live pack load
    {
      const { page, errors } = await open(context, server.origin, '/cars/c1/battery');
      const card = await page.locator('#health-test').innerText();
      assert.match(card, /CAN Bridge unpowered: no CAN data since \d{1,2}:\d{2}/);
      assert.match(card, /Discharging/);
      assert.match(await page.locator('#health-test .ht-tl-note').innerText(), /stop where the CAN Bridge lost power/);
      const load = await page.locator('#health-test .ht-now-side .metric', { hasText: 'Pack load' }).innerText();
      assert.doesNotMatch(load, /\d\s*kW/, load);
      assert.deepEqual(errors, []);
      await page.close();
    }
    // a test that ran through: the Service mode field, a 422 under it, then a saved value
    const c2 = await (await context.request.get(`${server.origin}/api/v1/cars/c2/battery`)).json();
    assert.equal(c2.health_tests.length, 2);
    const [newest, older] = c2.health_tests;
    {
      const { page, errors } = await open(context, server.origin, '/cars/c2/battery');
      // no CAN gap in this test: a plain footnote, nothing about the CAN Bridge losing power
      const tlNote = await page.locator('#health-test .ht-tl-note').innerText();
      assert.match(tlNote, /come from CAN/);
      assert.doesNotMatch(tlNote, /lost power|CAN Bridge/);
      const input = page.locator('#health-test input[name="service_health_pct"]');
      await input.fill('188');
      await page.locator('#health-test form button[type="submit"]').click();
      await page.waitForSelector('#health-test .form-error:not([hidden])');
      assert.match(await page.locator('#health-test .form-error').innerText(), /between 0 and 100/);
      await input.fill('91.5');
      await page.locator('#health-test form button[type="submit"]').click();
      await page.waitForFunction(() => document.querySelector('#health-test .ht-step:last-child')?.innerText.includes('91.5'));
      const got = await (await context.request.get(`${server.origin}/api/v1/cars/c2/battery`)).json();
      assert.equal(got.health_tests[0].service_health_pct, 91.5);
      // a past test opens from the history, in the address too
      await page.locator('#health-test .ht-table tbody tr', { hasText: 'Done' }).nth(1).locator('td').first().click();
      await page.waitForFunction((id) => new URL(location.href).searchParams.get('test') === id, older.id);
      assert.match(await page.locator('#health-test .ht-when').innerText(), /\d/);
      assert.equal(await page.locator('#health-test input[name="service_health_pct"]').inputValue(), '');
      assert.deepEqual(errors, []);
      await page.close();
    }
    {
      // the link itself opens it
      const { page, errors } = await open(context, server.origin, `/cars/c2/battery?test=${older.id}`);
      assert.equal(await page.locator('#health-test .ht-table tr.is-current').count(), 1);
      assert.notEqual(older.id, newest.id);
      assert.deepEqual(errors, []);
      await page.close();
    }
  } finally {
    await browser.close();
    await server.stop();
  }
});
