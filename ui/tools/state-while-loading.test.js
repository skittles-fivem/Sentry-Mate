// The car's state in the frame, on Thermal and on the Fleet page (ui/packs/instrument/web/core/frame.js, pages/thermal.js,
// pages/fleet.js), in Chromium on the dev API server with a made-up event stream that sends only what a test tells it to:
// the stream sends a change once, so a record kept from a moment before, or an answer still on its way, must not put the
// old state back; and what was heard of a car is gone once the person signs out or the car is taken from the account.
// And units chosen in another tab: they wait for what is half typed, not for what is saved or the page filled in itself.
// Run: node --test ui/tools/state-while-loading.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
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
  window.__drop = () => { for (const es of [...open]) { es.readyState = 2; es.dispatchEvent(new Event('error')); } };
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

test('units chosen in another tab reach the open page, never under a number that is half typed', OPTS, () => withServer(async (open, origin) => {
  const page = await open();
  const chosen = async (distance) => send(page, 'prefs', await page.evaluate(async (d) => {
    const p = (await import('/core/prefs.js')).getPrefs();
    return { ...p, units: { ...p.units, distance: d } };
  }, distance));
  await page.goto(`${origin}/cars/c1/drives?preset=30d`);
  await ready(page, 'drives');
  const other = await page.evaluate(async () => ((await import('/shared/units.js')).getUnits().distance === 'mi' ? 'km' : 'mi'));
  const first = other === 'mi' ? 'km' : 'mi';
  // a filter in the address is the same distance in the other unit
  await page.goto(`${origin}/cars/c1/drives?preset=30d&min_distance=10`);
  await ready(page, 'drives');
  await chosen(other);
  const same = other === 'mi' ? '6.21' : '16.09';
  await page.waitForFunction((v) => new URLSearchParams(location.search).get('min_distance') === v, same, { timeout: 15000 });
  await ready(page, 'drives');
  await chosen(first);
  await page.waitForFunction((v) => new URLSearchParams(location.search).get('min_distance') !== v, same, { timeout: 15000 });

  // the settings form: read in the unit it was typed in for as long as something is typed
  await page.goto(`${origin}/settings/cars/c1`);
  await ready(page, 'settings-cars');
  const range = page.locator('input[name="sc-full_range_new_km"]'), label = () => page.locator('.form-row:has(input[name="sc-full_range_new_km"]) .form-label').innerText();
  const was = await range.inputValue();
  assert.match(await label(), new RegExp(`\\(${first}\\)`));
  await range.fill('321');
  await chosen(other);
  await page.waitForTimeout(1500);
  assert.match(await label(), new RegExp(`\\(${first}\\)`));
  assert.equal(await range.inputValue(), '321');
  assert.equal(await page.evaluate(async () => (await import('/shared/units.js')).getUnits().distance), first);
  await range.fill(was);
  await page.waitForFunction((u) => document.querySelector('.form-row:has(input[name="sc-full_range_new_km"]) .form-label')?.textContent.includes(`(${u})`), other, { timeout: 15000 });

  // a settings page whose controls the page itself fills (a table's order, lists with nothing chosen, a number of days)
  await page.goto(`${origin}/settings/server`);
  await ready(page, 'settings-server');
  // (kept on the window: what is waited for must not be a promise, which counts as true)
  await page.evaluate(async () => { window.__units = await import('/shared/units.js'); });
  assert.equal(await page.evaluate(() => window.__units.getUnits().distance), first);
  await chosen(other);
  await page.waitForFunction((u) => window.__units.getUnits().distance === u, other, { timeout: 15000 });
}));

// what another tab chose, sent as the server sends it; and the units the open page is in then
const chosenElsewhere = async (page, distance) => send(page, 'prefs', await page.evaluate(async (d) => {
  const p = (await import('/core/prefs.js')).getPrefs();
  return { ...p, units: { ...p.units, distance: d } };
}, distance));
const distanceNow = (page) => page.evaluate(async () => (await import('/shared/units.js')).getUnits().distance);
const inUnits = async (page, distance) => {
  for (let i = 0; i < 150 && await distanceNow(page) !== distance; i++) await page.waitForTimeout(100);
  assert.equal(await distanceNow(page), distance);
};
const otherOf = (u) => (u === 'mi' ? 'km' : 'mi');

test('a control that is saved is not typed any more: units from another tab come then', OPTS, () => withServer(async (open, origin) => {
  const page = await open();
  const saved = (method, end) => page.waitForResponse((r) => r.request().method() === method && r.ok() && new URL(r.url()).pathname.endsWith(end), { timeout: 15000 });
  await page.goto(`${origin}/settings/display`);
  await ready(page, 'settings-display');
  let next = otherOf(await distanceNow(page));
  let done = saved('PATCH', '/me/preferences');
  await page.getByLabel('Language and number style').selectOption('de-DE');
  await done;
  await page.locator('.flash-note', { hasText: 'Language saved' }).waitFor({ timeout: 15000 }); // (the page has the answer too)
  await chosenElsewhere(page, next);
  await inUnits(page, next);

  await page.goto(`${origin}/settings/server`);
  await ready(page, 'settings-server');
  next = otherOf(await distanceNow(page));
  done = saved('PATCH', '/settings');
  await page.evaluate(() => document.getElementById('ss-release').click());
  await done;
  await page.locator('.flash-note', { hasText: /Release check (on|off)/ }).waitFor({ timeout: 15000 });
  await chosenElsewhere(page, next);
  await inUnits(page, next);
}));

test('Import: what the page filled in itself holds no units back, a zone half typed does', OPTS, () => withServer(async (open, origin) => {
  const page = await open();
  await page.goto(`${origin}/settings/import`);
  await ready(page, 'import');
  const sent = page.waitForResponse(async (r) => r.request().method() === 'PATCH' && r.ok() && (await r.json()).status === 'checking', { timeout: 20000 }).then((r) => r.json());
  await page.setInputFiles('.im-file-input', { name: 'TeslaFi12026.csv', mimeType: 'text/csv', buffer: fs.readFileSync(path.join(UI_DIR, 'devserver', 'mockapi', 'data', 'TeslaFi32023.csv')) });
  const { id } = await sent;
  // the check ends on the server's clock
  assert.equal((await page.context().request.post(`${origin}/__dev/advance-clock`, { data: { ms: 7000 } })).status(), 200);
  await page.goto(`${origin}/settings/import?import=${id}`);
  await ready(page, 'import');
  const zone = page.locator('#im-tf-zone');
  await zone.waitFor({ timeout: 15000 });
  const filled = await zone.inputValue();
  assert.ok(filled, 'the page filled the zone in');
  const first = await distanceNow(page), other = otherOf(first);
  await zone.evaluate((el) => { el.dataset.before = ''; });
  await chosenElsewhere(page, other);
  await inUnits(page, other);
  // (the page is built again in them)
  await page.waitForSelector('#im-tf-zone:not([data-before])', { timeout: 15000 });
  await ready(page, 'import');

  await zone.fill('Amer');
  await chosenElsewhere(page, first);
  await page.waitForTimeout(1500);
  assert.equal(await distanceNow(page), other, 'they wait');
  assert.equal(await zone.inputValue(), 'Amer');
  await zone.fill(filled);
  await inUnits(page, first);
}));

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
  let first = true, late = null, asked = 0;
  await page.route((u) => u.pathname === '/api/v1/notices', async (route) => {
    const items = first ? [{ code: 'made_up', level: 'warning', message: 'A made-up warning' }] : [];
    asked++;
    await late?.done;
    await route.fulfill({ json: { items } }).catch(() => {});
  });
  const warnings = page.locator('#notices .notice[data-code="made_up"]');
  await page.goto(`${origin}/cars/c1/drives`);
  await ready(page, 'drives');
  assert.equal(await send(page, 'now', { car: 'c1', now: word('driving') }), 1, 'the one stream');
  await warnings.waitFor({ timeout: 15000 });
  // (a read of the notices is under way, and answered only once the next page is there)
  late = gate();
  const was = asked;
  await send(page, 'notice', {});
  for (let i = 0; i < 100 && asked === was; i++) await page.waitForTimeout(50);
  first = false;
  // the session ends
  await page.evaluate(async () => {
    await fetch('/api/v1/session', { method: 'DELETE', headers: { 'X-Sentry-Mate': '1' } });
    const api = await import('/shared/api.js');
    await api.get('me', null, { maxAgeMs: 0 }).catch(() => {});
  });
  await ready(page, 'sign-in');
  assert.deepEqual(await bars(page), NO_CAR);
  assert.equal(await warnings.count(), 0);
  late.settle();
  await page.waitForTimeout(300);
  assert.equal(await warnings.count(), 0, 'nor of an answer that comes late');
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

test('after an outage the frame has what was changed meanwhile, and a notices read that fails takes no warning away', OPTS, () => withServer(async (open, origin) => {
  const page = await open();
  let message = 'The first made-up warning', failing = false, reads = 0, changed = false;
  await page.route((u) => u.pathname === '/api/v1/notices', (route) => {
    reads++;
    return failing ? route.fulfill({ status: 503, json: { error: { code: 'busy', message: 'Busy.' } } })
      : route.fulfill({ json: { items: [{ code: 'made_up', level: 'warning', message }] } });
  });
  await answer(page, '/api/v1/me/preferences', (b) => { if (changed) b.theme = 'dark'; });
  await answer(page, '/api/v1/cars/c1', (b) => { if (changed) b.name = 'Renamed'; });
  // (the version in the footer got no answer the first time: asked again as soon as something else is answered)
  await page.route((u) => u.pathname === '/api/v1/about', (route) => route.abort(), { times: 1 });
  await page.goto(`${origin}/cars/c1/drives`);
  await ready(page, 'drives');
  await page.waitForFunction(() => /Sentry Mate \d/.test(document.querySelector('#footer').textContent), null, { timeout: 20000 });
  const shows = (text) => page.waitForFunction((t) => document.querySelector('#notices .notice[data-code="made_up"]')?.textContent.includes(t), text, { timeout: 20000 });
  await shows('The first made-up warning');
  assert.notEqual(await page.evaluate(() => document.documentElement.dataset.theme), 'dark');

  // the read a notice event asks for fails: the warning stays, and the second try brings the new one
  failing = true;
  let was = reads;
  await send(page, 'notice', {});
  for (let i = 0; i < 100 && reads === was; i++) await page.waitForTimeout(50);
  await page.waitForTimeout(500);
  await shows('The first made-up warning');
  failing = false;
  message = 'The second made-up warning';
  await shows('The second made-up warning');

  // the stream is lost and comes back, with a notice, a preference and the car's name changed meanwhile
  message = 'The third made-up warning';
  changed = true;
  was = reads;
  await page.evaluate(() => window.__drop());
  await shows('The third made-up warning');
  await page.waitForFunction(() => document.documentElement.dataset.theme === 'dark'
    && document.querySelector('#sidebar .car-switch-name').textContent === 'Renamed', null, { timeout: 20000 });
  assert.equal(reads, was + 1, 'the notices are read once');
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
