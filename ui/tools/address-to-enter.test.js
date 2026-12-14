// The address of this server to enter on another device (core/address.js), on the three places that give one: the
// Sentry USB's broker on Settings: Car control (of a car paired before, too), the built-in broker's settings to paste,
// and a new upload token. Opened straight at the server: the address it was opened at, never the certificate's first
// name (it can be an old one). Through a proxy or on the server itself: none until one is chosen, and the choice is
// kept for the next place. In Chromium on the dev server with made-up data, a made-up host name resolved to it.
// Run: node --test ui/tools/address-to-enter.test.js. Skipped when Playwright is not installed.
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

const ROW = (label) => `.mb-paste-row:has(.mb-paste-label:text-is("${label}"))`;

async function pairing(page, origin) {
  await page.goto(`${origin}/settings/car-control?car=c1`);
  await page.getByText('What the Sentry USB has from here').click();
  await page.locator(ROW('Broker')).waitFor();
  return page.locator(ROW('Broker'));
}
async function token(page, origin) {
  await page.goto(`${origin}/settings/cars?car=c1`);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-cars', null, { timeout: 30000 });
  await page.getByRole('button', { name: /token/i }).filter({ hasNotText: /revoke/i }).first().click();
  await page.locator('dialog[open] .addr').waitFor();
  return page.locator('dialog[open] input[aria-label="Server address"]');
}

test('the address to enter on another device', { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async (t) => {
  const browser = await playwright.chromium.launch({ args: ['--host-resolver-rules=MAP opened-at.example 127.0.0.1'] });
  const server = await devServer(['--carlink-login']);
  const port = new URL(server.origin).port, origin = `http://opened-at.example:${port}`;
  const errors = [];
  const open = async (opts = {}) => {
    const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, ...opts });
    const page = await context.newPage();
    page.on('pageerror', (e) => errors.push(e.message));
    return page;
  };
  try {
    await t.test('opened straight at the server: that address', async () => {
      const page = await open();
      const row = await pairing(page, origin);
      assert.match(await row.innerText(), new RegExp(`mqtts://opened-at\\.example:${port}(\\s|$)`));
      assert.equal(await page.locator('.addr-pick').isVisible(), false, 'nothing is asked');
      const field = await token(page, origin);
      assert.equal(await field.inputValue(), 'https://opened-at.example:10100/api/can/logs');
      await page.locator('dialog[open]').getByRole('button', { name: 'Use another address' }).click();
      await page.locator('dialog[open] input[name="address_upload"]').fill('192.0.2.3:700');
      assert.equal(await field.inputValue(), 'https://192.0.2.3:700/api/can/logs');
      await page.locator('dialog[open] input[name="address_upload"]').fill('localhost');
      assert.equal(await field.count(), 0, 'never an address no other device can use');
    });
    await t.test('through a proxy: asked, and a choice kept for the next place', async () => {
      const page = await open({ extraHTTPHeaders: { 'X-Forwarded-For': '192.0.2.99' } });
      const row = await pairing(page, origin);
      assert.doesNotMatch(await row.innerText(), /mqtts:/);
      assert.match(await page.locator('.addr-pick').innerText(), /through a proxy/);
      const first = page.locator('.addr-choices .btn').first();
      const host = await first.locator('.mono').innerText();
      await first.click();
      assert.ok((await row.innerText()).includes(`mqtts://${host}:`), await row.innerText());
      await page.locator('input[name="address_web"]').fill('192.0.2.3');
      assert.match(await row.innerText(), /mqtts:\/\/192\.0\.2\.3:443/);
    });
    await t.test('on the server itself: asked', async () => {
      const page = await open();
      const row = await pairing(page, server.origin);
      assert.doesNotMatch(await row.innerText(), /mqtts:/);
      assert.match(await page.locator('.addr-pick').innerText(), /on the server itself/);
    });
    await t.test('the built-in broker\'s settings to paste', async () => {
      const page = await open();
      await page.goto(`${origin}/settings/integrations?conn=mqtt_broker`);
      await page.locator('#mqtt-broker-paste').waitFor();
      const text = await page.locator('#mqtt-broker-paste').innerText();
      assert.ok(text.includes(`ssl://opened-at.example:${port}`) && text.includes(`mqtts://opened-at.example:${port}`), text);
    });
    assert.deepEqual(errors, []);
  } finally { await server.stop(); await browser.close(); }
});
