// The Timeline's line and dots (the Overview's Today card too), in Chromium on the dev API server: at every Interface
// size the line and each row's dot, the larger one of a drive or charge and the smaller one of a parked stretch alike,
// share one middle, so the line runs straight. (Each once had its own rounded half-size margin, and at sizes other
// than 100 the dots stood up to 2 px apart.) The map marker's heading arrow sits in the middle of its marker.
// Run: node --test ui/tools/timeline-dots.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

const { BUILTIN_PACKS } = require('./builtin-packs');
const SKIP = !playwright && 'Playwright is not installed';

function devServer(pack, extra = []) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', pack),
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

/** Runs `body({ origin, browser })` with a dev server for the pack. */
async function withPack(pack, body) {
  const browser = await playwright.chromium.launch();
  const server = await devServer(pack);
  try {
    await body({ origin: server.origin, browser });
  } finally {
    await server.stop();
    await browser.close();
  }
}

test('instrument: the Timeline\'s dots and line share one middle at every Interface size', { skip: SKIP, timeout: 300000 }, async () => {
  if (!BUILTIN_PACKS.includes('instrument')) return;
  await withPack('instrument', async ({ origin, browser }) => {
    const places = [
      { route: '/cars/c1', viewport: { width: 5120, height: 2160 }, within: '.today-tl' },
      // (the same screen at 110 and 125 percent: a pixel of the page is no whole pixel of the screen)
      { route: '/cars/c1', viewport: { width: 4655, height: 1964 }, dpr: 1.1, within: '.today-tl' },
      { route: '/cars/c1', viewport: { width: 4096, height: 1728 }, dpr: 1.25, within: '.today-tl' },
      { route: '/cars/c1/timeline', viewport: { width: 1440, height: 900 }, within: '.tl-rows' },
      { route: '/cars/c1/timeline', viewport: { width: 390, height: 844 }, within: '.tl-rows' },
    ];
    const sizes = new Set();
    for (const { route, viewport, within, dpr = 1 } of places) {
      for (const size of [80, 90, 100, 110, 125]) {
        const context = await browser.newContext({ viewport, deviceScaleFactor: dpr });
        const page = await context.newPage();
        await page.addInitScript((n) => { try { localStorage.setItem('sentrymate.device-size', JSON.stringify(n)); } catch { /* opaque origin */ } }, size);
        await page.goto(origin + route);
        await page.locator(`${within} .tl-rail i`).first().waitFor({ state: 'attached', timeout: 30000 });
        await page.evaluate(() => document.fonts.ready);
        const got = await page.evaluate((within) => [...document.querySelectorAll(`${within} .tl-rail`)].filter((r) => r.offsetWidth).map((rail) => {
          const r = rail.getBoundingClientRect(), d = rail.querySelector('i').getBoundingClientRect(), l = getComputedStyle(rail, '::before');
          return { dot: d.left + d.width / 2, off: d.top + d.height / 2 - (r.top + r.height / 2), line: r.left + parseFloat(l.left) + parseFloat(l.marginLeft) + parseFloat(l.width) / 2, width: d.width };
        }), within);
        const at = `${within} ${viewport.width} px, size ${size}, ${dpr * 100} percent`;
        assert.ok(got.length >= 1, `${at}: rows to look at (${got.length})`);
        for (const g of got) {
          sizes.add(`${size} ${g.width}`);
          assert.ok(Math.abs(g.dot - got[0].line) < 0.1, `${at}: a ${g.width} px dot stands ${(g.dot - got[0].line).toFixed(2)} px beside the line`);
          assert.ok(Math.abs(g.line - got[0].line) < 0.1, `${at}: the line is straight`);
          assert.ok(Math.abs(g.off) < 0.1, `${at}: the dot is in the middle of its row`);
        }
        // (a width a row's own text decides, its duration's, can put that row's line a pixel beside the others';
        // on a phone the line comes first in the row)
        const cols = await page.evaluate((within) => [...new Set([...document.querySelectorAll(`${within} .tl-item`)].filter((r) => r.offsetWidth).map((r) => getComputedStyle(r).gridTemplateColumns))], within);
        if (viewport.width > 800) assert.equal(cols.length, 1, `${at}: every row has the same columns: ${cols.join(' | ')}`);
        const heading = await page.evaluate(() => [...document.querySelectorAll('.car-marker-heading')].filter((h) => h.parentElement.offsetWidth).map((h) => {
          const a = h.getBoundingClientRect(), m = h.parentElement.getBoundingClientRect();
          return [a.left + a.width / 2 - m.left - m.width / 2, a.top + a.height / 2 - m.top - m.height / 2];
        }));
        for (const [x, y] of heading) assert.ok(Math.abs(x) < 0.1 && Math.abs(y) < 0.1, `${at}: the heading arrow is ${x.toFixed(2)}, ${y.toFixed(2)} px off its marker's middle`);
        await context.close();
      }
    }
    assert.ok(new Set([...sizes].filter((s) => s.startsWith('100 '))).size >= 2, `both dot sizes were seen: ${[...sizes]}`);
  });
});
