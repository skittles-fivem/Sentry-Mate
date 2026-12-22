// The Timeline's line and dots (the Overview's Today card too), in Chromium on the dev API server: at every Interface
// size the line and each row's dot, the larger one of a drive or charge and the smaller one of a parked stretch alike,
// share one middle, so the line runs straight. Read from the painted pixels, at whole and at broken screen scales: boxes
// that share a middle on paper can still land half a pixel apart, each put on whole pixels by itself. The map marker's heading arrow sits in the middle of its marker.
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

/** The middle of what stands out along one line of pixels (its soft edges weighed in), and its width: pixels of at least half the strongest contrast. */
const READ = `(async ([b64, rows]) => {
  const im = await createImageBitmap(await (await fetch('data:image/png;base64,' + b64)).blob());
  const g = new OffscreenCanvas(im.width, im.height).getContext('2d');
  g.drawImage(im, 0, 0);
  const middle = (x, y, w, h) => {
    const d = g.getImageData(x, y, w, h).data, v = [];
    for (let i = 0; i < d.length; i += 4) v.push([d[i], d[i + 1], d[i + 2]]);
    const c = v.map((p) => Math.max(...p.map((n, k) => Math.abs(n - v[0][k])))), top = Math.max(...c), on = c.map((n, i) => (n >= top / 2 ? i : -1)).filter((i) => i >= 0);
    let sum = 0, of = 0;
    for (let i = Math.max(0, on[0] - 1); i <= Math.min(c.length - 1, on[on.length - 1] + 1); i++) { sum += c[i]; of += c[i] * (i + 0.5); }
    return { at: (w > 1 ? x : y) + (sum ? of / sum : 0), width: on[on.length - 1] - on[0] + 1, top };
  };
  return rows.map((r) => {
    const dot = middle(r.x, r.mid, r.w, 1);
    return { dot, line: r.lines.map((y) => middle(r.x, y, r.w, 1)), down: middle(Math.floor(dot.at), r.top, 1, r.h) };
  });
})`;

/** A day of five stretches, for the Overview's card: the dev server's own day has too few rows to have a line. */
function busyDay(place) {
  const minute = 60000, day = Date.UTC(2026, 11, 16, 11, 24);
  return [
    ['charge', 79, 158, { ref: { charge: 'x1' }, energy_delta_kwh: 8.8, range_delta_km: 56, end_ms: null }],
    ['parked', 78, 79, {}],
    ['drive', 68, 78, { ref: { drive: 'x2' }, end: place, distance_km: 11, energy_delta_kwh: -1.8 }],
    ['parked', 65, 68, {}],
    ['drive', 64, 65, { ref: { drive: 'x3' }, end: place, distance_km: 0.2, energy_delta_kwh: -0.04 }],
  ].map(([kind, from, to, more]) => ({ kind, start_ms: day + from * minute, end_ms: day + to * minute, duration_ms: (to - from) * minute, start: place, parked_ms: { awake: (to - from) * minute }, energy_delta_kwh: -0.02, soc_end_pct: 84, soc_delta_pct: 0, ...more }));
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
      { route: '/cars/c1', viewport: { width: 4819, height: 2033 }, dpr: 1.0625, within: '.today-tl' },
      { route: '/cars/c1', viewport: { width: 3413, height: 1440 }, dpr: 1.5, within: '.today-tl' },
      { route: '/cars/c1', viewport: { width: 5689, height: 2400 }, dpr: 0.9, within: '.today-tl' },
      // (where the middle falls on the screen moves with the window's width)
      ...[2327, 2331, 2336, 3141, 3146].map((width) => ({ route: '/cars/c1', viewport: { width, height: 1600 }, dpr: 1.1, within: '.today-tl', only: [90, 100] })),
      ...[2845, 2850, 2853, 3411].map((width) => ({ route: '/cars/c1', viewport: { width, height: 1600 }, dpr: 1.35, within: '.today-tl', only: [100] })),
      { route: '/cars/c1/timeline', viewport: { width: 1309, height: 818 }, dpr: 1.1, within: '.tl-rows' },
      { route: '/cars/c1/timeline', viewport: { width: 412, height: 915 }, dpr: 2.625, within: '.tl-rows' },
      { route: '/cars/c1/timeline', viewport: { width: 1440, height: 900 }, within: '.tl-rows' },
      { route: '/cars/c1/timeline', viewport: { width: 390, height: 844 }, within: '.tl-rows' },
    ];
    const sizes = new Set(), wrong = [], reader = await browser.newPage();
    const todo = places.flatMap((p) => (p.only || [80, 90, 100, 110, 125]).map((size) => ({ dpr: 1, ...p, size })));
    // (three at a time)
    await Promise.all([0, 1, 2].map(async () => {
      for (let one; (one = todo.shift());) {
        const { route, viewport, within, dpr, size } = one;
        const context = await browser.newContext({ viewport, deviceScaleFactor: dpr });
        const page = await context.newPage();
        // (nothing behind the line and the dots, so what stands out is them. Both sheets are asked for on either page: its
        // own, and the other main page's once the browser is idle, which may still be on its way at the end)
        await page.route(/\/(car|timeline)\.css/, async (route) => {
          const res = await route.fetch();
          await route.fulfill({ response: res, body: `${await res.text()}\n.tl-item.tl-item.tl-item { background: var(--panel-solid) !important; }` });
        });
        if (within === '.today-tl') await page.route(/\/cars\/c1\/timeline\?/, async (route) => {
          const res = await route.fetch(), json = await res.json(), at = json.items ? json : json.data;
          at.items = busyDay(at.items.find((x) => x.start?.place)?.start || null);
          await route.fulfill({ response: res, json });
        });
        await page.addInitScript((n) => { try { localStorage.setItem('sentrymate.device-size', JSON.stringify(n)); } catch { /* opaque origin */ } }, size);
        await page.goto(origin + route);
        await page.waitForFunction(() => document.documentElement.dataset.ready, null, { timeout: 30000 }); // (drawn, not still being put together)
        await page.locator(`${within} .tl-rail i`).first().waitFor({ state: 'attached', timeout: 30000 });
        await page.evaluate(() => document.fonts.ready);
        await page.evaluate((within) => { if (within === '.tl-rows') document.querySelector(`${within} .tl-item`).scrollIntoView({ block: 'center', behavior: 'instant' }); }, within);
        await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));
        const rows = await page.evaluate(([within, dpr]) => [...document.querySelectorAll(`${within} .tl-item`)].filter((i) => i.offsetWidth).map((item) => {
          const r = item.querySelector('.tl-rail').getBoundingClientRect(), px = (n) => Math.round(n * dpr);
          const edge = 0.08 * r.height;
          return { x: px(r.left - 8), w: px(r.width + 16), top: px(r.top) + 1, h: px(r.height) - 2, mid: Math.floor((r.top + r.height / 2) * dpr), middle: (r.top + r.height / 2) * dpr,
            lines: [item.matches(':first-child') ? 0 : r.top + edge, item.matches(':last-child') ? 0 : r.bottom - edge].filter(Boolean).map((y) => Math.floor(y * dpr)), state: item.dataset.state,
            seen: [r.top + 1, r.top + r.height / 2, r.bottom - 1].every((y) => item.contains(document.elementFromPoint(r.left + r.width / 2, y))) };
        }).filter((r) => r.seen), [within, dpr]);
        const got = await reader.evaluate(`${READ}(${JSON.stringify([(await page.screenshot()).toString('base64'), rows])})`);
        const at = `${within} ${viewport.width} px, size ${size}, scale ${dpr}`;
        if (!got.length) wrong.push(`${at}: no rows to look at (${got.length})`);
        const lines = got.flatMap((g) => g.line);
        if (!lines.length) wrong.push(`${at}: no line to look at (${got.length} rows)`);
        for (const l of lines) {
          if (Math.abs(l.at - lines[0].at) > 0.15 || Math.abs(l.width - lines[0].width) > 1) wrong.push(`${at}: the line is not straight: ${l.at} (${l.width} wide) and ${lines[0].at} (${lines[0].width} wide)`);
          if (l.width > 5 * dpr || l.top < 8) wrong.push(`${at}: no line there (${l.width} px, contrast ${l.top})`);
        }
        got.forEach((g, i) => {
          sizes.add(`${size} ${dpr} ${g.dot.width}`);
          if (lines.length && Math.abs(g.dot.at - lines[0].at) > 0.2) wrong.push(`${at}: a ${rows[i].state} row's ${g.dot.width} px dot stands ${(g.dot.at - lines[0].at).toFixed(2)} px beside the ${lines[0].width} px line`);
          if (Math.abs(g.down.at - rows[i].middle) > Math.max(1, dpr)) wrong.push(`${at}: a ${rows[i].state} row's dot is ${(g.down.at - rows[i].middle).toFixed(2)} px off its row's middle`);
        });
        // (a width a row's own text decides, its duration's, can put that row's line a pixel beside the others';
        // on a phone the line comes first in the row)
        const cols = await page.evaluate((within) => [...new Set([...document.querySelectorAll(`${within} .tl-item`)].filter((r) => r.offsetWidth).map((r) => getComputedStyle(r).gridTemplateColumns))], within);
        if (viewport.width > 800) assert.equal(cols.length, 1, `${at}: every row has the same columns: ${cols.join(' | ')}`);
        const heading = await page.evaluate(() => [...document.querySelectorAll('.car-marker-heading')].filter((h) => h.parentElement.offsetWidth).map((h) => {
          const a = h.getBoundingClientRect(), m = h.parentElement.getBoundingClientRect();
          return [a.left + a.width / 2 - m.left - m.width / 2, a.top + a.height / 2 - m.top - m.height / 2];
        }));
        for (const [x, y] of heading) assert.ok(Math.abs(x) < 0.1 && Math.abs(y) < 0.1, `${at}: the heading arrow is ${x.toFixed(2)}, ${y.toFixed(2)} px off its marker's middle`);
        await page.unrouteAll({ behavior: 'wait' }); // (a handler still reading an answer fails when its context goes)
        await context.close();
      }
    }));
    assert.equal(wrong.length, 0, `${wrong.length} wrong:\n${wrong.slice(0, 40).join('\n')}`);
    assert.ok([...sizes].filter((s) => s.startsWith('100 1 ')).length >= 2, `both dot sizes were seen: ${[...sizes]}`);
  });
});
