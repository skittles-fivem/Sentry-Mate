// What the live stream says of a car's rows while a page of its past loads, in Chromium on the dev API server with a
// made-up event stream that sends only what a test tells it to (the stream sends a change once):
// - a drive or a charge that ends while its own page loads is shown as finished, not as in progress; the distance and
//   the energy heard meanwhile are on the page; a finished one is not built again (a drive's series and route, which may
//   lack its end, are read once more), and one that failed to load is not read over and over;
// - Travel, Trip, Logbook and Places show the rows that came while they loaded;
// - Travel shows its map before its routes, rows do not cut their read off or take drawn routes away, and rows that keep
//   coming do not build it over and over;
// - Software is ready with its version drawn, also when an update is heard of before its list is in.
// Run: node --test ui/tools/rows-while-loading.test.js. Skipped when Playwright is not installed.
'use strict';

const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const OPTS = { skip: !playwright && 'Playwright is not installed', timeout: 120000 };

function devServer() {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'),
      '--port', '0'], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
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

// Before the page's own scripts: a stream that opens at once and sends what window.__send is given.
function fakeStream() {
  const open = new Set();
  window.EventSource = class extends EventTarget {
    constructor(url) {
      super();
      this.url = String(url);
      this.readyState = 0;
      setTimeout(() => {
        if (this.readyState === 2) return;
        this.readyState = 1;
        open.add(this);
        this.dispatchEvent(new Event('open'));
        this.dispatchEvent(new MessageEvent('nows', { data: '{}' }));
      }, 0);
    }
    close() { this.readyState = 2; open.delete(this); }
  };
  window.__send = (type, data) => {
    for (const es of open) es.dispatchEvent(new MessageEvent(type, { data: JSON.stringify(data) }));
    return open.size;
  };
}

/** A page of its own on the made-up stream; body(page) runs on it, and no script error may happen meanwhile. */
async function withPage(body) {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: 'en-US', serviceWorkers: 'block' });
  await context.addInitScript(fakeStream);
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  try {
    await body(page);
    assert.deepEqual(errors, []);
  } finally { await context.close(); }
}

const send = (page, type, data) => page.evaluate(([t, d]) => window.__send(t, d), [type, data]);
const rows = (kind) => ({ car: 'c1', kinds: [kind], from_ms: null, to_ms: null });
const ready = (page, id) => page.waitForFunction((p) => document.documentElement.dataset.ready === p, id, { timeout: 30000 });
/** The page `id` is ready and its text has (or, with `not`, has no longer) what the pattern says. */
const says = (page, id, pattern, not = false) => page.waitForFunction(([p, re, no]) => document.documentElement.dataset.ready === p
  && new RegExp(re).test(document.querySelector('main').textContent) !== no, [id, pattern, not], { timeout: 30000 });
/** Sends an event to a page on screen; answers whether the page began to build itself again (it does so at once). */
const rebuilds = (page, type, data) => page.evaluate(([t, d]) => { window.__send(t, d); return !!document.querySelector('.view-stage'); }, [type, data]);

/** Something to wait for: { done, settle }. */
function gate() {
  let settle;
  const done = new Promise((r) => { settle = r; });
  return { done, settle };
}

/** GET `pathname` with `change(body)` made as it is asked for (which settles `asked`); the answer goes out once `held`
 * is settled. */
async function answer(page, pathname, change, { asked = gate(), held = null } = {}) {
  await page.route((u) => u.pathname === pathname, async (route) => {
    const { 'if-none-match': _, ...headers } = route.request().headers(); // (whole each time, never a 304)
    const res = await route.fetch({ headers });
    const body = await res.json();
    change(body);
    asked.settle();
    await held?.done;
    const { etag: __, ...out } = res.headers();
    await route.fulfill({ status: 200, headers: out, json: body }).catch(() => {}); // (the page may have left it)
  });
}

/** The car's newest finished drive or charge, for a test to say it is still going. */
async function newest(page, list) {
  const res = await page.request.get(`${server.origin}/api/v1/cars/c1/${list}?limit=50`);
  const row = (await res.json()).items.find((x) => x.end_ms != null && !x.flags.in_progress);
  assert.ok(row, `the made-up car has a finished one in ${list}`);
  return row.id;
}
const asGoing = (b) => { b.flags = { ...b.flags, in_progress: true }; b.end_ms = null; };

// `late`: the read under way when the row closes: the page's first one, or one after it
for (const [id, list, late, words] of [
  ['drive', 'drives', 'series', 'Drive in progress'], ['drive', 'drives', null, 'Drive in progress'],
  ['charge', 'charges', 'curve', 'Charging now'], ['charge', 'charges', null, 'Charging now'],
]) {
  test(`a ${id} that ends while its page reads ${late ? `its ${late}` : 'it'} is shown as finished`, OPTS, () => withPage(async (page) => {
    const row = await newest(page, list);
    const base = `/api/v1/cars/c1/${list}/${row}`;
    const asked = gate(), held = gate();
    let going = true;
    await answer(page, base, (b) => { if (going) asGoing(b); }, late ? {} : { asked, held });
    if (late) await answer(page, late === 'series' ? '/api/v1/cars/c1/series' : `${base}/${late}`, () => {}, { asked, held });
    await page.goto(`${server.origin}/cars/c1/${list}/${row}`);
    await asked.done;
    going = false; // (the answer under way is from before this)
    assert.equal(await send(page, 'rows', rows(list)), 1, 'the one stream');
    held.settle();
    await says(page, id, words, true);
  }));
}

test('a drive under way shows the distance heard while its page loads', OPTS, () => withPage(async (page) => {
  const row = await newest(page, 'drives');
  const asked = gate(), held = gate();
  await answer(page, `/api/v1/cars/c1/drives/${row}`, asGoing);
  await answer(page, '/api/v1/cars/c1/series', () => {}, { asked, held });
  await page.goto(`${server.origin}/cars/c1/drives/${row}`);
  await asked.done;
  assert.equal(await send(page, 'now', { car: 'c1', now: { drive: { drive_id: row, distance_km: 4321 } } }), 1, 'the one stream');
  held.settle();
  await ready(page, 'drive');
  const figures = () => page.locator('.drive-figures').innerText();
  assert.match(await figures(), /4,321|2,68[45]/); // (km or miles)
  // and the live part goes on from there
  await send(page, 'now', { car: 'c1', now: { drive: { drive_id: row, distance_km: 5432 } } });
  assert.match(await figures(), /5,432|3,37[56]/);
}));

for (const [id, list, late] of [['drive', 'drives', 'series'], ['charge', 'charges', 'curve']]) {
  test(`a finished ${id} is not built again by events`, OPTS, () => withPage(async (page) => {
    const row = await newest(page, list);
    const base = `/api/v1/cars/c1/${list}/${row}`;
    const asked = gate(), held = gate(), lateAsked = gate(), lateHeld = gate();
    let reads = 0;
    await answer(page, base, () => { reads++; }, { asked, held });
    await answer(page, late === 'series' ? '/api/v1/cars/c1/series' : `${base}/${late}`, () => {}, { asked: lateAsked, held: lateHeld });
    await page.goto(`${server.origin}/cars/c1/${list}/${row}`);
    await asked.done;
    await send(page, 'rows', rows(list));
    held.settle();
    await lateAsked.done;
    await send(page, 'rows', rows(list));
    lateHeld.settle();
    await ready(page, id);
    assert.equal(await rebuilds(page, 'rows', rows(list)), false);
    assert.equal(reads, 1);
  }));
}

test('a drive stored while its page reads has its series and route read again, and is built once', OPTS, () => withPage(async (page) => {
  const row = await newest(page, 'drives');
  const base = `/api/v1/cars/c1/drives/${row}`;
  const asked = gate(), held = gate();
  let whole = false, series = 0, tracks = 0, drives = 0;
  await answer(page, base, () => { drives++; }, { asked, held });
  // (a note under the charts tells the two answers apart)
  await answer(page, '/api/v1/cars/c1/series', (b) => { series++; const mode = whole ? null : 'on'; b.values.climate = b.t_ms.map(() => mode); });
  await answer(page, `${base}/track`, () => { tracks++; });
  await page.goto(`${server.origin}/cars/c1/drives/${row}`);
  await asked.done;
  const until = Date.now() + 15000;
  while ((series < 1 || tracks < 1) && Date.now() < until) await page.waitForTimeout(50);
  whole = true;
  await send(page, 'rows', rows('drives'));
  held.settle();
  await ready(page, 'drive');
  assert.deepEqual([drives, series, tracks], [1, 2, 2]);
  await says(page, 'drive', 'The line is the fan step');
}));

test('a drive under way whose page failed to load is not read over and over', OPTS, () => withPage(async (page) => {
  const row = await newest(page, 'drives');
  const asked = gate(), held = gate();
  let reads = 0;
  await answer(page, `/api/v1/cars/c1/drives/${row}`, (b) => { reads++; asGoing(b); });
  await page.route((u) => u.pathname === '/api/v1/cars/c1/series', async (route) => {
    asked.settle();
    await held.done;
    await route.fulfill({ status: 500, json: { error: { code: 'server_error', message: 'made up' } } });
  });
  await page.goto(`${server.origin}/cars/c1/drives/${row}`);
  await asked.done;
  await send(page, 'rows', rows('drives'));
  held.settle();
  await page.locator('main [role=alert]').first().waitFor({ timeout: 30000 });
  assert.equal(reads, 1);
  // a change is a reason to try once more; one that fails too leaves the error, and more changes do not hurry the next try
  assert.equal(await rebuilds(page, 'rows', rows('drives')), true);
  const until = Date.now() + 15000;
  while (reads < 2 && Date.now() < until) await page.waitForTimeout(20);
  await page.waitForTimeout(300);
  for (let i = 0; i < 5; i++) await send(page, 'rows', rows('drives'));
  await page.waitForTimeout(300);
  assert.equal(reads, 2);
  assert.equal(await page.locator('main [role=alert]').count(), 1);
}));

test('Software: an update heard of while it loads does not leave it ready without its version, and is on it after', OPTS, () => withPage(async (page) => {
  const asked = gate(), held = gate(), later = gate();
  let reads = 0;
  await page.route((u) => u.pathname === '/api/v1/cars/c1/updates', async (route) => {
    const first = reads++ === 0;
    const { 'if-none-match': _, ...headers } = route.request().headers();
    const res = await route.fetch({ headers });
    const body = await res.json();
    Object.assign(body.summary, { current_version: first ? '2026.1.1' : '2026.1.2', build_changed_since: null });
    if (first) asked.settle();
    await (first ? held : later).done;
    const { etag: __, ...out } = res.headers();
    await route.fulfill({ status: 200, headers: out, json: body }).catch(() => {});
  });
  await page.goto(`${server.origin}/cars/c1/software`);
  await asked.done;
  assert.equal(await send(page, 'rows', rows('updates')), 1, 'the one stream');
  await send(page, 'rows', rows('updates'));
  held.settle();
  await ready(page, 'software');
  // (counted here: where another first answer changed meanwhile, the page is built once more after it is ready)
  assert.equal(reads, 2, 'the two events are one refresh');
  assert.equal(await page.locator('.sw-version-text').innerText(), '2026.1.1', 'the first answer is drawn before the page is ready');
  later.settle();
  await page.waitForFunction(() => document.querySelector('.sw-version-text')?.textContent === '2026.1.2', null, { timeout: 15000 });
}));

// the page, a read of its first load, what that read has before and after the change, and the words for the new one
const spot = (label) => ({ lat: 37.5, lon: -122.1, radius_m: 100, visits: 9, dwell_ms: 3600000, cars: ['c1'], label, address: null, last_visit_ms: null, kind: 'other' });
for (const [id, at, read, put, then, now, words] of [
  ['travel', '/travel', 'visits/summary', (b, v) => { b.visits = v; }, 7011, 7012, '7,012 stops'],
  ['trip', '/cars/c1/trip', 'cars/c1/trip', (b, v) => { b.distance.odometer_km = v; }, 6011, 7012, '7,012|4,357'],
  ['logbook', '/cars/c1/logbook', 'cars/c1/logbook', (b, v) => { b.count = v; }, 7011, 7012, '7,012'],
  ['places', '/places', 'places/suggestions', (b, v) => { b.items = [spot(v)]; }, 'Old made-up spot', 'New made-up spot', 'New made-up spot'],
]) {
  test(`${id}: rows that come while it loads are on the page`, OPTS, () => withPage(async (page) => {
    const asked = gate(), held = gate();
    let value = then;
    await answer(page, `/api/v1/${read}`, (b) => put(b, value), { asked, held });
    await page.goto(`${server.origin}${at}`);
    await asked.done;
    value = now; // (the answer under way is from before this)
    assert.equal(await send(page, 'rows', rows('drives')), 1, 'the one stream');
    held.settle();
    await says(page, id, words);
  }));
}

/** GET /tracks held read by read: n is how many were asked for, cut how many were given up; let(i) lets the i-th (from
 * 0) and every one before it be answered. */
async function heldTracks(page, { status = 200 } = {}) {
  const got = { n: 0, cut: 0 };
  let upTo = -1, wake = gate();
  got.let = (i) => { upTo = i; wake.settle(); wake = gate(); };
  const isTracks = (r) => new URL(r.url()).pathname === '/api/v1/tracks';
  page.on('requestfailed', (r) => { if (isTracks(r)) got.cut++; });
  await page.route((u) => u.pathname === '/api/v1/tracks', async (route) => {
    const i = got.n++;
    while (i > upTo) await wake.done;
    if (status !== 200) { await route.fulfill({ status, json: { error: { code: 'server_error', message: 'Made up.' } } }).catch(() => {}); return; }
    await route.continue().catch(() => {}); // (the page may have left it)
  });
  return got;
}
const until = async (what, f, ms = 30000) => {
  const end = Date.now() + ms;
  while (!await f()) { assert.ok(Date.now() < end, what); await new Promise((r) => { setTimeout(r, 50); }); }
};
// (in main: a page being built again is outside it)
const routeWords = (page) => page.locator('main .tv-route-read').innerText();
const mapDrawn = (page) => page.locator('main .tv-map canvas').first().waitFor({ timeout: 30000 });

test('travel: the map is up before its routes, and rows neither cut their read off nor take them away', OPTS, () => withPage(async (page) => {
  const tracks = await heldTracks(page);
  await page.goto(`${server.origin}/travel?preset=30d`);
  await until('the routes are asked for', () => tracks.n === 1);
  await ready(page, 'travel');
  await mapDrawn(page);
  assert.match(await routeWords(page), /^Loading the routes/);
  await send(page, 'rows', rows('drives'));
  await page.waitForTimeout(2500); // (rows build the page again 1.5 s after they come)
  assert.deepEqual([tracks.n, tracks.cut], [1, 0], 'the read under way goes on');
  tracks.let(0);
  await until('the routes are said', async () => /positions/.test(await routeWords(page)));
  // the rows heard meanwhile: the page is built again once, and stands in for the one on screen only with its routes
  await until('the page is built again', () => tracks.n === 2);
  assert.equal(tracks.cut, 0);
  await page.waitForTimeout(7500);
  assert.match(await routeWords(page), /positions/, 'the drawn routes stay while the new ones are read');
  tracks.let(1);
  await page.waitForFunction(() => !document.querySelector('.view-stage'), null, { timeout: 30000 });
  assert.match(await routeWords(page), /positions/);
  assert.deepEqual([tracks.n, tracks.cut], [2, 0]);
}));

test('travel: rows that keep coming do not build the page over and over, and the last of them is on it', OPTS, () => withPage(async (page) => {
  const tracks = await heldTracks(page);
  tracks.let(Infinity);
  await page.goto(`${server.origin}/travel?preset=30d`);
  await ready(page, 'travel');
  await until('the routes are said', async () => /positions/.test(await routeWords(page)));
  for (let i = 0; i < 24; i++) { await send(page, 'rows', rows('drives')); await page.waitForTimeout(500); }
  assert.equal(tracks.n, 2, 'built again once in 12 seconds');
  await until('and again for those that came after', () => tracks.n === 3);
  assert.equal(tracks.cut, 0);
}));

test('travel: routes that cannot be loaded leave the map and its stops', OPTS, () => withPage(async (page) => {
  const tracks = await heldTracks(page, { status: 500 });
  await page.goto(`${server.origin}/travel?preset=30d`);
  await ready(page, 'travel');
  await mapDrawn(page);
  tracks.let(Infinity);
  await until('the routes are said to fail', async () => /could not be loaded/.test(await routeWords(page)));
  assert.equal(await page.locator('main .tv-map canvas').count(), 1);
  assert.equal(await page.locator('main .tv-map .map-fallback').count(), 0);
}));

for (const [what, drives] of [['drives but no stop waits for its routes', true], ['neither says so', false]]) {
  test(`travel: a period with ${what}`, OPTS, () => withPage(async (page) => {
    const asked = gate(), held = gate();
    for (const list of ['cities', 'places']) await answer(page, `/api/v1/visits/${list}`, (b) => { b.items = []; b.next = null; });
    await answer(page, '/api/v1/tracks', (b) => { if (!drives) Object.assign(b, { drives: [], points: 0 }); }, { asked, held });
    await page.goto(`${server.origin}/travel?preset=30d`);
    await asked.done;
    await ready(page, 'travel');
    assert.equal(await page.locator('main .tv-map .map-fallback').count(), 0, 'nothing is said before the routes are read');
    held.settle();
    if (drives) await mapDrawn(page);
    else await page.locator('main .tv-map .map-fallback', { hasText: 'nothing to map' }).waitFor({ timeout: 30000 });
  }));
}
