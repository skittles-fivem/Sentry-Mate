// The time axis of the charts (core/chart.js timeAxis) in Chromium on the dev API server: over 2 days with grid lines
// less than a day apart every label has its time too, so no two lines say the same; lines a day or more apart have dates.
// uPlot itself picks the lines, at a wide and a narrow size. A chart of another zone than the browser's has its lines at
// that zone's midnights, room for the last label, and a y axis whose lines never read the same. The activity strip says
// that time no segment covers is unknown, up to now.
// Run: node --test ui/tools/time-axis.test.js. Skipped when Playwright is not installed.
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

test('a value axis writes the decimals its own step needs, and no fewer than its chart asks for', async () => {
  const { stepDigits } = await import(pathToFileURL(path.join(UI_DIR, 'packs', 'instrument', 'web', 'pages', 'axis-digits.js')).href);
  assert.deepEqual([100, 5, 2.5, 0.5, 0.25, 0.125, 0.1].map((s) => stepDigits(s)), [0, 0, 1, 1, 2, 3, 1]);
  assert.deepEqual([stepDigits(5, 1), stepDigits(0.25, 1), stepDigits(undefined), stepDigits(1 / 3)], [1, 2, 0, 3]);
});

test('no two grid lines of a time chart have the same label', { skip: !playwright && 'Playwright is not installed', timeout: 120000 }, async () => {
  const server = await devServer();
  const browser = await playwright.chromium.launch();
  try {
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: 'en-US', timezoneId: 'America/Los_Angeles' });
    const page = await context.newPage();
    await page.goto(`${server.origin}/help`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'help', null, { timeout: 30000 });
    // the labels uPlot asked for and drew, per length (days) and width (px)
    const drawn = await page.evaluate(async (sizes) => {
      const { loadUPlot, timeAxis } = await import('/core/chart.js');
      const uPlot = await loadUPlot();
      const out = [];
      for (const [days, width] of sizes) {
        const from = Date.UTC(2026, 11, 3, 8) / 1000, to = from + days * 86400;
        const axis = timeAxis('America/Los_Angeles', { spanMs: days * 86400000 });
        const got = {};
        const values = (...a) => { got.labels = axis.values(...a); got.step = a[4]; return got.labels; };
        const box = document.createElement('div');
        document.body.append(box);
        const u = new uPlot({ width, height: 200, series: [{}, {}], axes: [{ ...axis, values }, { show: false }] }, [[from, to], [1, 2]], box);
        await new Promise((r) => { setTimeout(r, 0); }); // (uPlot draws in a microtask)
        u.destroy();
        box.remove();
        out.push({ days, width, ...got });
      }
      return out;
    }, [[3, 1200], [3, 500], [5, 1200], [30, 1200], [7, 300], [30, 300], [90, 300], [900, 300]]); // (300 px: a phone)
    for (const { days, width, labels, step } of drawn) {
      const what = `${days} days on ${width} px, a line every ${step} s: ${labels}`;
      assert.ok(labels.length > 1, what);
      assert.equal(new Set(labels).size, labels.length, what);
      for (const l of labels) assert.equal(/\d:\d\d/.test(l), step < 86400, what);
    }
    assert.ok(drawn[0].step < 86400, `3 days on a wide chart keep lines within the day: ${drawn[0].step}`);
    assert.ok(drawn[3].step >= 86400, `a month has none: ${drawn[3].step}`);

    const got = await page.evaluate(async () => {
      const [{ loadUPlot, mountPlot, timeAxis, valueAxis }, { activityStrip }] = await Promise.all([import('/core/chart.js'), import('/core/strip.js')]);
      await loadUPlot();
      const tz = 'Pacific/Auckland', from = Date.UTC(2026, 11, 3, 8) / 1000, to = from + 5 * 86400, lines = [], y = [];
      const box = document.createElement('div');
      Object.assign(box.style, { position: 'fixed', top: '0', left: '0', width: '600px', height: '160px' });
      document.body.append(box);
      const spy = (axis, out) => ({ ...axis, values: (...a) => { out.splice(0, out.length, a[1], axis.values(...a)); return out[1]; } });
      let u = null;
      const plot = mountPlot(box, (width, height) => ({ width, height, legend: { show: false }, padding: [8, 4, 0, 0], series: [{}, {}],
        axes: [spy(timeAxis(tz, { spanMs: (to - from) * 1000 }), lines), spy(valueAxis(), y)] }), [[from, to], [0, 1]], { onCleanup() {}, dropCleanup() {} }, (x) => { u = x; });
      for (let i = 0; i < 200 && (!u || !y.length); i++) await new Promise((r) => { setTimeout(r, 20); });
      const right = box.clientWidth - (u.over.offsetLeft + u.over.offsetWidth);
      plot.destroy();
      box.remove();
      const H = 3600000, at = Date.UTC(2026, 11, 3);
      const strip = activityStrip([{ kind: 'driving', start_ms: at + H, end_ms: at + 2 * H }, { kind: 'asleep', start_ms: at + 2 * H, end_ms: at + 5 * H }], at, at + 24 * H, { tz, now: at + 12 * H });
      return { hours: lines[0].map((t) => new Intl.DateTimeFormat('en-GB', { timeZone: tz, hour: '2-digit', minute: '2-digit' }).format(t * 1000)), y: y[1], right,
        strip: [...strip.querySelectorAll('.tl-seg')].map((e) => [e.dataset.state, e.style.getPropertyValue('--x'), e.style.getPropertyValue('--w')]) };
    });
    assert.deepEqual([...new Set(got.hours)], ['00:00'], 'days begin where the car is');
    assert.equal(new Set(got.y).size, got.y.length, `${got.y}`);
    assert.ok(got.right >= 26, `${got.right} px beside the last line`);
    assert.deepEqual(got.strip, [['unknown', '0.000%', '4.167%'], ['driving', '4.167%', '4.167%'], ['asleep', '8.333%', '12.500%'], ['unknown', '20.833%', '29.167%']]);
  } finally {
    await browser.close();
    await server.stop();
  }
});
