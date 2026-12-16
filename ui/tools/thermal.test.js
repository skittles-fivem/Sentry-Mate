// The Thermal page in Chromium on the dev server: it opens from the menu, right under Overview, and from the Overview's
// Temperatures card; the switch between the screens is in the address and Back undoes it; psi at first, bar remembered
// with the account; temperatures in the person's unit; a new reading shows within about a second while live; nothing moves when the
// person asks for less motion, when the car is not live or when its stream stops; a car that never sent any has dashes
// and neutral parts; ids are used once; a phone has the lists first and no sideways scroll of the page.
// Run: node --test ui/tools/thermal.test.js. Skipped when Playwright is not installed.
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
const LAPTOP = { viewport: { width: 1440, height: 900 } }, PHONE = { viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true };

function devServer(extra) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'), '--port', '0', ...extra], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
    let out = '', err = '';
    const timer = setTimeout(() => { child.kill('SIGKILL'); reject(new Error(`no dev server in 60 s: ${err}`)); }, 60000);
    child.stderr.on('data', (d) => { err = (err + d).slice(-5000); });
    child.stdout.on('data', (d) => {
      out += d;
      const m = /listening on (http:\/\/\S+?)\/?\s/.exec(out);
      if (m) { clearTimeout(timer); resolve({ origin: m[1], stop: () => new Promise((r) => { child.once('exit', r); child.kill('SIGTERM'); }) }); }
    });
    child.once('exit', (code) => { clearTimeout(timer); reject(new Error(`the dev server stopped (${code}): ${err}`)); });
  });
}

/** f({ page, origin, context }) with a page that must log no error (a blocked style or script is one). */
async function withPage(args, contextOpts, f) {
  const browser = await playwright.chromium.launch(), server = await devServer(args);
  try {
    const context = await browser.newContext(contextOpts), page = await context.newPage(), errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    page.on('console', (m) => { if (m.type() === 'error' && !/net::ERR_/.test(m.text())) errors.push(m.text()); }); // (a map tile with no network here is none)
    await f({ page, context, origin: server.origin });
    assert.deepEqual(errors, []);
  } finally { await browser.close(); await server.stop(); }
}
const open = async (page, url, id = 'thermal') => { await page.goto(url); await page.waitForFunction((x) => document.documentElement.dataset.ready === x, id, { timeout: 30000 }); };
const read = (page, key) => page.locator(`[data-reading="${key}"]`).textContent();
const drawn = (page, screen) => page.evaluate((s) => [...document.querySelectorAll(`.th-scroll[data-screen="${s}"] text`)].filter((e) => !e.closest('[display="none"]')).map((e) => e.textContent), screen);
const offsets = (page) => page.evaluate(() => [...document.querySelectorAll('.th-scroll:not([hidden]) [stroke-dashoffset]')].filter((e) => !e.closest('[display="none"]')).map((e) => e.getAttribute('stroke-dashoffset')).join());
const prefs = async (context, origin, data) => assert.equal((await context.request.patch(`${origin}/api/v1/me/preferences`, { headers: { 'X-Sentry-Mate': '1' }, data })).status(), 200);
/** The page's reading answered from here: change(values, body) edits the dev server's answer. */
const answers = (page, change) => page.route('**/api/v1/cars/*/thermal', async (r) => { const res = await r.fetch(), b = await res.json(); change(b.values, b); await r.fulfill({ response: res, json: b }); });

test('it opens from the menu and from the Temperatures card, and the screen is in the address', OPTS, () => withPage([], LAPTOP, async ({ page, origin }) => {
  await open(page, `${origin}/cars/c1`, 'car');
  const menu = await page.locator('.sidebar .nav-link').allTextContents();
  assert.equal(menu.findIndex((t) => /Thermal/.test(t)), menu.findIndex((t) => /Overview/.test(t)) + 1);
  await page.locator('.temps-card .panel-link').click();
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'thermal');
  assert.equal(new URL(page.url()).pathname, '/cars/c1/thermal');
  const shown = () => page.locator('.th-scroll:visible').evaluateAll((l) => l.map((e) => e.dataset.screen));
  assert.deepEqual(await shown(), ['coolant']);
  await page.getByRole('button', { name: 'Both', exact: true }).click();
  assert.deepEqual(await shown(), ['coolant', 'refrigerant']);
  await page.getByRole('button', { name: 'Refrigerant', exact: true }).click();
  assert.deepEqual(await shown(), ['refrigerant']);
  assert.match(page.url(), /screen=refrigerant/);
  await open(page, page.url());
  assert.deepEqual(await shown(), ['refrigerant']);
  // nothing in the drawing can be pressed or focused, and no id is used twice
  assert.equal(await page.locator('.th-screen :is(a, button, [tabindex])').count(), 0);
  const ids = await page.evaluate(() => [...document.querySelectorAll('.th-page [id]')].map((e) => e.id));
  assert.ok(ids.length > 10);
  assert.equal(new Set(ids).size, ids.length);
}));

test('psi at first, bar remembered with the account; temperatures in the person\'s unit', OPTS, () => withPage([], LAPTOP, async ({ page, context, origin }) => {
  await open(page, `${origin}/cars/c1/thermal?screen=refrigerant`);
  assert.equal(await read(page, 'discharge_kpa'), '232 psi');
  assert.equal(await read(page, 'discharge_c'), '57°C');
  assert.ok((await drawn(page, 'refrigerant')).includes('232psi'));
  const saved = page.waitForResponse((r) => r.request().method() === 'PATCH' && /me\/preferences/.test(r.url()));
  await page.getByRole('button', { name: 'bar', exact: true }).click();
  assert.equal((await saved).status(), 200);
  assert.equal(await read(page, 'discharge_kpa'), '16.0 bar');
  await prefs(context, origin, { units: { temperature: 'f' } });
  await open(page, `${origin}/cars/c1/thermal?screen=refrigerant`);
  assert.equal(await read(page, 'discharge_kpa'), '16.0 bar');
  assert.equal(await read(page, 'discharge_c'), '135°F');
  const t = await drawn(page, 'refrigerant');
  assert.ok(t.includes('16bar') && t.includes('135°F') && !t.some((x) => /psi|°C/.test(x)), t.join('|'));
}));

test('live: a new reading shows within about a second, the fluids move, and stop when the stream does', OPTS, () => withPage(['--live-now', 'live'], LAPTOP, async ({ page, origin }) => {
  let rpm = 4000, state = 'live';
  await answers(page, (v, b) => { v.powertrain_pump_rpm.value = rpm; b.live.state = state; });
  await open(page, `${origin}/cars/c1/thermal`);
  assert.match(await page.locator('.th-status').textContent(), /^Live$/);
  await page.waitForFunction(() => document.querySelector('[data-reading="powertrain_pump_rpm"]').textContent.startsWith('4000'));
  const a = await offsets(page);
  await page.waitForTimeout(400);
  assert.notEqual(await offsets(page), a, 'the coolant moves');
  rpm = 5010;
  const t = Date.now();
  await page.waitForFunction(() => document.querySelector('[data-reading="powertrain_pump_rpm"]').textContent.startsWith('5010'), null, { timeout: 5000 });
  assert.ok(Date.now() - t < 2500, `shown after ${Date.now() - t} ms`);
  assert.ok((await drawn(page, 'coolant')).includes('5010'));
  state = 'stopped';
  await page.waitForFunction(() => document.querySelector('.th-status').dataset.state === 'still', null, { timeout: 5000 });
  const b = await offsets(page);
  await page.waitForTimeout(400);
  assert.equal(await offsets(page), b, 'still once the stream stopped');
  assert.equal(await read(page, 'powertrain_pump_rpm'), '5010 RPM', 'the last reading stays');
}));

test('the person asks for less motion: the drawing stays still while live', OPTS, () => withPage(['--live-now', 'live'], { ...LAPTOP, reducedMotion: 'reduce' }, async ({ page, origin }) => {
  await open(page, `${origin}/cars/c1/thermal?screen=both`);
  const a = await offsets(page);
  await page.waitForTimeout(1500);
  assert.equal(await offsets(page), a);
  assert.match(await page.locator('.th-status').textContent(), /^Live$/);
}));

test('a sleeping car says so and shows how old its last readings are, with nothing moving', OPTS, () => withPage(['--now-scene', 'asleep'], LAPTOP, async ({ page, origin }) => {
  const old = await (await page.request.get(`${origin}/api/v1/cars/c1/now`)).json();
  await answers(page, (v, b) => { b.at_ms = old.at_ms - 7_200_000; for (const k in v) v[k] = null; v.compressor_rpm = { value: 2500, at_ms: b.at_ms }; v.cabin_left_pct = { value: 100, at_ms: b.at_ms }; });
  await open(page, `${origin}/cars/c1/thermal?screen=refrigerant`);
  assert.match(await page.locator('.th-status').textContent(), /^AsleepLast readings 2\sh/);
  const a = await offsets(page);
  await page.waitForTimeout(500);
  assert.equal(await offsets(page), a);
}));

test('a car that never sent any: dashes, white lights, grey valves, no joins and no made-up number', OPTS, () => withPage([], LAPTOP, async ({ page, origin }) => {
  await answers(page, (v, b) => { for (const k in v) v[k] = null; b.at_ms = null; });
  await open(page, `${origin}/cars/c3/thermal?screen=both`);
  const values = await page.locator('[data-reading]').allTextContents();
  assert.ok(values.length >= 30 && values.every((t) => t === '—No reading'), values.join('|'));
  for (const s of ['coolant', 'refrigerant']) {
    const t = await drawn(page, s);
    assert.ok(t.filter((x) => x === '—').length >= 8, t.join('|'));
    assert.ok(!t.some((x) => /\d|null|undefined|NaN|RUNNING|OFF|Bypass|Parallel/.test(x)), t.join('|'));
  }
  assert.equal(await page.locator('.th-screen circle:is([fill="#00f400"], [fill="#3bf000"])').count(), 0);
  assert.equal(await offsets(page), '', 'no fluid is drawn');
  assert.equal(await page.locator('.th-none:visible').count(), 2);
}));

test('a phone: the lists first, the drawing in a box that scrolls by itself, the page never sideways', OPTS, () => withPage([], PHONE, async ({ page, context, origin }) => {
  await prefs(context, origin, { units: { temperature: 'f' } });
  for (const s of ['coolant', 'refrigerant', 'both']) {
    await open(page, `${origin}/cars/c1/thermal?screen=${s}`);
    const r = await page.evaluate(() => {
      const box = document.querySelector('.th-scroll:not([hidden])'), list = document.querySelector('.th-list:not([hidden])');
      return { over: document.documentElement.scrollWidth - document.documentElement.clientWidth, inner: box.scrollWidth - box.clientWidth, first: list.getBoundingClientRect().top < box.getBoundingClientRect().top, tab: box.tabIndex };
    });
    assert.ok(r.over <= 0 && r.inner > 100 && r.first && r.tab === 0, `${s}: ${JSON.stringify(r)}`);
  }
}));
