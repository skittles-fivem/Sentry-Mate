// The car's state in the frame, on Thermal and on the Fleet page (ui/packs/instrument/web/core/frame.js, pages/thermal.js,
// pages/fleet.js), in Chromium on the dev API server with a made-up event stream that sends only what a test tells it to:
// the stream sends a change once, so a record kept from a moment before, or an answer still on its way, must not put the
// old state back; and what was heard of a car is gone once the person signs out or the car is taken from the account.
// Run: node --test ui/tools/state-while-loading.test.js. Skipped when Playwright is not installed.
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

// the stream: open at once, with no Now of its own; and the Fleet page's 10 s between two refreshes made short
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
  const later = window.setTimeout;
  window.setTimeout = (f, ms, ...args) => later.call(window, f, ms === 10000 ? 20 : ms, ...args);
}

const word = (state) => ({ state, since_ms: Date.now() - 600000, stale: false });
const send = (page, type, data) => page.evaluate(([t, d]) => window.__send(t, d), [type, data]);
const ready = (page, id) => page.waitForFunction((p) => document.documentElement.dataset.ready === p, id, { timeout: 30000 });
const go = async (page, id) => { await page.locator(`a.nav-link[data-page="${id}"]`).click(); await ready(page, id); };

/** Something to wait for: { done, settle }. */
function gate() {
  let settle;
  const done = new Promise((r) => { settle = r; });
  return { done, settle };
}

/** GET `pathname` with `change(body)` made as it is answered; the answer goes out once `held` is settled.
 * { asked: the first one was asked for, sent(): every one asked for so far is answered }. */
async function answer(page, pathname, change, held = null) {
  const asked = gate(), all = [];
  await page.route((u) => u.pathname === pathname, (route) => {
    const one = (async () => {
      const { 'if-none-match': _, ...headers } = route.request().headers(); // (whole each time, never a 304)
      const res = await route.fetch({ headers });
      const body = await res.json();
      if (res.ok()) change(body);
      await held?.done;
      const { etag: __, ...out } = res.headers();
      await route.fulfill({ status: res.status(), headers: out, json: body });
    })().catch(() => {}); // (the page may have left it)
    all.push(one);
    asked.settle();
    return one;
  });
  return { asked: asked.done, sent: () => Promise.all(all) };
}

/** Runs f(open, origin) with a dev server of its own; open() is a page of its own on the made-up stream. */
async function withServer(f) {
  const browser = await playwright.chromium.launch();
  try {
    const server = await devServer();
    try {
      const errors = [];
      await f(async () => {
        const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: 'block' });
        await context.addInitScript(fakeStream);
        const page = await context.newPage();
        page.on('pageerror', (e) => errors.push(e.message));
        return page;
      }, server.origin);
      assert.deepEqual(errors, []);
    } finally { await server.stop(); }
  } finally { await browser.close(); }
}

/** What the side bar and the phone's top bar say of the car: [name, state, label] of each. */
const bars = (page) => page.evaluate(() => ['#sidebar .car-switch', '.top-car'].map((s) => {
  const b = document.querySelector(s);
  return [b.querySelector('.car-switch-name').textContent, b.dataset.state ?? null, b.getAttribute('aria-label')];
}));
const barStates = async (page) => (await bars(page)).map((b) => b[1]);
const NO_CAR = [['Choose a car', null, null], ['Choose a car', null, null]];

test('the side bar keeps the state it heard when another page is opened on an older record', OPTS, () => withServer(async (open, origin) => {
  const page = await open();
  await answer(page, '/api/v1/cars/c1', (b) => { b.now = { ...b.now, ...word('parked') }; });
  await answer(page, '/api/v1/cars', (b) => {
    b.items = b.items.filter((c) => c.id === 'c1').map((c) => ({ ...c, name: 'As listed', now: { ...c.now, ...word('parked') } }));
    b.next = null;
  });
  await page.goto(`${origin}/cars/c1/drives`);
  await ready(page, 'drives');
  assert.deepEqual(await barStates(page), ['parked', 'parked']);
  assert.equal(await send(page, 'now', { car: 'c1', now: word('driving') }), 1, 'the one stream');
  assert.deepEqual(await barStates(page), ['driving', 'driving']);
  await go(page, 'thermal');
  assert.deepEqual(await barStates(page), ['driving', 'driving']);
  // a page without a car shows the person's car from the list of cars
  await go(page, 'fleet');
  await page.waitForFunction(() => document.querySelector('#sidebar .car-switch-name').textContent === 'As listed', null, { timeout: 15000 });
  assert.deepEqual(await barStates(page), ['driving', 'driving']);
  // and the live part goes on from there
  await send(page, 'now', { car: 'c1', now: word('asleep') });
  assert.deepEqual(await barStates(page), ['asleep', 'asleep']);
}));

test('nothing heard of a car is left for the next person, or once the car is taken from the account', OPTS, () => withServer(async (open, origin) => {
  const page = await open();
  await answer(page, '/api/v1/cars/c1', (b) => { b.now = { ...b.now, ...word('parked') }; });
  await page.goto(`${origin}/cars/c1/drives`);
  await ready(page, 'drives');
  assert.equal(await send(page, 'now', { car: 'c1', now: word('driving') }), 1, 'the one stream');
  // the session ends
  await page.evaluate(async () => {
    await fetch('/api/v1/session', { method: 'DELETE', headers: { 'X-Sentry-Mate': '1' } });
    const api = await import('/shared/api.js');
    await api.get('me', null, { maxAgeMs: 0 }).catch(() => {});
  });
  await ready(page, 'sign-in');
  assert.deepEqual(await bars(page), NO_CAR);
  // another person signs in: the car's state is the one their own record says
  await page.fill('input[name="name"]', 'watch');
  await page.fill('input[name="password"]', 'sentry-mate-dev');
  await page.keyboard.press('Enter');
  await ready(page, 'drives');
  assert.deepEqual(await barStates(page), ['parked', 'parked']);
  // an admin takes the car from them
  await page.waitForFunction((d) => window.__send('now', d) === 1, { car: 'c1', now: word('driving') }, { timeout: 15000 });
  assert.deepEqual(await barStates(page), ['driving', 'driving']);
  await send(page, 'fleet', { car: 'c1', change: 'removed', name: null });
  assert.deepEqual(await bars(page), NO_CAR);
}));

test('Thermal: asleep or not is the newest word, read or heard while it loads', OPTS, () => withServer(async (open, origin) => {
  // [the car's record, what /now says, what the stream says after that was asked for, the status shown]
  for (const [record, read, heard, status] of [['parked', 'parked', 'asleep', 'asleep'], ['asleep', 'asleep', 'parked', 'still'], ['parked', 'asleep', null, 'asleep']]) {
    const page = await open(), nowHeld = gate(), held = gate();
    await answer(page, '/api/v1/cars/c1', (b) => { b.now = { ...b.now, ...word(record) }; });
    const now = await answer(page, '/api/v1/cars/c1/now', (b) => { Object.assign(b, word(read)); }, nowHeld);
    const thermal = await answer(page, '/api/v1/cars/c1/thermal', (b) => { b.live = null; }, held);
    await page.goto(`${origin}/cars/c1/thermal`);
    await thermal.asked;
    if (heard) assert.equal(await send(page, 'now', { car: 'c1', now: word(heard) }), 1, 'the one stream');
    nowHeld.settle();
    await now.sent();
    held.settle();
    await ready(page, 'thermal');
    const shows = (s) => page.waitForFunction((x) => document.querySelector('.th-status')?.dataset.state === x, s, { timeout: 15000 });
    await shows(status);
    // and the live part goes on from there
    await send(page, 'now', { car: 'c1', now: word(status === 'asleep' ? 'parked' : 'asleep') });
    await shows(status === 'asleep' ? 'still' : 'asleep');
    await page.context().close();
  }
}));

/** The Fleet page's answers: one car in the state `now()` says. The attention rows come once `held` is settled. */
async function oneCar(page, now, held = null) {
  const summary = await answer(page, '/api/v1/fleet/summary', (b) => { Object.assign(b, { cars: 1, by_state: { [now()]: 1 }, stale: 0, sold: 0 }); });
  const list = await answer(page, '/api/v1/cars', (b) => {
    b.items = b.items.filter((c) => c.id === 'c1').map((c) => ({ ...c, now: { ...c.now, ...word(now()) } }));
    b.next = null;
  });
  const attention = await answer(page, '/api/v1/fleet/attention', (b) => { b.items = []; b.next = null; }, held);
  return { summary, list, attention };
}
const fleetShows = (page, state) => page.waitForFunction((s) => document.querySelector(`.state-tile[data-state="${s}"] .state-tile-value`)?.textContent === '1'
  && !!document.querySelector(`.fleet-table .pill[data-state="${s}"]`), state, { timeout: 15000 });

test('Fleet: a change that comes while it loads is on the page after it', OPTS, () => withServer(async (open, origin) => {
  const page = await open(), held = gate();
  let state = 'driving';
  const reads = await oneCar(page, () => state, held);
  await page.goto(`${origin}/`);
  await reads.attention.asked;
  await reads.list.asked;
  // the counts and the list are answered with the state before
  await Promise.all([reads.summary.sent(), reads.list.sent()]);
  state = 'asleep';
  assert.equal(await send(page, 'now', { car: 'c1', now: word('asleep') }), 1, 'the one stream');
  held.settle();
  await ready(page, 'fleet');
  await fleetShows(page, 'asleep');
}));

test('Fleet opened again moments later ends on the state of now', OPTS, () => withServer(async (open, origin) => {
  const page = await open();
  let state = 'driving';
  await oneCar(page, () => state);
  await page.goto(`${origin}/cars/c1/drives`);
  await ready(page, 'drives');
  await go(page, 'fleet');
  await go(page, 'drives');
  await go(page, 'fleet'); // (its answers are checked now, and taken again for 10 s)
  await fleetShows(page, 'driving');
  await go(page, 'drives');
  state = 'asleep';
  await send(page, 'now', { car: 'c1', now: word('asleep') });
  await go(page, 'fleet');
  await fleetShows(page, 'asleep');
}));
