// The car in the side bar, in Chromium on the dev API server: an answer about the car shown before, still on its way
// while the person opens another car, does not put that car back, and the side bar goes on following the one open. And
// the scrollbar of the icon rail: thin, in the page's colours, and no icon moves when it comes.
// Run: node --test ui/tools/sidebar-car.test.js. Skipped when Playwright is not installed.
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

function devServer(args = []) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'),
      '--port', '0', '--freeze-clock', ...args], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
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

/** Runs `body({ origin, page })` on a fresh page of a dev server; no error of the page is let through. */
async function withPage(args, body) {
  const browser = await playwright.chromium.launch();
  try {
    const server = await devServer(args);
    try {
      const page = await (await browser.newContext({ viewport: { width: 1440, height: 900 } })).newPage();
      const errors = [];
      page.on('pageerror', (e) => errors.push(e.message));
      await body({ origin: server.origin, page });
      assert.deepEqual(errors, []);
    } finally { await server.stop(); }
  } finally { await browser.close(); }
}
const isReady = (page, id) => page.waitForFunction((want) => document.documentElement.dataset.ready === want, id, { timeout: 30000 });
// a write or a read of the API past the page: another browser tab
const api = (page, method, url, body) => page.evaluate(async ([m, u, b]) => {
  const r = await fetch(`/api/v1/${u}`, { method: m, headers: { 'X-Sentry-Mate': '1', 'Content-Type': 'application/json' }, body: b ? JSON.stringify(b) : undefined });
  return { status: r.status, body: await r.json().catch(() => null) };
}, [method, url, body]);
// a promise and what keeps it: a request is held until the test lets it go
const gate = () => { let open; const held = new Promise((r) => { open = r; }); return { held, open }; };

test('a late answer about the car before does not come back to the side bar', { skip, timeout: 120000 }, async () => {
  await withPage([], async ({ origin, page }) => {
    // (the change below comes by the live stream: it has to be open by then)
    const live = page.waitForResponse((r) => /\/api\/v1\/events/.test(r.url()), { timeout: 30000 });
    await page.goto(`${origin}/cars/c1/software`);
    await isReady(page, 'software');
    await live;
    const rename = async (id, name) => {
      const { version } = (await api(page, 'GET', `cars/${id}`)).body;
      assert.equal((await api(page, 'PATCH', `cars/${id}`, { version, name })).status, 200);
    };
    const shows = (name) => page.waitForFunction((n) => document.querySelector('#sidebar .car-switch-name').textContent === n, name, { timeout: 10000 });
    const second = (await api(page, 'GET', 'cars/c2')).body;
    const { version } = (await api(page, 'GET', 'cars/c1')).body;

    // a change of car 1 makes the frame ask for it again; that answer is held while car 2 is opened
    const asked = gate(), go = gate();
    const hold = async (route) => {
      if (route.request().method() === 'GET') { asked.open(); await go.held; }
      await route.continue();
    };
    await page.route(/\/api\/v1\/cars\/c1$/, hold);
    assert.equal((await api(page, 'PATCH', 'cars/c1', { version, name: 'First car' })).status, 200);
    await asked.held;
    await page.locator('#sidebar .car-switch').click();
    await page.locator('dialog[open] .sw-opt[data-car="c2"]').click();
    await shows(second.name);
    const late = page.waitForResponse((r) => r.request().method() === 'GET' && /\/cars\/c1$/.test(r.url()));
    go.open();
    await (await late).finished();
    // a change of car 2 shows: the frame follows the car that is open, not the one before
    await rename('c2', 'Second car');
    await shows('Second car');
  });
});

test('the icon rail\'s scrollbar is thin, in the page\'s colours, and moves no icon when it comes', { skip, timeout: 120000 }, async () => {
  const browser = await playwright.chromium.launch({ ignoreDefaultArgs: ['--hide-scrollbars'] }); // (a scrollbar that takes room)
  const server = await devServer();
  try {
    const page = await (await browser.newContext({ viewport: { width: 1100, height: 1000 } })).newPage();
    await page.goto(`${server.origin}/`);
    await isReady(page, 'fleet');
    const [fits, scrolls] = await page.evaluate(() => {
      const side = document.querySelector('#sidebar'), nav = side.querySelector('.nav');
      const look = () => ({
        over: side.scrollHeight > side.clientHeight, wide: side.scrollWidth - side.clientWidth, rail: side.offsetWidth,
        bar: getComputedStyle(side).scrollbarWidth, colour: getComputedStyle(side).scrollbarColor,
        at: ['.brand', '.finder-btn .ico', '.car-switch', '.account'].map((s) => side.querySelector(s).getBoundingClientRect()).map((b) => [b.left, b.width]),
      });
      nav.style.display = 'none'; // (all of it fits)
      const a = look();
      nav.style.display = '';
      nav.style.minHeight = '2000px';
      return [a, look()];
    });
    assert.deepEqual([fits.over, scrolls.over], [false, true]);
    assert.ok(scrolls.rail < 120, 'the rail of icons');
    assert.deepEqual(scrolls.at, fits.at);
    assert.ok(scrolls.wide <= 0, 'it does not scroll sideways');
    assert.equal(scrolls.bar, 'thin');
    assert.match(scrolls.colour, /rgba\(150, 182, 240, 0\.25\)/);
  } finally { await browser.close(); await server.stop(); }
});
