// No page is wider than its window, at any display scale or zoom: a window's width is then often no whole number of
// device pixels, and what core/snap.js rounds up must not end after it (the window would get a scrollbar at the bottom).
// A real window is resized in Chromium with the scale given to the browser itself and scrollbars that take room.
// Run: node --test ui/tools/window-width.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

function devServer() {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'), '--port', '0', '--control', 'ok'],
      { cwd: path.dirname(UI_DIR), stdio: ['ignore', 'pipe', 'ignore'] });
    let out = '';
    const timer = setTimeout(() => { child.kill('SIGKILL'); reject(new Error('no dev server in 60 s')); }, 60000);
    child.stdout.on('data', (d) => {
      out += d;
      const m = /listening on (http:\/\/\S+?)\/?\s/.exec(out);
      if (m) { clearTimeout(timer); resolve({ origin: m[1], stop: () => new Promise((r) => { child.once('exit', r); child.kill('SIGTERM'); }) }); }
    });
  });
}

test('no page is wider than its window while that is resized, at display scales between whole ones', { skip: !playwright && 'Playwright is not installed', timeout: 300000 }, async () => {
  const server = await devServer();
  try {
    const bad = [];
    for (const scale of [0.9, 1.1, 1.25, 1.75]) {
      const browser = await playwright.chromium.launch({ ignoreDefaultArgs: ['--hide-scrollbars'], args: [`--force-device-scale-factor=${scale}`, '--window-size=1500,900'] });
      try {
        const page = await (await browser.newContext({ viewport: null })).newPage();
        const cdp = await page.context().newCDPSession(page);
        for (const at of ['/settings/server', '/cars/c1/controls']) {
          await page.goto(server.origin + at);
          await page.waitForFunction(() => document.documentElement.dataset.ready && document.documentElement.clientHeight < document.documentElement.scrollHeight);
          const { windowId } = await cdp.send('Browser.getWindowForTarget');
          // (1508: the rows of Controls are a fraction of a pixel narrower than where they are laid out another way)
          for (const width of [1500, 1501, 1502, 1503, 1505, 1508, 1509, 1511, 1622, 2185, 1200, 901]) {
            await cdp.send('Browser.setWindowBounds', { windowId, bounds: { width, height: 900 } });
            // what stands a moment after the resize counts, not the frames in between
            const fits = () => { const e = document.documentElement; return e.scrollWidth <= e.clientWidth && window.innerHeight === e.clientHeight; };
            await page.waitForTimeout(60);
            if (!await page.waitForFunction(fits, null, { timeout: 3000 }).then(() => true, () => false)) bad.push(`${at} at scale ${scale}, window ${width}`);
          }
        }
      } finally { await browser.close(); }
    }
    assert.deepEqual(bad, []);
  } finally { await server.stop(); }
});
