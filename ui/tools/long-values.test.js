// No page is wider than its window when the names and figures on it are long, in Chromium on the dev API server: every
// answer of the server gets long car, place, charger, address, software and tariff names (one with a word of 40
// letters), costs in rupiah (millions), a high odometer, long durations and grid energy known for only a part of the
// charges (Battery's longest value). Every page, on a phone, at 1024, 1440 and 2560 px, and at an Interface size of 110
// and 125 %. In a list of names and values, every value ends inside its list, and a number stays beside its unit.
// The other width tests use the dev server's own short names, and its charges' own grid energy: a value that is long only
// for some cars (a note after a figure) is not drawn there.
// Run: node --test ui/tools/long-values.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');
const { pathToFileURL } = require('url');

const UI_DIR = path.dirname(__dirname);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

const PHONE = { viewport: { width: 390, height: 844 }, deviceScaleFactor: 3, isMobile: true, hasTouch: true };
const VIEWS = [
  ['phone', PHONE, 100], ['phone at 125 %', PHONE, 125],
  ['1024 px at 110 %', { viewport: { width: 1024, height: 768 } }, 110],
  ['1440 px', { viewport: { width: 1440, height: 900 } }, 100], ['1440 px at 125 %', { viewport: { width: 1440, height: 900 } }, 125],
  ['2560 px', { viewport: { width: 2560, height: 1300 } }, 100],
];

const WORD = 'Donaudampfschifffahrtselektrizitaetenwerk'; // (a real word nobody can break)
const CAR = `The made-up family's long-distance touring car ${WORD}`;
const PLACE = `Made-up charging park at the ${WORD}, upper deck, bays 12 to 48`;
const ADDRESS = `12345 Made-Up Martin Luther King Junior Boulevard North-West, ${WORD}`;
const TARIFF = 'Weekday evenings outside the school holidays';
const DAY = 86400000;

/** The answer with long values in the places people, cars and tariffs fill in; ids, states and times stay. */
function lengthen(v, key = '') {
  if (Array.isArray(v)) { v.forEach((x) => lengthen(x, key)); return v; }
  if (!v || typeof v !== 'object') return v;
  if (typeof v.name === 'string') {
    if (/^c\d+$/.test(v.id)) v.name = CAR;
    else if (/^p\d+$/.test(v.id)) v.name = PLACE;
    else if ('per_kwh' in v && 'days' in v) v.name = TARIFF;
  }
  if ('short' in v && 'locality' in v) Object.assign(v, { short: ADDRESS, locality: `Upper ${WORD}` });
  if (typeof v.currency === 'string') {
    for (const k of ['amount', 'value', 'per_kwh', 'per_minute', 'session_fee']) if (typeof v[k] === 'number') v[k] *= 16000;
    v.currency = 'IDR';
  }
  if (typeof v.version === 'string' && /^20\d\d\.\d/.test(v.version)) v.version = '2026.44.30.15';
  if (typeof v.odometer_km === 'number') v.odometer_km = 1234567.8;
  if (key === 'odometer_km') for (const k of ['v', 'value']) if (typeof v[k] === 'number') v[k] = 1234567.8;
  if (typeof v.avg_duration_ms === 'number') v.avg_duration_ms = 12 * DAY + 82500000;
  if (typeof v.grid_coverage_pct === 'number') v.grid_coverage_pct = 43.2;
  for (const [k, x] of Object.entries(v)) if (x && typeof x === 'object') lengthen(x, k);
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

/** Every page with an account, with the car c1, one of its drives and one of its charges, and a place's own page. */
async function addresses(request, origin) {
  const { ROUTES } = await import(pathToFileURL(path.join(UI_DIR, 'shared', 'state.js')).href);
  const idOf = async (kind) => {
    const answer = await (await request.get(`${origin}/api/v1/cars/c1/${kind}?limit=25`)).json();
    return Object.values(answer).find(Array.isArray).find((x) => !x.flags?.in_progress && x.end_ms != null).id;
  };
  const ids = { car: 'c1', drive: await idOf('drives'), charge: await idOf('charges') };
  const all = ROUTES.filter((r) => !['sign-in', 'setup'].includes(r.page)).map((r) => r.pattern.replace(/:(\w+)/g, (_, k) => encodeURIComponent(ids[k])));
  return [...all, '/places?place=p1'];
}

/** What is wider than it may be on the page as it is drawn now. In the browser. */
function measure() {
  const root = document.documentElement, bad = [];
  const text = (e) => `"${e.textContent.replace(/\s+/g, ' ').trim().slice(0, 60)}"`;
  if (root.scrollWidth > root.clientWidth) {
    bad.push(`the page is ${root.scrollWidth - root.clientWidth} px wider than the window`);
    // (what makes it so: the innermost parts that end past the edge, outside a box that scrolls or cuts)
    const out = [...document.querySelectorAll('main *')].filter((e) => {
      if (e.getBoundingClientRect().right <= root.clientWidth + 1 || !e.getClientRects().length) return false;
      for (let p = e.parentElement; p && p.localName !== 'main'; p = p.parentElement) if (getComputedStyle(p).overflowX !== 'visible') return false;
      return true;
    });
    for (const e of out.filter((x) => !out.some((y) => y !== x && x.contains(y))).slice(0, 4)) bad.push(`  ${e.localName}.${String(e.className?.baseVal ?? e.className).trim().split(/\s+/).join('.')} ${text(e)}`);
  }
  for (const dd of document.querySelectorAll('main .kv:not(.sr-only) dd')) {
    if (!dd.getClientRects().length || dd.closest('.sr-only')) continue;
    // (its words as they are drawn, not its scrollWidth: that counts the larger press area of a small link too)
    const list = dd.closest('.kv').getBoundingClientRect(), rects = [dd.getBoundingClientRect()];
    const words = document.createTreeWalker(dd, NodeFilter.SHOW_TEXT), r = document.createRange();
    while (words.nextNode()) {
      let cut = false; // (what a box cuts or scrolls does not stick out)
      for (let p = words.currentNode.parentElement; p && !cut; p = p === dd ? null : p.parentElement) cut = getComputedStyle(p).overflowX !== 'visible';
      r.selectNodeContents(words.currentNode);
      if (!cut) rects.push(...r.getClientRects());
    }
    if (rects.some((b) => b.width > 0 && (b.right > list.right + 1 || b.left < list.left - 1))) bad.push(`the value ${text(dd)} ends past its list`);
  }
  return [...new Set(bad)];
}

for (const [name, view, size] of VIEWS) {
  test(`${name}: with long names and figures no page is wider than its window`, { skip: !playwright && 'Playwright is not installed', timeout: 600000 }, async () => {
    const server = await devServer();
    const browser = await playwright.chromium.launch({ ignoreDefaultArgs: ['--hide-scrollbars'] });
    try {
      const context = await browser.newContext({ ...view, locale: 'en-US', serviceWorkers: 'block' });
      await context.route(/^https?:\/\/(?!127\.0\.0\.1)/, (r) => r.abort()); // nothing leaves the machine
      const saved = await context.request.patch(`${server.origin}/api/v1/me/preferences`, { headers: { 'X-Sentry-Mate': '1' }, data: { interface_size: size, follow_screen: false } });
      assert.equal(saved.status(), 200);
      const pages = await addresses(context.request, server.origin);
      await context.route((u) => u.pathname.startsWith('/api/v1/'), async (route) => {
        if (new URL(route.request().url()).pathname === '/api/v1/events') { await route.abort(); return; } // (it would bring the short names back)
        if (route.request().method() !== 'GET') { await route.continue(); return; }
        const headers = { ...route.request().headers() };
        delete headers['if-none-match']; delete headers['if-modified-since'];
        try {
          const response = await route.fetch({ headers });
          if (!/json/.test(response.headers()['content-type'] || '')) { await route.fulfill({ response }); return; }
          await route.fulfill({ response, json: lengthen(await response.json()) });
        } catch { await route.abort().catch(() => {}); } // (the page was left meanwhile)
      });
      const page = await context.newPage();
      const bad = [];
      for (const at of pages) {
        await page.goto(server.origin + at);
        await page.waitForFunction(() => document.documentElement.dataset.ready, null, { timeout: 30000 });
        await page.evaluate(() => document.fonts.ready.then(() => null));
        await page.waitForTimeout(400); // late parts, and the page set on whole pixels
        for (const b of await page.evaluate(measure)) bad.push(`${at}: ${b}`);
        if (at !== '/cars/c1/battery') continue;
        // Battery's longest value: all of it is there, on lines of its own, its number beside its unit
        const grid = await page.locator('.life-col .kv-row', { hasText: 'Energy from the grid' }).locator('dd').evaluate((dd) => {
          const words = document.createTreeWalker(dd, NodeFilter.SHOW_TEXT), first = words.nextNode(), r = document.createRange();
          r.selectNodeContents(first);
          return { text: dd.textContent, lines: new Set([...r.getClientRects()].map((b) => Math.round(b.top))).size };
        });
        assert.match(grid.text, /kWh.*known for 43/, grid.text);
        assert.equal(grid.lines, 1, 'the energy and its unit on one line');
      }
      assert.deepEqual(bad, [], bad.join('\n'));
      await context.close();
    } finally {
      await browser.close();
      await server.stop();
    }
  });
}
