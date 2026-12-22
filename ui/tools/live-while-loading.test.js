// What the live stream says while the Battery and Timeline pages load (ui/packs/instrument/web/pages/battery.js,
// timeline.js), in Chromium on the dev API server with a made-up event stream that sends only what a test tells it to:
// the stream sends a change once, so one that comes before the page's answers is on the page once it is ready. A page
// opened on an answer from a moment before (read ahead as the pointer was on its link, or the car's record) ends on the
// values of now, and a charge that changes while Battery loads builds it again. A charge's own page (charge.js) reads
// the curve again when the charge ended while it loaded.
// Run: node --test ui/tools/live-while-loading.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const skip = !playwright && 'Playwright is not installed';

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

const pair = (value) => ({ value, at_ms: Date.now(), sources: [{ kind: 'smo', label: 'SMO' }] });
const send = (page, type, data) => page.evaluate(([t, d]) => window.__send(t, d), [type, data]);
const ready = (page, id) => page.waitForFunction((p) => document.documentElement.dataset.ready === p, id, { timeout: 30000 });
const showsPct = (page, pct) => page.waitForFunction((p) => document.querySelector('.bat-soc-val')?.textContent.replace(/\s+/g, '') === `${p}%`, pct, { timeout: 15000 });
const showsState = (page, state) => page.waitForFunction((s) => !!document.querySelector(`.tl-summary .pill[data-state="${s}"]`), state, { timeout: 15000 });

/** A page of its own on the made-up stream. */
async function open(browser) {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  await context.addInitScript(fakeStream);
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  return { page, errors, close: () => context.close() };
}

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

/** Runs f(browser, origin) with a browser and a dev server of its own. */
async function withServer(f) {
  const browser = await playwright.chromium.launch();
  try {
    const server = await devServer();
    try { await f(browser, server.origin); } finally { await server.stop(); }
  } finally { await browser.close(); }
}

test('Battery: a change that comes while it loads is on the page once it is ready', { skip, timeout: 120000 }, () => withServer(async (browser, origin) => {
  const { page, errors, close } = await open(browser);
  const asked = gate(), held = gate();
  await answer(page, '/api/v1/cars/c1/battery', (b) => {
    Object.assign(b, { soc_pct: 63, usable_soc_pct: null, energy_now_kwh: 50 });
    b.capacity.buffer_kwh = 3;
  }, { asked, held });
  await page.goto(`${origin}/cars/c1/battery`);
  await asked.done;
  // sent once, in two events
  assert.equal(await send(page, 'now', { car: 'c1', now: { soc_pct: pair(42) } }), 1, 'the one stream');
  await send(page, 'now', { car: 'c1', now: { energy_remaining_kwh: pair(31) } });
  held.settle();
  await ready(page, 'battery');
  await showsPct(page, 42);
  // (the 31 kWh heard, less the 3 kWh the car keeps back; the answer alone would give 47)
  assert.match(await page.locator('.bat-now-side').innerText(), /\b28(\.0)?\s?kWh/);
  // and the live part goes on from there
  await send(page, 'now', { car: 'c1', now: { soc_pct: pair(41) } });
  await showsPct(page, 41);
  assert.deepEqual(errors, []);
  await close();
}));

test('Battery: a charge that changes while it loads builds it again', { skip, timeout: 120000 }, () => withServer(async (browser, origin) => {
  const { page, errors, close } = await open(browser);
  const asked = gate(), held = gate();
  let soc = 63;
  await answer(page, '/api/v1/cars/c1/battery', (b) => { b.soc_pct = soc; b.usable_soc_pct = null; }, { asked, held });
  await page.goto(`${origin}/cars/c1/battery`);
  await asked.done;
  soc = 40; // (the answer under way is from before this)
  assert.equal(await send(page, 'rows', { car: 'c1', kinds: ['charges'], from_ms: null, to_ms: null }), 1, 'the one stream');
  held.settle();
  await showsPct(page, 40);
  assert.deepEqual(errors, []);
  await close();
}));

test('Charge: one that ends while its page loads shows its whole curve', { skip, timeout: 120000 }, () => withServer(async (browser, origin) => {
  const list = await (await fetch(`${origin}/api/v1/cars/c1/charges?limit=50`)).json();
  const id = list.items.find((c) => c.end_ms != null).id;
  const { page, errors, close } = await open(browser);
  const asked = gate(), held = gate();
  let reads = 0;
  // the first curve is from before the end was stored: it lacks its last half
  await answer(page, `/api/v1/cars/c1/charges/${id}/curve`, (b) => {
    if (reads++) return;
    const n = Math.ceil(b.t_ms.length / 2);
    b.t_ms.length = n;
    for (const v of Object.values(b.values)) v.length = n;
  }, { asked, held });
  await page.goto(`${origin}/cars/c1/charges/${id}`);
  await asked.done;
  await page.waitForTimeout(500); // (the read is sent beside the page's module: the page itself waits for it by now)
  // its end is stored: said once
  assert.equal(await send(page, 'rows', { car: 'c1', kinds: ['charges'], from_ms: null, to_ms: null }), 1, 'the one stream');
  held.settle();
  await ready(page, 'charge');
  assert.equal(reads, 2, 'the curve was read again');
  // and a finished charge is not read again for what comes later
  await send(page, 'rows', { car: 'c1', kinds: ['charges'], from_ms: null, to_ms: null });
  await page.waitForTimeout(1500);
  assert.equal(reads, 2);
  assert.deepEqual(errors, []);
  await close();
}));

test('Battery opened on an answer read ahead ends on the values of now', { skip, timeout: 120000 }, () => withServer(async (browser, origin) => {
  const { page, errors, close } = await open(browser);
  let soc = 63;
  await answer(page, '/api/v1/cars/c1/battery', (b) => { b.soc_pct = soc; b.usable_soc_pct = null; });
  await page.goto(`${origin}/cars/c1/drives`);
  await ready(page, 'drives');
  const link = page.locator('a.nav-link[data-page="battery"]');
  const ahead = page.waitForResponse((r) => new URL(r.url()).pathname === '/api/v1/cars/c1/battery', { timeout: 15000 });
  await link.hover();
  await (await ahead).finished();
  // it changes before the page is opened: its event finds no Battery page
  soc = 41;
  await send(page, 'now', { car: 'c1', now: { soc_pct: pair(41) } });
  await link.click();
  await ready(page, 'battery');
  await showsPct(page, 41);
  assert.deepEqual(errors, []);
  await close();
}));

test('Timeline: the state now is the newest word, read or heard while it loads', { skip, timeout: 120000 }, () => withServer(async (browser, origin) => {
  const word = (state) => ({ state, since_ms: Date.now() - 600000, stale: false });
  for (const heard of ['asleep', null]) {
    const { page, errors, close } = await open(browser);
    const nowAsked = gate(), statesAsked = gate(), nowHeld = gate(), held = gate();
    // the car's record is the oldest word, /now a newer one, and what is heard after that was asked for the newest
    await answer(page, '/api/v1/cars/c1', (b) => { b.now = { ...b.now, ...word('driving') }; });
    await answer(page, '/api/v1/cars/c1/now', (b) => { Object.assign(b, word('charging')); }, { asked: nowAsked, held: nowHeld });
    await answer(page, '/api/v1/cars/c1/states', () => {}, { asked: statesAsked, held });
    await page.goto(`${origin}/cars/c1/timeline`);
    await Promise.all([nowAsked.done, statesAsked.done]);
    if (heard) assert.equal(await send(page, 'now', { car: 'c1', now: word(heard) }), 1, 'the one stream');
    // (/now is in before the page is ready, so what is on screen then is the last word)
    const read = page.waitForResponse((r) => new URL(r.url()).pathname === '/api/v1/cars/c1/now', { timeout: 15000 });
    nowHeld.settle();
    await (await read).finished();
    held.settle();
    await ready(page, 'timeline');
    await showsState(page, heard || 'charging');
    // and the live part goes on from there
    await send(page, 'now', { car: 'c1', now: word('parked') });
    await showsState(page, 'parked');
    assert.deepEqual(errors, []);
    await close();
  }
}));
