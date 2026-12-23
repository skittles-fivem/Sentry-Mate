// The Overview's 12 V battery details (pages/car.js lvDetails): a car with a lithium 12 V battery has its four cells,
// how far they are apart, its temperature and the voltage it is charged to under the 12 V figure; they follow the live
// Now; any other car has nothing there. Run: node --test ui/tools/lv-cells.test.js. Skipped without Playwright.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const OPTS = { skip: !playwright && 'Playwright is not installed', timeout: 120000 };
const sp = (s) => s.replace(/[   ]/g, ' ');

async function withServer(args, f) {
  const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'), '--port', '0', ...args], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'ignore'] });
  const browser = await playwright.chromium.launch();
  try {
    const origin = await new Promise((resolve, reject) => {
      let out = '';
      const timer = setTimeout(() => reject(new Error('no dev server in 60 s')), 60000);
      child.stdout.on('data', (d) => { out += d; const m = /listening on (http:\/\/\S+?)\/?\s/.exec(out); if (m) { clearTimeout(timer); resolve(m[1]); } });
    });
    await f({ browser, origin });
  } finally { await browser.close(); child.kill('SIGTERM'); }
}
const open = async (page, url) => { await page.goto(url); await page.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 }); };
const rows = (page) => page.locator('.lv-cells dl > div').evaluateAll((l) => l.map((e) => [e.querySelector('dt').textContent, e.querySelector('dd').textContent]));

test('a lithium 12 V battery: four cells, imbalance, temperature in the person\'s unit and target, on a computer and a phone', OPTS, () => withServer([], async ({ browser, origin }) => {
  for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
    const phone = viewport.width < 600, context = await browser.newContext({ viewport, isMobile: phone, hasTouch: phone }), page = await context.newPage();
    const unit = (temperature) => context.request.patch(`${origin}/api/v1/me/preferences`, { headers: { 'X-Sentry-Mate': '1' }, data: { units: { temperature } } });
    await open(page, `${origin}/cars/c1`);
    const l = (await rows(page)).map((r) => r.map(sp));
    assert.deepEqual(l.map(([name]) => name), ['Cell 1', 'Cell 2', 'Cell 3', 'Cell 4', 'Imbalance', 'Temperature', 'Target']);
    assert.ok(l.slice(0, 4).every(([, v]) => /^3\.\d\d V$/.test(v)), l.join('|'));
    assert.deepEqual(l.slice(4).map(([, v]) => v), ['0.02 V', '9.5 °C', '15.8 V']);
    assert.equal(await page.getByRole('group', { name: '12 V battery details' }).count(), 1);
    const look = await page.evaluate(() => {
      const box = document.querySelector('.lv-cells'), b = box.getBoundingClientRect(), stats = document.querySelector('.gauge-stats--pack').getBoundingClientRect();
      const words = [...box.querySelectorAll('p, dt, dd')];
      return { under: b.top >= stats.bottom, over: document.documentElement.scrollWidth - innerWidth, least: Math.min(...words.map((e) => parseFloat(getComputedStyle(e).fontSize))), cut: words.filter((e) => e.scrollWidth > e.clientWidth + 1).map((e) => e.textContent) };
    });
    assert.ok(look.under && look.over <= 0 && !look.cut.length && look.least >= (phone ? 14 : 12), JSON.stringify(look));
    // a computer: both lists stand in the same columns, every figure of the second one under a cell of the first; a phone:
    // the four cells on one line and the three others on the next
    const spots = await page.locator('.lv-cells dl').evaluateAll((l) => l.map((d) => [...d.children].map((e) => { const r = e.getBoundingClientRect(); return [Math.round(r.left), Math.round(r.top)]; })));
    assert.equal(spots.length, 2);
    for (const list of spots) assert.equal(new Set(list.map(([, top]) => top)).size, 1, JSON.stringify(spots));
    if (!phone) for (const [x] of spots[1]) assert.ok(spots[0].some(([y]) => Math.abs(x - y) <= 1), JSON.stringify(spots));
    await unit('f');
    await open(page, `${origin}/cars/c1`);
    assert.equal(sp((await rows(page))[5][1]), '49.1 °F');
    await unit('c');
    await context.close();
  }
}));

test('a car that does not send them, and an answer without them, show only the voltage', OPTS, () => withServer([], async ({ browser, origin }) => {
  const page = await browser.newPage();
  await open(page, `${origin}/cars/c2`);
  assert.equal(await page.locator('.lv-cells').count(), 0);
  assert.match(sp(await page.locator('.gauge-stats--pack').textContent()), /12 V battery1\d\.\d V/);
  assert.equal(await page.evaluate(() => document.querySelector('.gauge-stats--pack').nextElementSibling.className), 'gauge-est', 'what follows stays where it was');
  await page.route(/\/cars\/c1\/now(\?|$)/, async (r) => { const res = await r.fetch(), b = await res.json(); delete b.lv_cells; await r.fulfill({ response: res, json: b }); });
  await page.route('**/api/v1/events', (r) => r.abort());
  await open(page, `${origin}/cars/c1`);
  assert.equal(await page.locator('.lv-cells').count(), 0);
}));

test('live, the cells follow the car\'s stream', OPTS, () => withServer(['--live-now', 'live'], async ({ browser, origin }) => {
  const page = await browser.newPage();
  await open(page, `${origin}/cars/c1`);
  const before = (await rows(page)).flat().join('|');
  await page.waitForFunction((b) => [...document.querySelectorAll('.lv-cells dl > div')].flatMap((e) => [...e.children].map((x) => x.textContent)).join('|') !== b, before, { timeout: 20000 });
  assert.equal((await rows(page)).length, 7);
}));
