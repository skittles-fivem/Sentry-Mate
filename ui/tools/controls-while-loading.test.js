// What the live stream says while a car's Controls page loads (ui/packs/instrument/web/pages/controls.js), in Chromium on
// the dev API server with a made-up event stream that sends only what a test tells it to: the stream sends a change once,
// so a lock, a link or a command that comes between the page's first reads and its end is on the page once it is ready. A
// page opened on a /now read ahead (the pointer was on the Overview's link) shows the lock of now, and one whose stream
// opens late reads its lists again. None of it sends a command.
// Run: node --test ui/tools/controls-while-loading.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const skip = !playwright && 'Playwright is not installed';

function devServer() {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'),
      '--port', '0', '--control', 'ok'], { cwd: path.dirname(UI_DIR), stdio: ['ignore', 'pipe', 'pipe'] });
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

// Before the page's own scripts: a stream that opens at once (with `late`, when window.__open is called) and sends what
// window.__send is given.
function fakeStream(late) {
  const open = new Set(), waiting = new Set();
  let may = !late;
  const start = (es) => {
    if (es.readyState === 2) return;
    es.readyState = 1;
    open.add(es);
    es.dispatchEvent(new Event('open'));
    es.dispatchEvent(new MessageEvent('nows', { data: '{}' }));
  };
  window.EventSource = class extends EventTarget {
    constructor(url) {
      super();
      this.url = String(url);
      this.readyState = 0;
      if (may) setTimeout(() => start(this), 0); else waiting.add(this);
    }
    close() { this.readyState = 2; open.delete(this); waiting.delete(this); }
  };
  window.__open = () => { may = true; for (const es of [...waiting]) { waiting.delete(es); start(es); } return open.size; };
  window.__send = (type, data) => {
    for (const es of open) es.dispatchEvent(new MessageEvent(type, { data: JSON.stringify(data) }));
    return open.size;
  };
}

const API = '/api/v1/cars/c1';
const send = (page, type, data) => page.evaluate(([t, d]) => window.__send(t, d), [type, data]);
const ready = (page, id) => page.waitForFunction((p) => document.documentElement.dataset.ready === p, id, { timeout: 30000 });
const lockWord = (page) => page.locator('[data-row="lock"] .ct-val').textContent();
const button = (page, row, text) => page.locator(`[data-row="${row}"] button`).filter({ hasText: new RegExp(`^${text}$`) });
const entries = (page) => page.locator('.ct-logs .ct-col:first-child .ct-entry').count();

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
    if (route.request().method() !== 'GET') { await route.continue(); return; }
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

/**
 * Runs f(t) on a page of its own on the made-up stream. The lock is known from /now alone: the Sentry USB has not said it.
 * t.locked, t.online: what the server's next answers say; t.at: a time of the server's clock; t.pair(value): that value,
 * newer than the one in /now.
 */
async function withPage(f, { late = false } = {}) {
  const browser = await playwright.chromium.launch();
  try {
    const server = await devServer();
    try {
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      await context.addInitScript(fakeStream, late);
      const page = await context.newPage();
      const errors = [], sent = [];
      page.on('pageerror', (e) => errors.push(e.message));
      page.on('request', (r) => { if (r.method() === 'POST' && new URL(r.url()).pathname === `${API}/commands`) sent.push(r.postData()); });
      const now = await (await page.request.get(`${server.origin}${API}/now`)).json();
      const pair = (value, at_ms) => ({ value, at_ms, sources: [{ kind: 'tesla_api', label: 'Tesla API' }] });
      const t = { page, origin: server.origin, at: now.at_ms, locked: false, online: true, pair: (v) => pair(v, now.at_ms + 1000) };
      t.nowAsked = gate();
      await answer(page, `${API}/now`, (b) => { b.off_can.locked = t.locked ? t.pair(true) : pair(false, now.at_ms); }, { asked: t.nowAsked });
      await answer(page, `${API}/control`, (b) => {
        delete b.car_state.locked;
        if (!t.online) Object.assign(b.reachability, { online: false, status_age_ms: 3 * 3600000 });
      });
      try { await f(t); } finally { await page.unrouteAll({ behavior: 'ignoreErrors' }); } // (a read may still be under way)
      assert.deepEqual(sent, [], 'no command went out by itself');
      assert.deepEqual(errors, []);
    } finally { await server.stop(); }
  } finally { await browser.close(); }
}

/** Opens Controls from another page, with the stream open, and holds it at its last read: gives back what lets it go on. */
async function openHeld({ page, origin, nowAsked }) {
  const asked = gate(), held = gate();
  await answer(page, `${API}/control/pi-log`, () => {}, { asked, held });
  await page.goto(`${origin}/cars/c1/drives`);
  await ready(page, 'drives');
  await page.locator('a.nav-link[data-page="controls"]').click();
  await Promise.all([asked.done, nowAsked.done]);
  return async () => { held.settle(); await ready(page, 'controls'); };
}

test('Controls: a lock that changes while it loads is on the page once it is ready', { skip, timeout: 120000 }, () => withPage(async (t) => {
  const { page } = t;
  const goOn = await openHeld(t);
  assert.equal(await send(page, 'now', { car: 'c1', now: { off_can: { locked: t.pair(true) } } }), 1, 'the one stream');
  // (another car's is not this one's)
  await send(page, 'now', { car: 'c2', now: { off_can: { locked: { ...t.pair(false), at_ms: t.at + 2000 } } } });
  await goOn();
  assert.match(await lockWord(page), /^Locked/);
  // and the live part goes on from there
  await send(page, 'now', { car: 'c1', now: { off_can: { locked: { ...t.pair(false), at_ms: t.at + 3000 } } } });
  await page.waitForFunction(() => /^Unlocked/.test(document.querySelector('[data-row="lock"] .ct-val').textContent));
}));

test('Controls: a Sentry USB that goes offline while it loads has its buttons off', { skip, timeout: 120000 }, () => withPage(async (t) => {
  const { page } = t;
  const goOn = await openHeld(t);
  t.online = false;
  await send(page, 'carlink', { car: 'c1', online: false, status_age_ms: 3 * 3600000 });
  await goOn();
  assert.equal(await page.locator('.ct-banner[data-code="pi_offline"]').count(), 1);
  assert.equal(await button(page, 'lock', 'Lock').getAttribute('aria-disabled'), 'true');
}));

test('Controls: a command sent elsewhere while it loads shows in its row and goes on', { skip, timeout: 120000 }, () => withPage(async (t) => {
  const { page } = t;
  const goOn = await openHeld(t);
  const command = { car: 'c1', id: '01ZZZZZZZZZZZZZZZZZZZZZZZZ', verb: 'climate-on', sent_ms: t.at, exec_deadline_ms: t.at + 24 * 3600000 };
  await send(page, 'command', { ...command, status: 'accepted', at_ms: t.at });
  await goOn();
  assert.equal(await page.locator('[data-row="climate"] .ct-state[data-state]').count(), 1);
  assert.equal(await button(page, 'climate', 'Off').getAttribute('aria-disabled'), 'true', 'its row waits for it');
  await send(page, 'command', { ...command, status: 'done', code: 'ok', at_ms: t.at + 1000 });
  await page.waitForFunction(() => [...document.querySelectorAll('[data-row="climate"] button')].every((b) => b.getAttribute('aria-disabled') !== 'true'));
}));

test('Controls opened on a lock read ahead shows the one of now', { skip, timeout: 120000 }, () => withPage(async (t) => {
  const { page, origin } = t;
  await page.goto(`${origin}/cars/c1/drives`);
  await ready(page, 'drives');
  const ahead = page.waitForResponse((r) => new URL(r.url()).pathname === `${API}/now`, { timeout: 15000 });
  await page.locator('a.nav-link[data-page="car"]').hover();
  await (await ahead).finished();
  // it changes before the page is opened: its event finds no Controls page
  t.locked = true;
  await send(page, 'now', { car: 'c1', now: { off_can: { locked: t.pair(true) } } });
  await page.locator('a.nav-link[data-page="controls"]').click();
  await ready(page, 'controls');
  assert.match(await lockWord(page), /^Locked/);
}));

test('Controls: a stream that opens late makes it read what was sent again', { skip, timeout: 120000 }, () => withPage(async (t) => {
  const { page, origin } = t;
  let all = false;
  await answer(page, `${API}/commands`, (b) => { if (!all) b.items.shift(); });
  await page.goto(`${origin}/cars/c1/controls`);
  await ready(page, 'controls');
  const n = await entries(page);
  all = true; // (a command whose event nobody could hear)
  assert.equal(await page.evaluate(() => window.__open()), 1, 'the one stream');
  await page.waitForFunction((x) => document.querySelectorAll('.ct-logs .ct-col:first-child .ct-entry').length === x, n + 1, { timeout: 15000 });
}, { late: true }));
