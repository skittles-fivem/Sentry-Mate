// The Vehicle card's Power on a charging car, in Chromium on the dev API server: the server's power is out of the
// pack, so a charge's is below zero; the card shows its size with "into the pack", never a minus sign with it.
// Run: node --test ui/tools/pack-power.test.js. Skipped when Playwright is not installed.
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
      '--port', '0'], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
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

test('instrument: a charging car\'s power reads as its size into the pack', { skip: !playwright && 'Playwright is not installed', timeout: 120000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    // the Now as the server sends it while charging: 1.5 kW into the pack
    await page.route(/\/api\/v1\/cars\/c2\/now(\?|$)/, async (route) => {
      const res = await route.fetch();
      const now = await res.json();
      now.power_kw = { value: -1.5, at_ms: now.power_kw?.at_ms ?? Date.now(), origin: now.power_kw?.origin ?? 'smo' };
      await route.fulfill({ response: res, json: now });
    });
    await page.goto(`${server.origin}/cars/c2`);
    await page.waitForFunction(() => /into the pack/.test(document.body.innerText), null, { timeout: 30000 });
    const text = (await page.evaluate(() => document.body.innerText)).replace(/\s+/g, ' ');
    const m = /Power ([−-]?[\d.]+) kW into the pack/.exec(text);
    assert.ok(m, `the card says the power into the pack: ${text.slice(0, 2000)}`);
    assert.equal(m[1], '1.5', 'its size, no minus sign');
  } finally {
    await browser.close();
    await server.stop();
  }
});
