// One period picker: the top bar's. The report and list pages (Charges, Drives, Timeline, Logbook, Travel, Efficiency,
// Battery, Trip, Places) carry no second picker of their own, and still show the period in their head. Browser test in
// Chromium on the dev server with made-up data. Run: node --test ui/tools/period-single.test.js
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
      if (m) { clearTimeout(timer); resolve({ origin: m[1], stop: () => new Promise((r) => { child.once('exit', r); child.kill('SIGTERM'); }) }); }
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
after(async () => { await browser?.close(); await server?.stop(); });

const PAGES = [
  ['/cars/c1/charges', 'charges'], ['/cars/c1/drives', 'drives'], ['/cars/c1/timeline', 'timeline'], ['/cars/c1/logbook', 'logbook'],
  ['/travel', 'travel'], ['/cars/c1/efficiency', 'efficiency'], ['/cars/c1/battery', 'battery'], ['/cars/c1/trip', 'trip'], ['/places', 'places'],
];
for (const phone of [false, true]) {
  for (const [url, id] of PAGES) {
    test(`${id}${phone ? ' (phone)' : ''}: the top bar's picker is the only period picker, and nothing scrolls sideways`, { skip: SKIP, timeout: 90000 }, async () => {
      const context = await browser.newContext({ viewport: phone ? { width: 390, height: 844 } : { width: 1280, height: 900 }, locale: 'en-US', timezoneId: 'America/Los_Angeles' });
      const page = await context.newPage();
      try {
        await page.goto(`${server.origin}${url}`);
        await page.waitForSelector('.page-head, .page-title, h1', { timeout: 30000 });
        await page.waitForFunction(() => document.documentElement.dataset.ready, null, { timeout: 30000 });
        const n = await page.evaluate(() => {
          const label = document.querySelector('.topbar .period-label')?.textContent.trim() || 'Last 30 days';
          const outside = [...document.querySelectorAll('button, a.btn, summary')].filter((b) => !b.closest('.topbar, .period, .period-pop, .sidebar, nav, .tabbar'));
          return {
            pickers: outside.filter((b) => b.textContent.includes(label) || /^(Custom (period|window)|Last \d+ (days|hours)|All time)$/.test(b.textContent.trim())).map((b) => b.textContent.trim()),
            openers: outside.filter((b) => /period/i.test(b.getAttribute('title') || '') && /(picker|Choose the period)/i.test(b.getAttribute('title') || '')).length,
            wide: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          };
        });
        assert.deepEqual(n.pickers, [], `${id}: no period button in the page`);
        assert.equal(n.openers, 0, `${id}: no period picker in the page`);
        assert.ok(n.wide <= 1, `${id}: no sideways scroll (${n.wide} px)`);
        assert.equal(await page.locator('.period-btn').count(), 1, `${id}: the frame has the one picker`);
      } finally { await context.close(); }
    });
  }
}
