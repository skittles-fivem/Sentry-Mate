// What the stream's `rows` events cost and bring, in Chromium on the dev API server with a made-up event stream that
// sends only what a test tells it to:
// - every log sends one, whether anything started or ended or not: the Overview reads today's rows for it and leaves its
//   charts alone, and the Timeline is not built again; a charge that began shows within seconds, and so does a price;
// - a tab hidden for 2 minutes closes its stream and asks for nothing, and what was added meanwhile is on the page once
//   it is looked at again.
// Run: node --test ui/tools/rows-redraw.test.js. Skipped when Playwright is not installed.
'use strict';

const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');
const { serverTime } = require('./page-clock');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const OPTS = { skip: !playwright && 'Playwright is not installed', timeout: 120000 };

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

let browser = null, server = null;
before(async () => {
  if (!playwright) return;
  browser = await playwright.chromium.launch();
  server = await devServer();
});
after(async () => {
  await browser?.close();
  await server?.stop();
});

// Before the page's own scripts: a stream that opens at once and sends what window.__send is given (which answers how
// many streams are open), and the 2 minutes until a hidden tab lets go of it are cut to a moment.
function fakeStream() {
  const real = window.setTimeout;
  window.setTimeout = (f, ms, ...a) => real(f, ms === 120000 ? 300 : ms, ...a);
  const open = new Set();
  window.EventSource = class extends EventTarget {
    constructor(url) {
      super();
      this.url = String(url);
      this.readyState = 0;
      real(() => {
        if (this.readyState === 2) return;
        this.readyState = 1;
        open.add(this);
        this.dispatchEvent(new Event('open'));
        this.dispatchEvent(new MessageEvent('nows', { data: '{"complete":false}' }));
      }, 0);
    }
    close() { this.readyState = 2; open.delete(this); }
  };
  window.__send = (type, data) => {
    for (const es of open) es.dispatchEvent(new MessageEvent(type, { data: JSON.stringify(data) }));
    return open.size;
  };
  window.__hide = (on) => {
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => on });
    Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => (on ? 'hidden' : 'visible') });
    document.dispatchEvent(new Event('visibilitychange'));
  };
}

// Before the page's own scripts: window.__later(ms) moves the page's own clock on, so a try "a minute later" is due now.
function laterClock() {
  const real = performance.now.bind(performance);
  let on = 0;
  performance.now = () => real() + on;
  window.__later = (ms) => { on += ms; };
}

/** GETs of `pathname` that fail while on() says so. */
const failing = (page, pathname, on) => page.route((u) => u.pathname === pathname, async (route) => {
  if (!on()) { await route.fallback(); return; }
  await route.fulfill({ status: 500, contentType: 'application/json', body: JSON.stringify({ error: { code: 'server_error', message: 'The made-up server could not read this.' } }) });
});

/** A page of its own on the made-up stream; body(page, asked) runs on it. asked: the paths of the API's reads (the
 * battery chart's own one is 'charts'). */
async function withPage(body) {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: 'en-US', serviceWorkers: 'block' });
  await context.addInitScript(fakeStream);
  await context.addInitScript(laterClock);
  const page = await context.newPage();
  const errors = [], asked = [];
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('request', (r) => { const u = new URL(r.url()); if (u.pathname.startsWith('/api/v1/')) asked.push(u.searchParams.get('fields')?.startsWith('soc_pct,') ? 'charts' : u.pathname.slice(8)); });
  try {
    await body(page, asked);
    assert.deepEqual(errors, []);
  } finally { await context.close(); }
}

/** GETs of `pathname` (and of a query `q` asks for) with `change(body)` made in the answer. */
async function answer(page, pathname, change, q = () => true) {
  await page.route((u) => u.pathname === pathname && q(u.searchParams), async (route) => {
    const { 'if-none-match': _, ...headers } = route.request().headers(); // (whole each time, never a 304)
    const res = await route.fetch({ headers });
    const body = await res.json();
    change(body);
    const { etag: __, ...out } = res.headers();
    await route.fulfill({ status: 200, headers: out, json: body }).catch(() => {}); // (the page may have left it)
  });
}

const send = (page, type, data) => page.evaluate(([t, d]) => window.__send(t, d), [type, data]);
const ready = (page, id) => page.waitForFunction((p) => document.documentElement.dataset.ready === p, id, { timeout: 30000 });
const count = (asked, p) => asked.filter((x) => x === p).length;
// what the server says after a log, whatever it held: the four kinds, from long before it (these times reach every
// period, whatever the dev server's clock says)
const LOG = { car: 'c1', kinds: ['drives', 'charges', 'states', 'visits'], from_ms: Date.UTC(2020, 0, 1), to_ms: Date.UTC(2090, 0, 1) };
const PRICE = { ...LOG, kinds: ['charges'] };
// a charge that has just begun, as a row of today
const begun = (body) => {
  const start = Math.max(Date.UTC(2026, 0, 1), ...body.items.map((r) => r.end_ms ?? r.start_ms)) + 1000;
  body.items.unshift({ id: `charge:${start}`, kind: 'charge', start_ms: start, end_ms: null, start: { label: 'Made-up Garage' }, end: null, ref: null, flags: { in_progress: true }, sources: ['smo'], source_label: 'SMO' });
};
// (today's list is on screen beside a wide map only, and drawn at any width)
const garage = (page) => page.locator('.today-tl-list', { hasText: 'Made-up Garage' });

test('the Overview: logs alone leave the charts, a charge that began and a price draw them at once', OPTS, () => withPage(async (page, asked) => {
  let charging = false;
  await answer(page, '/api/v1/cars/c1/timeline', (b) => { if (charging) begun(b); });
  await page.goto(`${server.origin}/cars/c1`);
  await ready(page, 'car');
  await page.waitForTimeout(1500);
  const charts = () => count(asked, 'charts'), today = () => count(asked, 'cars/c1/timeline');
  const until = async (f, what) => { for (const end = Date.now() + 15_000; Date.now() < end;) { if (f()) return; await page.waitForTimeout(100); } assert.fail(what); };

  asked.length = 0;
  for (let i = 0; i < 10; i++) { assert.equal(await send(page, 'rows', LOG), 1, 'the one stream'); await page.waitForTimeout(500); }
  await page.waitForTimeout(3000);
  assert.ok(today() >= 1, 'today\'s rows are read');
  assert.equal(charts(), 0, 'the charts are not');

  charging = true;
  asked.length = 0;
  await send(page, 'rows', LOG);
  await garage(page).waitFor({ state: 'attached', timeout: 15_000 });
  await until(() => charts() === 1, 'the charts are drawn for it');
  await page.waitForTimeout(3000);
  assert.equal(charts(), 1, 'once');

  asked.length = 0;
  // (among the logs of a busy moment)
  for (const d of [LOG, PRICE, LOG]) await send(page, 'rows', d);
  await until(() => charts() === 1, 'a price changes the period\'s figures');
}));

test('the Overview: a failed read of today\'s rows leaves them on screen, and is made again by itself', OPTS, () => withPage(async (page) => {
  let fail = false, more = false;
  await answer(page, '/api/v1/cars/c1/timeline', (b) => {
    begun(b);
    if (more) { begun(b); b.items[0].start.label = 'Made-up Lane'; }
  });
  await failing(page, '/api/v1/cars/c1/timeline', () => fail);
  await page.goto(`${server.origin}/cars/c1`);
  await ready(page, 'car');
  await garage(page).waitFor({ state: 'attached' });
  fail = true; more = true;
  const read = page.waitForResponse((r) => r.url().includes('/cars/c1/timeline') && r.status() === 500, { timeout: 15_000 });
  await send(page, 'rows', LOG);
  await read;
  await page.waitForTimeout(1500);
  assert.equal(await garage(page).count(), 1, 'the rows stay');
  // no other event comes: the page asks again by itself
  fail = false;
  await page.evaluate(() => window.__later(61_000));
  await page.locator('.today-tl-list', { hasText: 'Made-up Lane' }).waitFor({ state: 'attached', timeout: 15_000 });
}));

test('the Overview: the charts of a charge that began are drawn again when the drawing failed', OPTS, () => withPage(async (page, asked) => {
  let fail = false, charging = false;
  await answer(page, '/api/v1/cars/c1/timeline', (b) => { if (charging) begun(b); });
  await failing(page, '/api/v1/cars/c1/series', () => fail);
  await page.goto(`${server.origin}/cars/c1`);
  await ready(page, 'car');
  await page.waitForTimeout(1500);
  await page.evaluate(() => { window.__charts = document.querySelector('.car-window .chart--batt'); });
  fail = true; charging = true;
  const read = page.waitForResponse((r) => r.url().includes('/cars/c1/series') && r.status() === 500, { timeout: 15_000 });
  await send(page, 'rows', LOG);
  await read;
  await page.waitForTimeout(1500);
  assert.ok(await page.evaluate(() => window.__charts.isConnected), 'the charts from before stay');
  fail = false;
  asked.length = 0;
  await page.evaluate(() => window.__later(61_000));
  await page.waitForFunction(() => !window.__charts.isConnected && !!document.querySelector('.car-window .chart--batt'), null, { timeout: 15_000 });
  assert.equal(count(asked, 'charts'), 1, 'one try was enough');
}));

test('the Overview: a log of an earlier day is drawn within seconds, one that ends now and says nothing new waits', OPTS, () => withPage(async (page, asked) => {
  const now = await serverTime(server.origin), HOUR = 3600e3;
  await page.goto(`${server.origin}/cars/c1?preset=7d`);
  await ready(page, 'car');
  await page.waitForTimeout(1500);
  await page.evaluate(() => window.__later(11_000)); // (at most one such drawing every 10 s)
  const charts = () => count(asked, 'charts');
  asked.length = 0;
  await send(page, 'rows', { ...LOG, from_ms: now - 20 * HOUR, to_ms: now });
  await page.waitForTimeout(5000);
  assert.equal(charts(), 0, 'today\'s rows say that nothing started or ended');
  await send(page, 'rows', { ...LOG, from_ms: now - 60 * HOUR, to_ms: now - 50 * HOUR });
  for (const end = Date.now() + 15_000; Date.now() < end && !charts();) await page.waitForTimeout(100);
  assert.equal(charts(), 1, 'a late drive is in no row of today');
}));

test('the Overview: a part that cannot be drawn leaves the others as they come, and is drawn with the next change', OPTS, () => withPage(async (page) => {
  await page.goto(`${server.origin}/cars/c1`);
  await ready(page, 'car');
  const pair = (value) => ({ value, at_ms: Date.now(), sources: [{ kind: 'smo', label: 'SMO' }] });
  const now = (d) => send(page, 'now', { car: 'c1', now: d });
  // the map's card can't be drawn (it comes before the live panels)
  await page.evaluate(() => {
    Object.defineProperty(document.querySelector('.place-card'), 'childNodes', { configurable: true, get() { throw new Error('made up: this card cannot be drawn'); } });
  });
  await now({ state: 'parked', driving: false, location: { place: { id: 'p8', name: 'Made-up Yard' } }, lv_v: pair(15.9) });
  const status = page.locator('.now-row .kv', { hasText: '12 V battery' });
  await status.filter({ hasText: /15\.9/ }).waitFor({ state: 'attached', timeout: 10_000 });
  await page.evaluate(() => { delete document.querySelector('.place-card').childNodes; });
  // (a change of another part: the one that was left out is drawn with it)
  await now({ lv_v: pair(15.8) });
  await page.locator('.place-card', { hasText: 'Made-up Yard' }).waitFor({ state: 'attached', timeout: 10_000 });
}));

test('the Overview says since when a car stands where it is, not since when it sleeps, and nothing when that is not known', OPTS, () => withPage(async (page) => {
  await page.goto(`${server.origin}/cars/c1`);
  await ready(page, 'car');
  const at = await serverTime(server.origin), HOUR = 3600e3;
  const now = (d) => send(page, 'now', { car: 'c1', now: { state: 'asleep', driving: false, drive: null, since_ms: at - HOUR, ...d } });
  const rows = () => page.locator('.place-card-rows').innerText();
  await now({ here_since_ms: at - 9 * HOUR });
  await page.waitForFunction(() => /Here since/.test(document.querySelector('.place-card-rows')?.innerText || ''), null, { timeout: 10_000 });
  const nine = await rows();
  await now({ here_since_ms: at - 5 * HOUR });
  await page.waitForFunction((was) => document.querySelector('.place-card-rows').innerText !== was, nine, { timeout: 10_000 });
  await now({ here_since_ms: null });
  await page.waitForFunction(() => !/Here since/.test(document.querySelector('.place-card-rows').innerText), null, { timeout: 10_000 });
}));

test('the Timeline: logs alone do not build it again at once, a change of the car\'s state or a price does', OPTS, () => withPage(async (page) => {
  await page.goto(`${server.origin}/cars/c1/timeline`);
  await ready(page, 'timeline');
  const mark = () => page.evaluate(() => { window.__old = document.querySelector('.tl-list'); });
  const rebuilt = () => page.waitForFunction(() => !window.__old.isConnected, null, { timeout: 20_000 });
  await send(page, 'now', { car: 'c1', now: { state: 'parked' } });
  await mark();
  await send(page, 'rows', PRICE);
  await rebuilt();
  await ready(page, 'timeline');

  await page.waitForTimeout(1000);
  await mark();
  for (let i = 0; i < 8; i++) { await send(page, 'rows', LOG); await page.waitForTimeout(500); }
  assert.ok(await page.evaluate(() => window.__old.isConnected), 'the page stays');
  // the state goes with the log that says so: what waits is brought forward
  await send(page, 'now', { car: 'c1', now: { state: 'updating' } });
  await rebuilt();
}));

for (const [url, id, add] of [
  ['/cars/c1', 'car', async (page, on) => {
    await answer(page, '/api/v1/cars/c1/timeline', (b) => { if (on()) begun(b); });
    return garage(page);
  }],
  ['/cars/c1/charges', 'charges', async (page, on) => {
    await answer(page, '/api/v1/cars/c1/charges', (b) => { if (on() && b.items.length) b.items.unshift({ ...b.items[0], id: 'made-up-new-charge' }); },
      (q) => q.get('limit') === '25' && !q.has('flags') && !q.has('after'));
    return page.locator('a[href*="made-up-new-charge"]').first();
  }],
]) {
  test(`${url}: hidden, it asks for nothing; looked at again, a charge added meanwhile is there`, OPTS, () => withPage(async (page, asked) => {
    let added = false;
    const row = await add(page, () => added);
    await page.goto(`${server.origin}${url}`);
    await ready(page, id);
    assert.equal(await send(page, 'now', { car: 'c1', now: { stale: false } }), 1, 'the one stream');
    await page.waitForTimeout(1500);
    await page.evaluate(() => window.__hide(true));
    await page.waitForFunction(() => window.__send('ping', {}) === 0, null, { timeout: 10_000 });
    await page.waitForTimeout(500);
    added = true;
    asked.length = 0;
    await page.waitForTimeout(6000);
    assert.deepEqual(asked, [], 'nothing is asked for');
    assert.equal(await row.count(), 0);
    await page.evaluate(() => window.__hide(false));
    await row.waitFor({ state: 'attached', timeout: 15_000 });
    assert.equal(await page.evaluate(() => window.__send('ping', {})), 1, 'one stream again');
    assert.equal(await page.evaluate(() => document.documentElement.dataset.ready), id, 'the page itself did not load again');
  }));
}

test('All cars: hidden, it asks for nothing; looked at again, it is read at once', OPTS, () => withPage(async (page, asked) => {
  let renamed = false;
  await answer(page, '/api/v1/cars', (b) => { if (renamed && b.items?.length) b.items[0] = { ...b.items[0], name: 'Made-up new name' }; });
  await page.goto(`${server.origin}/`);
  await ready(page, 'fleet');
  await page.waitForTimeout(1500);
  await page.evaluate(() => window.__hide(true));
  await page.waitForFunction(() => window.__send('ping', {}) === 0, null, { timeout: 10_000 });
  await page.waitForTimeout(500);
  renamed = true;
  asked.length = 0;
  await page.waitForTimeout(3000);
  assert.deepEqual(asked, [], 'nothing is asked for');
  await page.evaluate(() => window.__hide(false));
  // (the made-up stream sends no `now` of any car: the return alone does it)
  await page.locator('#view .car-name', { hasText: 'Made-up new name' }).first().waitFor({ timeout: 8000 });
}));
