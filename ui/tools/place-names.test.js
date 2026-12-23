// Long place names and addresses in the lists: Drives (its table and "Most frequent destinations"), Logbook, Trip,
// Charges and Places, and the GPS layout line of Data health, in Chromium on the dev API server at 375 and 1440 px. A name takes up
// to two lines (all of it on a phone's cards), one that is still cut has the whole in a title, no page is wider than its
// window, and the logbook's rows stay of one height (its list is drawn a window at a time). Made-up names.
// Run: node --test ui/tools/place-names.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

const PLACE = 'Made-up charging park at the long quay of the old harbour, upper deck, bays 12 to 48, beside the lighthouse and the ferry stop';
const ADDRESS = '12345 Made-Up Imaginary Orchard Boulevard North-West, Upper Sampletown on the Example River, Province of Nowhere';
const LAYOUT = 'lat 0|28@1- (1e-6,0); lon 28|28@1- (1e-6,16.777216)';

/** The answer with a long name for every place and address; ids and figures stay. */
function lengthen(v) {
  if (Array.isArray(v)) { v.forEach(lengthen); return v; }
  if (!v || typeof v !== 'object') return v;
  if (typeof v.name === 'string' && /^p\d+$/.test(v.id)) v.name = PLACE;
  if ('short' in v && 'locality' in v) v.short = ADDRESS;
  if (typeof v.label === 'string' && ('count' in v || 'sessions' in v)) v.label = v.place ? PLACE : ADDRESS;
  for (const k of ['start', 'end']) {
    if (typeof v[`${k}_place`] === 'string') v[`${k}_place`] = PLACE;
    if (typeof v[`${k}_address`] === 'string') v[`${k}_address`] = ADDRESS;
  }
  Object.values(v).forEach(lengthen);
  return v;
}

function devServer() {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'), '--port', '0', '--freeze-clock'],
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

/** What is wrong with the names on the page as it is drawn. In the browser. */
function look([place, address]) {
  const root = document.documentElement, phone = !!root.dataset.phone, bad = [];
  if (root.scrollWidth > root.clientWidth) bad.push(`the page is ${root.scrollWidth - root.clientWidth} px wider than its window`);
  const say = (e) => `${e.parentElement.className || e.parentElement.localName}: "${e.textContent.trim().slice(0, 40)}"`;
  const names = [...document.querySelectorAll('main .two-lines')].filter((e) => e.getClientRects().length);
  for (const e of names) {
    const cs = getComputedStyle(e), fixed = !!e.closest('.vl-table');
    if (e.scrollWidth > e.clientWidth + 1) bad.push(`${say(e)} is cut at its right edge`);
    const cut = e.scrollHeight > e.clientHeight + 2;
    if (cut && phone && !fixed) bad.push(`${say(e)} is cut on a phone, where there is room`);
    if (cut) {
      const title = e.closest('[title]')?.title || '';
      if (!title.includes(place) && !title.includes(address)) bad.push(`${say(e)} is cut and no title has all of it`);
    }
    if ((!phone || fixed) && e.clientHeight > 2 * parseFloat(cs.lineHeight) + 2) bad.push(`${say(e)} takes more than two lines`);
  }
  return { bad: [...new Set(bad)], names: names.length };
}

const PAGES = [
  ['drives', '/cars/c1/drives?preset=30d', ['.drives-table .route.two-lines', '.pattern-lists .hbar-label .two-lines']],
  ['logbook', '/cars/c1/logbook?preset=30d', ['.lb-table .lb-where .two-lines']],
  ['trip', '/cars/c1/trip?preset=7d', ['.trip-table .col-place .two-lines']],
  ['charges', '/cars/c1/charges?preset=30d', ['.charges-table .col-place .two-lines', '.places-table .two-lines']],
  ['places', '/places', ['.pl-saved .pl-name .two-lines', '.pl-saved .sub .two-lines']],
];

for (const [name, view] of [['375 px', { viewport: { width: 375, height: 812 }, isMobile: true, hasTouch: true }], ['1440 px', { viewport: { width: 1440, height: 900 } }]]) {
  test(`${name}: long place names wrap, and the GPS layout line stays in the page`, { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
    const server = await devServer();
    const browser = await playwright.chromium.launch();
    try {
      const context = await browser.newContext({ ...view, locale: 'en-US', serviceWorkers: 'block' });
      await context.route(/^https?:\/\/(?!127\.0\.0\.1)/, (r) => r.abort()); // nothing leaves the machine
      await context.route((u) => u.pathname.startsWith('/api/v1/'), async (route) => {
        const at = new URL(route.request().url()).pathname;
        if (at === '/api/v1/events') { await route.abort(); return; } // (it would bring the short names back)
        if (route.request().method() !== 'GET') { await route.continue(); return; }
        const headers = { ...route.request().headers() };
        delete headers['if-none-match']; delete headers['if-modified-since'];
        try {
          const response = await route.fetch({ headers });
          if (!/json/.test(response.headers()['content-type'] || '')) { await route.fulfill({ response }); return; }
          const json = lengthen(await response.json());
          if (at === '/api/v1/cars/c1/gps-layout') Object.assign(json, { layout: LAYOUT, set_ms: Date.UTC(2026, 9, 5, 8, 15) });
          await route.fulfill({ response, json });
        } catch { await route.abort().catch(() => {}); } // (the page was left meanwhile)
      });
      const page = await context.newPage(), bad = [];
      const open = async (id, at) => {
        await page.goto(server.origin + at);
        await page.waitForFunction((want) => document.documentElement.dataset.ready === want, id, { timeout: 30000 });
        await page.evaluate(() => document.fonts.ready.then(() => null));
      };
      for (const [id, at, lists] of PAGES) {
        await open(id, at);
        for (const list of lists) {
          await page.locator(list).first().waitFor({ state: 'attached', timeout: 20000 });
          await page.locator(list).first().scrollIntoViewIfNeeded();
        }
        await page.waitForTimeout(400); // late parts, and the page set on whole pixels
        const seen = await page.evaluate(look, [PLACE, ADDRESS]);
        assert.ok(seen.names > 0, id);
        for (const b of seen.bad) bad.push(`${id}: ${b}`);
        if (id !== 'logbook') continue;
        const heights = await page.locator('.lb-table tbody tr[data-vl-row]:not(.tbl-skel)').evaluateAll((l) => l.map((r) => Math.round(r.getBoundingClientRect().height)));
        assert.ok(heights.length > 1);
        assert.equal(new Set(heights).size, 1, `the logbook's rows are of one height: ${heights.join(' ')}`);
      }
      await open('health', '/cars/c1/health');
      const line = page.locator('#gps-layout .gl-text');
      await line.filter({ hasText: 'custom' }).waitFor({ timeout: 20000 });
      const gps = await line.evaluate((e) => ({ text: e.textContent, over: e.scrollWidth - e.clientWidth, right: e.getBoundingClientRect().right, wide: document.documentElement.clientWidth, page: document.documentElement.scrollWidth }));
      assert.ok(gps.text.includes(LAYOUT), gps.text);
      assert.ok(gps.over <= 1 && gps.right <= gps.wide && gps.page <= gps.wide, `the GPS layout line ends in the page: ${JSON.stringify(gps)}`);
      assert.deepEqual(bad, [], bad.join('\n'));
      await context.close();
    } finally {
      await browser.close();
      await server.stop();
    }
  });
}
