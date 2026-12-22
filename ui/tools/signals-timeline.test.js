// The scrollable timeline of "Signals over time" (core/scrub.js) in Chromium on the dev API server: a drag pans, the
// wheel zooms around the pointer, a page that is being scrolled keeps scrolling under the wheel, a pinch on a touch
// phone zooms, a vertical swipe scrolls the page and does not pan the chart, and the data is asked for once the view
// rests, not once per frame.
// Run: node --test ui/tools/signals-timeline.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');
const { pathToFileURL } = require('url');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

function devServer() {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'),
      '--port', '0', '--freeze-clock'], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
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

const DAY = 86400000;
// 2026-11-16 17:30 UTC: the dev server's frozen "now"
const NOW = 1794850200000;
const view = (page) => {
  const q = new URL(page.url()).searchParams;
  return { start: Number(q.get('start')), end: Number(q.get('end')) };
};
const span = (v) => v.end - v.start;

// the page on a car with a view of a day and a half, and the chart's box
async function open(browser, origin, opts = {}) {
  const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, ...opts });
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  const requests = [];
  page.on('request', (r) => { if (/\/api\/v1\/cars\/[^/]+\/(signals|series)\?/.test(r.url()) && !/from_ms=0&/.test(r.url()) && !/max_points=400(&|$)/.test(r.url())) requests.push(r.url()); });
  const start = NOW - 36 * 3600000, end = NOW - 12 * 3600000;
  await page.goto(`${origin}/cars/c1/signals-chart?series=soc_display,bms_state&start=${start}&end=${end}`);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'signals-chart', null, { timeout: 30000 });
  const canvas = page.locator('.scrub-canvas');
  await canvas.scrollIntoViewIfNeeded();
  await page.waitForTimeout(900); // the page rests: no scroll in the last moments, the first load is in
  return { context, page, canvas, errors, requests, start, end };
}

// the plot's left edge and width in the page (the canvas has a gutter of labels on its left)
async function plotBox(page) {
  return page.evaluate(() => {
    const r = document.querySelector('.scrub-canvas').getBoundingClientRect();
    const rem = parseFloat(getComputedStyle(document.documentElement).fontSize);
    const l = 2.9 * rem, rt = 0.65 * rem;
    return { x: r.left + l, w: r.width - l - rt, top: r.top, h: r.height };
  });
}
async function settled(page, ms = 700) { await page.waitForTimeout(ms); }

test('Signals over time: a car silent for days opens on its last values, any other on the last 6 hours', async () => {
  const { firstView } = await import(pathToFileURL(path.join(UI_DIR, 'packs', 'instrument', 'web', 'core', 'signals.js')).href);
  const H = 3600000, bounds = [NOW - 90 * DAY, NOW];
  for (const newest of [NOW - 60000, NOW - 5 * H, null, undefined]) assert.deepEqual(firstView(bounds, newest), [NOW - 6 * H, NOW]);
  const [from, to] = firstView(bounds, NOW - 3 * DAY);
  assert.ok(to - from === 6 * H && from < NOW - 3 * DAY && to > NOW - 3 * DAY && to < NOW - 2 * DAY);
});

test('Signals over time: a drag pans, the wheel zooms around the pointer, the data is asked for once the view rests', { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  try {
    const { context, page, canvas, errors, requests, start, end } = await open(browser, server.origin);
    const first = requests.length;
    assert.ok(first >= 1, 'the first load asked for the data');
    const pb = await plotBox(page);
    const y = pb.top + pb.h / 2;

    // drag the chart 200 px to the right: the view moves earlier by 200 px of time, the span stays
    await page.mouse.move(pb.x + pb.w / 2, y);
    await page.mouse.down();
    for (let i = 1; i <= 40; i++) { await page.mouse.move(pb.x + pb.w / 2 + i * 5, y); }
    await page.mouse.up();
    await settled(page);
    let v = view(page);
    const dt = (200 / pb.w) * (end - start);
    assert.ok(Math.abs(span(v) - (end - start)) < 2000, `the span stays: ${span(v)} vs ${end - start}`);
    assert.ok(Math.abs((start - v.start) - dt) < dt * 0.03 + 3000, `the view moved earlier by about ${Math.round(dt)} ms, moved ${start - v.start}`);
    // 40 moves in one drag are not 40 requests: at most the load the end of the drag needs
    assert.ok(requests.length - first <= 2, `requests during and after the drag: ${requests.length - first}`);

    // the wheel zooms in around the pointer: the time under it stays under it
    const before = view(page);
    const px = pb.x + pb.w * 0.75;
    const frac = (px - pb.x) / pb.w;
    const tUnder = before.start + frac * span(before);
    await page.mouse.move(px, y);
    await page.waitForTimeout(500);
    await page.mouse.wheel(0, -300);
    await page.waitForTimeout(100);
    await page.mouse.wheel(0, -300);
    await settled(page);
    v = view(page);
    assert.ok(span(v) < span(before) * 0.8, `the wheel zoomed in: ${span(before)} -> ${span(v)}`);
    const tAfter = v.start + frac * span(v);
    assert.ok(Math.abs(tAfter - tUnder) < span(v) * 0.01 + 2000, `the time under the pointer stayed: ${tAfter - tUnder} ms`);

    // a page that was just scrolled goes on scrolling under the wheel instead of zooming
    const y0 = await page.evaluate(() => window.scrollY);
    const keep = view(page);
    await page.evaluate(() => window.scrollBy(0, 10));
    await page.mouse.wheel(0, 120);
    await page.waitForTimeout(100);
    await page.mouse.wheel(0, 120);
    await settled(page);
    assert.ok(await page.evaluate(() => window.scrollY) > y0 + 10, 'the page scrolled');
    const kept = view(page);
    assert.ok(Math.abs(span(kept) - span(keep)) < 1000, `the chart did not zoom: ${span(keep)} -> ${span(kept)}`);

    // sideways scroll pans
    const before2 = view(page);
    await canvas.scrollIntoViewIfNeeded();
    await page.waitForTimeout(500);
    const pb2 = await plotBox(page);
    await page.mouse.move(pb2.x + pb2.w / 2, pb2.top + pb2.h / 2);
    await page.mouse.wheel(150, 0);
    await settled(page);
    const after2 = view(page);
    assert.ok(after2.start > before2.start, `a sideways scroll moved the view later: ${after2.start - before2.start}`);

    // the limits: never under 5 minutes
    for (let i = 0; i < 40; i++) { await page.mouse.wheel(0, -400); await page.waitForTimeout(30); }
    await settled(page);
    v = view(page);
    assert.ok(span(v) >= 5 * 60000 - 1000 && span(v) < 6 * 60000, `5 minutes at the most zoomed in: ${span(v)}`);
    assert.deepEqual(errors, []);
    await context.close();
  } finally {
    await browser.close();
    await server.stop();
  }
});

test('Signals over time: buttons, presets and keys move the view', { skip: !playwright && 'Playwright is not installed', timeout: 120000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  try {
    const { context, page, canvas, errors, start, end } = await open(browser, server.origin);
    await page.click('.scrub-preset[data-preset="3600000"]');
    await settled(page);
    let v = view(page);
    assert.ok(Math.abs(span(v) - 3600000) < 1000, `1 h: ${span(v)}`);
    assert.ok(Math.abs((v.start + v.end) / 2 - (start + end) / 2) < 2000, 'the centre stays');
    await page.click('[data-scrub="in"]');
    await settled(page);
    assert.ok(Math.abs(span(view(page)) - 1800000) < 1000);
    await page.click('[data-scrub="out"]');
    await page.click('[data-scrub="out"]');
    await settled(page);
    assert.ok(Math.abs(span(view(page)) - 7200000) < 1000);
    const c = view(page);
    await page.click('[data-scrub="later"]');
    await settled(page);
    assert.ok(Math.abs(view(page).start - (c.start + 3600000)) < 1000, 'later moves half a view');
    await canvas.focus();
    await page.keyboard.press('ArrowLeft');
    await page.keyboard.press('+');
    await settled(page);
    v = view(page);
    assert.ok(Math.abs(span(v) - 3600000) < 1000, `+ zooms in: ${span(v)}`);
    // the whole bounds, limited to the widest view (14 days)
    await page.click('.scrub-preset[data-preset="all"]');
    await settled(page);
    assert.ok(span(view(page)) <= 14 * DAY + 1000);
    assert.ok(await page.getAttribute('.scrub-canvas', 'aria-label'));
    assert.deepEqual(errors, []);
    await context.close();
  } finally {
    await browser.close();
    await server.stop();
  }
});

// Touch input through the browser's own touch events (Input.dispatchTouchEvent): fingers = [[x, y], ...] at the
// start, and for each step the fingers' positions.
async function touchGesture(cdp, page, from, to, steps = 14) {
  const pts = (list) => list.map(([x, y], i) => ({ x, y, id: i + 1 }));
  await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: pts(from) });
  for (let i = 1; i <= steps; i++) {
    const f = i / steps;
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: pts(from.map(([x, y], k) => [x + (to[k][0] - x) * f, y + (to[k][1] - y) * f])) });
    await page.waitForTimeout(16);
  }
  await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
}

test('Signals over time on a phone: a pinch zooms, a sideways drag pans, a vertical swipe scrolls the page and does not pan', { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  try {
    const { context, page, canvas, errors, requests, start, end } = await open(browser, server.origin, {
      viewport: { width: 390, height: 844 }, deviceScaleFactor: 3, hasTouch: true, isMobile: true,
    });
    const cdp = await context.newCDPSession(page);
    const pb = await plotBox(page);
    const cx = pb.x + pb.w / 2;

    // a vertical swipe that begins on the chart scrolls the page, and the view does not change
    const scrollY0 = await page.evaluate(() => window.scrollY);
    const room = await page.evaluate(() => document.documentElement.scrollHeight - innerHeight - window.scrollY);
    const y = Math.max(120, Math.min(pb.top + pb.h / 2, 700));
    // a finger moving up scrolls the page down; at the bottom of the page, the other way
    await touchGesture(cdp, page, [[cx, y]], [[cx + 3, room > 250 ? y - 200 : y + 200]]);
    await settled(page, 900);
    const scrollY1 = await page.evaluate(() => window.scrollY);
    assert.ok(Math.abs(scrollY1 - scrollY0) > 50, `the page scrolled: ${scrollY0} -> ${scrollY1}`);
    let v = view(page);
    assert.ok(Math.abs(v.start - start) < 2000 && Math.abs(v.end - end) < 2000, `the view did not move: ${v.start - start}, ${v.end - end}`);

    // back to the chart
    await canvas.scrollIntoViewIfNeeded();
    await page.waitForTimeout(700);
    const pb2 = await plotBox(page);
    const y2 = Math.max(60, Math.min(pb2.top + pb2.h / 2, 760));
    const x2 = pb2.x + pb2.w / 2;

    // a sideways drag pans
    const startReq = requests.length;
    await touchGesture(cdp, page, [[x2 - 60, y2]], [[x2 + 60, y2]]);
    await settled(page, 900);
    v = view(page);
    assert.ok(v.start < start - 1000, `a drag to the right moved the view earlier: ${start - v.start}`);
    assert.ok(Math.abs(span(v) - (end - start)) < 2000, 'and kept its span');

    // a pinch (fingers apart, 60 px to 160 px) zooms in
    const before = view(page);
    await touchGesture(cdp, page, [[x2 - 30, y2], [x2 + 30, y2]], [[x2 - 80, y2], [x2 + 80, y2]]);
    await settled(page, 900);
    v = view(page);
    const ratio = span(v) / span(before);
    assert.ok(ratio < 0.5 && ratio > 0.3, `the pinch zoomed in about 2.7x: ${span(before)} -> ${span(v)}`);
    // the middle of the fingers held its time
    const mid0 = (before.start + before.end) / 2, mid1 = (v.start + v.end) / 2;
    assert.ok(Math.abs(mid1 - mid0) < span(before) * 0.1, `the middle held: ${mid1 - mid0}`);
    assert.ok(requests.length - startReq <= 4, `the gestures did not ask for data at every frame: ${requests.length - startReq}`);
    // pinching did not zoom the page
    assert.equal(await page.evaluate(() => window.visualViewport.scale), 1);

    // a tap puts the cursor where it was tapped and it stays (a vertical line is drawn on the canvas)
    await page.touchscreen.tap(x2 + 40, y2);
    await page.waitForTimeout(500);
    const drawn = await canvas.evaluate((c, x) => {
      const r = c.getBoundingClientRect();
      const px = Math.round((x - r.left) * (c.width / r.width));
      const d = c.getContext('2d').getImageData(px - 2, Math.round(c.height * 0.3), 5, 1).data;
      let lit = 0;
      for (let i = 0; i < d.length; i += 4) if (d[i + 3] > 180) lit++;
      return lit;
    }, x2 + 40);
    assert.ok(drawn > 0, 'the cursor line is on the canvas');
    assert.deepEqual(errors, []);
    await context.close();
  } finally {
    await browser.close();
    await server.stop();
  }
});

test('Signals over time: a named signal missing from the latest rows still draws bands, and Try again keeps them', { skip: !playwright && 'Playwright is not installed', timeout: 120000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  try {
    const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
    const page = await context.newPage();
    const errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    let failLatest = true;
    await page.route(/\/signals\/latest/, (route) => (failLatest ? route.fulfill({ status: 500, contentType: 'application/json', body: '{"error":{"code":"internal","message":"down"}}' }) : route.continue()));
    const start = NOW - 36 * 3600000, end = NOW - 12 * 3600000;
    await page.goto(`${server.origin}/cars/c1/signals-chart?series=bms_state&start=${start}&end=${end}`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'signals-chart', null, { timeout: 30000 });
    // the lane was taken for a line; its data is bands, so it is drawn as bands
    await page.waitForFunction(() => document.querySelector('.scrub')?.dataset.laneTypes === 'bands', null, { timeout: 15000 });
    assert.equal(await page.locator('.scrub-msg-text').count() ? await page.locator('.scrub-msg-text').first().isVisible() : false, false, 'no error on the chart');
    // Try again after the list failed: the lane is made from the row, as bands
    failLatest = false;
    await page.getByRole('button', { name: 'Try again' }).click();
    await page.waitForSelector('.sig-row[data-signal="bms_state"].is-on', { timeout: 15000 });
    await page.waitForTimeout(500);
    assert.equal(await page.locator('.scrub').getAttribute('data-lane-types'), 'bands');
    assert.equal(await page.locator('.scrub-chip .scrub-swatch--bands').count(), 1, 'the chip shows bands');
    assert.deepEqual(errors, []);
    await context.close();
  } finally {
    await browser.close();
    await server.stop();
  }
});
