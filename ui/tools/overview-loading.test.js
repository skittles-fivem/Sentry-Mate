// The Overview (ui/packs/instrument/web/pages/car.js) while it loads, in Chromium on the dev API server with a made-up
// event stream that is already open and sends only what a test tells it to: a `now` event that comes between the page's
// /now answer and its charts is on the page once it is ready (the stream sends a change once), and a page opened on an
// answer read ahead (the pointer on its link) ends on the values of now. Then its words for a car whose input gives no
// charge status: "Plugged in", "Not plugged in" or "Not charging", by what is known of the cable.
// Run: node --test ui/tools/overview-loading.test.js. Skipped when Playwright is not installed.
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

const PARKED = { state: 'parked', driving: false, drive: null };
const DRIVING = { state: 'driving', driving: true };
const pair = (value) => ({ value, at_ms: Date.now(), sources: [{ kind: 'smo', label: 'SMO' }] });
const soc = (value) => ({ soc_pct: pair(value), usable_soc_pct: null });

/** A page of its own on the made-up stream, where /cars/c1/now has `served()` put over the dev server's answer. */
async function open(browser, served) {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  await context.addInitScript(fakeStream);
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.route((u) => u.pathname === '/api/v1/cars/c1/now', async (route) => {
    const { 'if-none-match': _, ...headers } = route.request().headers(); // (whole each time, never a 304)
    const res = await route.fetch({ headers });
    const body = await res.json();
    const { charge, ...rest } = served();
    Object.assign(body, { live: null, wall_connector: null }, rest);
    Object.assign(body.charge, { status: null, plugged: pair(false) }, charge);
    const { etag: __, ...out } = res.headers();
    await route.fulfill({ status: 200, headers: out, json: body });
  });
  return { page, errors, close: () => context.close() };
}

const ready = (page) => page.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 });
const shows = (page, state, pct) => page.waitForFunction(([s, p]) => !!document.querySelector(`.now-head .pill[data-state="${s}"]`)
  && new RegExp(`\\b${p}\\b`).test(document.querySelector('.gauge-panel')?.innerText || ''), [state, pct], { timeout: 15000 });

test('a change that comes while the charts load is on the Overview once it is ready', { skip, timeout: 120000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  try {
    const { page, errors, close } = await open(browser, () => ({ ...DRIVING, ...soc(63) }));
    let release;
    const held = new Promise((r) => { release = r; });
    await page.route((u) => u.pathname === '/api/v1/cars/c1/statistics', async (route) => { await held; await route.continue(); });
    await page.goto(`${server.origin}/cars/c1`);
    await shows(page, 'driving', 63);
    assert.notEqual(await page.evaluate(() => document.documentElement.dataset.ready), 'car', 'the charts are still loading');
    // the car parks: sent once, in two events
    assert.equal(await page.evaluate((now) => window.__send('now', { car: 'c1', now }), { ...PARKED, ...soc(42) }), 1, 'the one stream');
    await page.evaluate((now) => window.__send('now', { car: 'c1', now }), soc(41));
    release();
    await ready(page);
    await shows(page, 'parked', 41);
    // and the live part goes on from there
    await page.evaluate((now) => window.__send('now', { car: 'c1', now }), soc(40));
    await shows(page, 'parked', 40);
    assert.deepEqual(errors, []);
    await close();
  } finally {
    await browser.close();
    await server.stop();
  }
});

test('an Overview opened on an answer read ahead ends on the values of now', { skip, timeout: 120000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  try {
    let served = { ...DRIVING, ...soc(63) };
    const { page, errors, close } = await open(browser, () => served);
    await page.goto(`${server.origin}/cars/c1/drives`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'drives', null, { timeout: 30000 });
    const link = page.locator('a.nav-link[data-page="car"]');
    const ahead = page.waitForResponse((r) => new URL(r.url()).pathname === '/api/v1/cars/c1/now', { timeout: 15000 });
    await link.hover();
    await (await ahead).finished();
    // the car parks before the page is opened: its event finds no Overview
    served = { ...PARKED, ...soc(41) };
    await page.evaluate((now) => window.__send('now', { car: 'c1', now }), served);
    await link.click();
    await ready(page);
    await shows(page, 'parked', 41);
    assert.deepEqual(errors, []);
    await close();
  } finally {
    await browser.close();
    await server.stop();
  }
});

test('with no charge status the Overview says what is known of the cable', { skip, timeout: 120000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  try {
    for (const [plugged, word, port] of [[true, 'Plugged in', 'Plugged in'], [false, 'Not plugged in', null], [null, 'Not charging', null]]) {
      const { page, errors, close } = await open(browser, () => ({ ...PARKED, charge: { plugged: plugged == null ? null : pair(plugged) } }));
      await page.goto(`${server.origin}/cars/c1`);
      await ready(page);
      const said = await page.evaluate(() => {
        const dt = [...document.querySelectorAll('.place-card-rows dt')].find((x) => x.textContent === 'Charge port');
        return { word: document.querySelector('.charge-word b').textContent, port: dt ? dt.nextElementSibling.textContent : null };
      });
      assert.deepEqual(said, { word, port }, `plugged: ${plugged}`);
      assert.deepEqual(errors, []);
      await close();
    }
  } finally {
    await browser.close();
    await server.stop();
  }
});
