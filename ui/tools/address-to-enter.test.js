// What another device is to be given is the address Sentry Mate was opened at, not the first name in the server's
// certificate (which can be an old address: a server moved since keeps it): the broker address of a car's Sentry USB on
// Settings: Car control, also of one paired before, and the server address shown with a new upload token. Opened at a
// loopback address, the server's own stands. In Chromium on the dev server with made-up data, the made-up host name
// resolved to it. Run: node --test ui/tools/address-to-enter.test.js. Skipped when Playwright is not installed.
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

test('the address to enter on another device is the one Sentry Mate was opened at', { skip: !playwright && 'Playwright is not installed', timeout: 120000 }, async () => {
  const browser = await playwright.chromium.launch({ args: ['--host-resolver-rules=MAP opened-at.example 127.0.0.1'] });
  const server = await devServer(['--carlink-login']);
  const port = new URL(server.origin).port;
  const broker = async (origin) => {
    const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
    const said = page.waitForResponse((r) => /\/cars\/c1\/control\/pairing$/.test(new URL(r.url()).pathname) && r.status() === 200);
    await page.goto(`${origin}/settings/car-control?car=c1`);
    const own = (await (await said).json()).broker.url;
    await page.getByText('What the Sentry USB has from here').click();
    const row = page.locator('.mb-paste-row', { has: page.locator('.mb-paste-label', { hasText: /^Broker$/ }) });
    await row.waitFor();
    return { page, own, row: await row.innerText() };
  };
  try {
    const at = await broker(`http://opened-at.example:${port}`);
    assert.ok(!at.own.includes('opened-at.example'), `the server's own is another: ${at.own}`);
    assert.match(at.row, new RegExp(`mqtts://opened-at\\.example:${/:(\d+)$/.exec(at.own)[1]}(\\s|$)`));
    assert.ok(!at.row.includes(new URL(at.own.replace('mqtts', 'https')).hostname), at.row);
    const here = await broker(server.origin);
    assert.ok(here.row.includes(here.own), `opened on the server itself: its own: ${here.row}`);

    await at.page.goto(`http://opened-at.example:${port}/settings/cars?car=c1`);
    await at.page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-cars', null, { timeout: 30000 });
    await at.page.getByRole('button', { name: /token/i }).filter({ hasNotText: /revoke/i }).first().click();
    const field = at.page.locator('dialog[open] input[aria-label="Server address"]');
    await field.waitFor();
    assert.equal(await field.inputValue(), 'https://opened-at.example:10100/api/can/logs');
  } finally { await server.stop(); await browser.close(); }
});
