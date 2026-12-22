// The Thermal page in Chromium on the dev server: it opens from the menu, right under Overview, and from the Overview's
// Temperatures card; the switch between the screens is in the address and Back undoes it; psi at first, bar remembered
// with the account; temperatures in the person's unit; a new reading is pushed and shows within a second, in place; nothing moves when the
// person asks for less motion, when the car is not live or when its stream stops; a car that never sent any has dashes
// and neutral parts; no id is used twice; a computer has the whole drawing in its window; a phone has an upright one with
// words of 14 px, the list open under it, and nothing scrolls sideways. Under the drawing: each motor's oil and the fluids.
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
    page.on('console', (m) => { if (m.type() === 'error' && !/net::ERR_/.test(m.text())) errors.push(m.text()); }); // (map tiles: no network here)
    await f({ page, context, origin: server.origin });
    assert.deepEqual(errors, []);
  } finally { await browser.close(); await server.stop(); }
}
const open = async (page, url, id = 'thermal') => { await page.goto(url); await page.waitForFunction((x) => document.documentElement.dataset.ready === x, id, { timeout: 30000 }); };
const read = (page, key) => page.locator(`[data-reading="${key}"]`).textContent();
const drawn = (page, screen) => page.evaluate((s) => [...document.querySelectorAll(`.th-panel[data-screen="${s}"] svg.th-svg text`)].filter((e) => !e.closest('[display="none"]')).map((e) => e.textContent), screen);
const offsets = (page) => page.evaluate(() => [...document.querySelectorAll('.th-panel:not([hidden]) [stroke-dashoffset]')].filter((e) => !e.closest('[display="none"]')).map((e) => e.getAttribute('stroke-dashoffset')).join());
const prefs = async (context, origin, data) => assert.equal((await context.request.patch(`${origin}/api/v1/me/preferences`, { headers: { 'X-Sentry-Mate': '1' }, data })).status(), 200);
/** The page's reading answered from here: change(values, body) edits the dev server's answer. */
const answers = (page, change) => page.route(/\/api\/v1\/cars\/[^/]+\/thermal(\?|$)/, async (r) => { const res = await r.fetch(), b = await res.json(); change(b.values, b); await r.fulfill({ response: res, json: b }); });
/** What the car sends from now on (the dev server's /__dev/thermal): the open page gets it pushed. */
const sends = async (page, origin, data) => assert.equal((await page.request.post(`${origin}/__dev/thermal`, { data: { car: 'c1', ...data } })).status(), 200);
const shows = (page, key, text, timeout = 5000) => page.waitForFunction(([k, t]) => document.querySelector(`[data-reading="${k}"]`).textContent.replace(/\s/g, ' ') === t, [key, text], { timeout });
/** How often the page has read its readings so far. */
const counted = (page) => { let n = 0; page.on('request', (r) => { if (/\/thermal\?watch=1$/.test(r.url())) n++; }); return () => n; };

test('it opens from the menu and from the Temperatures card, and the screen is in the address', OPTS, () => withPage([], LAPTOP, async ({ page, origin }) => {
  await open(page, `${origin}/cars/c1`, 'car');
  const menu = await page.locator('.sidebar .nav-link').allTextContents();
  assert.equal(menu.findIndex((t) => /Thermal/.test(t)), menu.findIndex((t) => /Overview/.test(t)) + 1);
  await page.locator('.temps-card .panel-link').click();
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'thermal');
  assert.equal(new URL(page.url()).pathname, '/cars/c1/thermal');
  // the pressure unit shows only where there are pressures
  const unit = page.getByRole('group', { name: 'Pressure unit' });
  assert.equal(await unit.isVisible(), false);
  const shown = () => page.locator('.th-panel:visible').evaluateAll((l) => l.map((e) => e.dataset.screen));
  assert.deepEqual(await shown(), ['coolant']);
  await page.getByRole('button', { name: 'Both', exact: true }).click();
  assert.deepEqual(await shown(), ['coolant', 'refrigerant']);
  assert.equal(await unit.isVisible(), true);
  await page.getByRole('button', { name: 'Refrigerant', exact: true }).click();
  assert.deepEqual(await shown(), ['refrigerant']);
  assert.match(page.url(), /screen=refrigerant/);
  await open(page, page.url());
  assert.deepEqual(await shown(), ['refrigerant']);
  // nothing in the drawing can be pressed or focused, and no id is used twice
  assert.equal(await page.locator('.th-drawing :is(a, button, [tabindex])').count(), 0);
  const ids = await page.evaluate(() => [...document.querySelectorAll('.th-page [id]')].map((e) => e.id));
  assert.equal(new Set(ids).size, ids.length);
}));

test('the screen picked last on this device opens the next time, for every car', OPTS, () => withPage([], LAPTOP, async ({ page, origin, context }) => {
  const shown = () => page.locator('.th-panel:visible').evaluateAll((l) => l.map((e) => e.dataset.screen));
  const pick = (name) => page.getByRole('button', { name, exact: true }).click();
  await open(page, `${origin}/cars/c1/thermal`);
  assert.deepEqual(await shown(), ['coolant']);
  await pick('Both');
  // from the menu, as it is opened every day: no screen in the address
  await page.locator('a.nav-link[data-page="car"]').click();
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'car');
  await page.locator('a.nav-link[data-page="thermal"]').click();
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'thermal');
  assert.deepEqual(await shown(), ['coolant', 'refrigerant']);
  assert.equal(await page.getByRole('button', { name: 'Both', exact: true }).getAttribute('aria-pressed'), 'true');
  await open(page, `${origin}/cars/c2/thermal`);
  assert.deepEqual(await shown(), ['coolant', 'refrigerant'], 'another car');
  // an address that names a screen opens it, and what was picked stays
  await open(page, `${origin}/cars/c1/thermal?screen=refrigerant`);
  assert.deepEqual(await shown(), ['refrigerant']);
  await open(page, `${origin}/cars/c1/thermal`);
  assert.deepEqual(await shown(), ['coolant', 'refrigerant']);
  // back to the coolant: kept as well
  await pick('Coolant');
  await open(page, `${origin}/cars/c1/thermal`);
  assert.deepEqual(await shown(), ['coolant']);
  // something else in its place is no screen
  await page.evaluate(() => localStorage.setItem('sentry-mate:thermal-screen', 'nonsense'));
  await open(page, `${origin}/cars/c1/thermal`);
  assert.deepEqual(await shown(), ['coolant']);
  // another device has its own
  const other = await context.browser().newContext(LAPTOP), p2 = await other.newPage();
  await open(p2, `${origin}/cars/c1/thermal`);
  assert.equal(await p2.locator('.th-panel:visible').count(), 1);
  await other.close();
}));

test('psi at first, bar remembered with the account; temperatures in the person\'s unit', OPTS, () => withPage([], LAPTOP, async ({ page, context, origin }) => {
  await open(page, `${origin}/cars/c1/thermal?screen=refrigerant`);
  assert.equal(await read(page, 'discharge_kpa'), '217.6 psi');
  assert.equal(await read(page, 'discharge_c'), '66.0\u00a0°C');
  assert.ok((await drawn(page, 'refrigerant')).includes('217.6\u2009psi'));
  const saved = page.waitForResponse((r) => r.request().method() === 'PATCH' && /me\/preferences/.test(r.url()));
  await page.getByRole('button', { name: 'bar', exact: true }).click();
  assert.equal((await saved).status(), 200);
  assert.equal(await read(page, 'discharge_kpa'), '15.0 bar');
  await prefs(context, origin, { units: { temperature: 'f' } });
  await open(page, `${origin}/cars/c1/thermal?screen=refrigerant`);
  assert.equal(await read(page, 'discharge_kpa'), '15.0 bar');
  assert.equal(await read(page, 'discharge_c'), '150.8\u00a0°F');
  const t = await drawn(page, 'refrigerant');
  assert.ok(t.includes('15.0\u2009bar') && t.includes('150.8\u2009°F') && !t.some((x) => /psi|°C/.test(x)), t.join('|'));
}));

test('live: a pushed reading shows within a second, in place; the fluids move, and stop when the stream does', OPTS, () => withPage(['--live-now', 'live'], LAPTOP, async ({ page, origin }) => {
  const reads = counted(page);
  await sends(page, origin, { values: { powertrain_pump_rpm: 4000 } });
  await open(page, `${origin}/cars/c1/thermal`);
  assert.match(await page.locator('.th-status').textContent(), /^Live$/);
  await page.waitForFunction(() => document.querySelector('[data-reading="powertrain_pump_rpm"]').textContent.startsWith('4000'));
  const a = await offsets(page);
  await page.waitForTimeout(400);
  assert.notEqual(await offsets(page), a, 'the coolant moves');
  // (the drawing and its flow stay the same elements, and the flow goes on from where it was)
  await page.waitForTimeout(1500);
  await page.evaluate(() => {
    const flow = [...document.querySelectorAll('.th-flow')].find((e) => !e.closest('[display="none"]'));
    window.was = { svg: document.querySelector('.th-svg'), flow, steps: [] };
    const step = () => { window.was.steps.push(Number(flow.getAttribute('stroke-dashoffset'))); requestAnimationFrame(step); };
    step();
  });
  const before = reads(), t = Date.now();
  await sends(page, origin, { values: { powertrain_pump_rpm: 5010 } });
  await shows(page, 'powertrain_pump_rpm', '5010 RPM');
  assert.ok(Date.now() - t < 1500, `shown after ${Date.now() - t} ms`);
  assert.ok((await drawn(page, 'coolant')).includes('5010\u2009RPM'));
  await page.waitForTimeout(3000);
  assert.ok(reads() - before <= 1, `pushed, not read: ${reads() - before} reads`);
  const same = await page.evaluate(() => {
    const { svg, flow, steps } = window.was, moves = steps.slice(1).map((x, i) => x - steps[i]).filter(Boolean);
    // (the flow's offset falls; it goes back up once for each whole pattern)
    return { kept: svg === document.querySelector('.th-svg') && flow.isConnected && !flow.closest('[display="none"]'), moves: moves.length, back: moves.filter((x) => x > 0 && x < 30).length };
  });
  assert.ok(same.kept && same.moves > 20 && same.back === 0, JSON.stringify(same));
  await sends(page, origin, { live: 'stopped' });
  await page.waitForFunction(() => document.querySelector('.th-status').dataset.state === 'still', null, { timeout: 5000 });
  const b = await offsets(page);
  await page.waitForTimeout(400);
  assert.equal(await offsets(page), b, 'still once the stream stopped');
  assert.equal(await read(page, 'powertrain_pump_rpm'), '5010 RPM', 'the last reading stays');
}));

test('a lost event is put right with no blink, and a part that stopped sending is a dash, the Autopilot computer asleep', OPTS, () => withPage(['--live-now', 'live'], LAPTOP, async ({ page, origin }) => {
  await open(page, `${origin}/cars/c1/thermal`);
  await page.waitForTimeout(1200);
  await page.evaluate(() => {
    window.seen = new Set();
    const out = document.querySelector('[data-reading="dcdc_c"]'), status = document.querySelector('.th-status');
    new MutationObserver(() => { window.seen.add(out.textContent); window.seen.add(status.dataset.state); }).observe(document.querySelector('.th-page'), { subtree: true, childList: true, characterData: true, attributes: true });
  });
  await sends(page, origin, { values: { fan_rpm: 1111 }, drop: 1 });
  await shows(page, 'fan_rpm', '1111 RPM');
  // the watching ends at the server: the page notices that nothing comes
  await sends(page, origin, { values: { fan_rpm: 2222 }, forget: true });
  await shows(page, 'fan_rpm', '2222 RPM', 12000);
  const seen = await page.evaluate(() => [...window.seen]);
  assert.ok(seen.includes('live') && !seen.some((x) => /—|still/.test(x)), seen.join('|'));
  await sends(page, origin, { values: { dcdc_c: null, autopilot_c: null } });
  await shows(page, 'dcdc_c', '—No reading');
  assert.equal(await read(page, 'autopilot_c'), 'Asleep', 'its bus sleeps while the car is awake');
  assert.ok((await drawn(page, 'coolant')).includes('Asleep'));
  await open(page, `${origin}/cars/c1/thermal`);
  assert.equal(await read(page, 'autopilot_c'), 'Asleep', 'also on a page opened while it sleeps');
  await sends(page, origin, { live: 'stopped' });
  await shows(page, 'autopilot_c', '—No reading');
}));

test('an uploaded log\'s reading moves nothing while the stream is live', OPTS, () => withPage(['--live-now', 'live'], LAPTOP, async ({ page, origin }) => {
  const old = (value) => ({ value, age_ms: 120_000, live: false });
  await sends(page, origin, { values: { powertrain_pump_rpm: old(4000), battery_pump_rpm: old(4000), fan_rpm: old(900) } });
  await open(page, `${origin}/cars/c1/thermal`);
  assert.match(await read(page, 'powertrain_pump_rpm'), /^4000\sRPM$/);
  assert.match(await page.locator('.th-status').textContent(), /^Live$/);
  const a = await offsets(page);
  await page.waitForTimeout(600);
  assert.equal(await offsets(page), a);
}));

test('without the event stream it is read every second; a server that went away is "Not live" with the age', OPTS, () => withPage(['--live-now', 'live'], LAPTOP, async ({ page, origin }) => {
  await page.route('**/api/v1/events', (r) => r.abort());
  let away = false;
  await page.route(/\/thermal\?watch=1$/, (r) => (away ? r.abort() : r.continue()));
  await open(page, `${origin}/cars/c1/thermal`);
  await sends(page, origin, { values: { fan_rpm: 1111 } });
  await shows(page, 'fan_rpm', '1111 RPM', 4000);
  away = true;
  await page.waitForTimeout(6000);
  assert.equal(await page.locator('.th-status').getAttribute('data-state'), 'live', 'a short gap changes nothing');
  await page.waitForFunction(() => document.querySelector('.th-status').dataset.state === 'still', null, { timeout: 15000 });
  assert.match(await page.locator('.th-status').textContent(), /^Not live\s*Last readings .*(ago|now)/);
  assert.match(await read(page, 'fan_rpm'), /^1111\sRPM$/, 'the last reading stays');
}));

test('opened by its address it reads its readings once; opened from a link that warmed them, it asks again at once', OPTS, () => withPage(['--live-now', 'live'], { ...LAPTOP, serviceWorkers: 'block' }, async ({ page, origin }) => {
  await open(page, `${origin}/help`, 'help');
  const all = [];
  page.on('request', (r) => { const u = new URL(r.url()); if (/^\/api\/.*\/thermal$/.test(u.pathname)) all.push(u.search); });
  // (the answer is held until the page has been built up to it: its other read, /now, went out as it began)
  let began;
  const mounted = new Promise((r) => { began = r; });
  page.on('request', (r) => { if (new URL(r.url()).pathname === '/api/v1/cars/c1/now') began(); });
  await page.route(/\/thermal\?watch=1$/, async (r) => { await mounted; await new Promise((ok) => setTimeout(ok, 1000)); await r.continue(); });
  await open(page, `${origin}/cars/c1/thermal`);
  assert.deepEqual(all, ['?watch=1'], 'the router\'s read is the page\'s');
  await page.unroute(/\/thermal\?watch=1$/);
  // warmed under the pointer, then opened a while after
  await page.locator('.sidebar .nav-link', { hasText: 'Overview' }).click();
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'car');
  await page.waitForTimeout(10_500); // (the page's own first answer is taken as warm for 10 s: until then the link asks nothing)
  all.length = 0;
  const link = page.locator('.sidebar .nav-link', { hasText: 'Thermal' });
  const warmed = page.waitForResponse((r) => new URL(r.url()).pathname === '/api/v1/cars/c1/thermal');
  await link.hover();
  await warmed;
  await page.waitForTimeout(1000);
  assert.equal(all.length, 1);
  await link.click();
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'thermal');
  await page.waitForTimeout(700);
  assert.ok(all.length >= 2 && all.every((q) => q === '?watch=1'), `what changed since was pushed to nobody: ${all}`);
}));

test('left or hidden, the page stops asking', OPTS, () => withPage(['--live-now', 'live'], LAPTOP, async ({ page, origin }) => {
  const reads = counted(page);
  await open(page, `${origin}/cars/c1/thermal`);
  const hide = (on) => page.evaluate((v) => { Object.defineProperty(document, 'hidden', { configurable: true, get: () => v }); document.dispatchEvent(new Event('visibilitychange')); }, on);
  await page.waitForTimeout(1500);
  await hide(true);
  const a = reads();
  await page.waitForTimeout(13_500);
  assert.equal(reads(), a);
  await hide(false);
  await page.waitForTimeout(500);
  assert.equal(reads(), a + 1, 'seen again, it is read at once');
  await page.locator('.sidebar .nav-link', { hasText: 'Overview' }).click();
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'car');
  const b = reads();
  await page.waitForTimeout(13_000);
  assert.equal(reads(), b);
}));

test('the motors\' oil and the fluids: side by side on a computer, one under the other on a phone', OPTS, async () => {
  for (const view of [LAPTOP, PHONE]) await withPage(['--live-now', 'live'], view, async ({ page, context, origin }) => {
    await open(page, `${origin}/cars/c1/thermal`);
    const oil = page.getByRole('region', { name: 'Motor oil' }), fluids = page.getByRole('region', { name: 'Fluids' });
    const cells = () => oil.locator('tbody tr').evaluateAll((l) => l.map((r) => [...r.children].map((c) => c.textContent.replace(/\s/g, ' '))));
    const words = () => fluids.locator('dd').allTextContents();
    assert.deepEqual(await oil.locator('thead th').allTextContents(), ['Front motor', 'Rear motor']);
    const [temp, flow] = await cells();
    assert.deepEqual(temp, ['Temperature', '22.0 °C', '39.0 °C']);
    assert.ok(flow[0] === 'Flow' && flow.slice(1).every((x) => /^\d\.\d L\/min$/.test(x)), flow.join('|'));
    assert.deepEqual(await words(), ['OK', 'OK', 'OK']);
    assert.equal(await oil.locator('.note').isVisible(), false);
    const look = await page.evaluate(() => {
      const b = (s) => document.querySelector(s).getBoundingClientRect(), pic = b('.th-screens'), o = b('.th-oil'), f = b('.th-fluids');
      return { under: o.top >= pic.bottom && f.top >= pic.bottom, beside: f.left >= o.right && Math.abs(f.top - o.top) < 1, below: f.top >= o.bottom && Math.abs(f.left - o.left) < 1, over: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        least: Math.min(...[...document.querySelectorAll('.th-more :is(th, dt, td, .unit, .th-fluid-word)')].filter((e) => e.textContent).map((e) => parseFloat(getComputedStyle(e).fontSize))) };
    });
    assert.ok(look.under && look.over <= 0 && (view === PHONE ? look.below && look.least >= 14 : look.beside), JSON.stringify(look));
    // still working it out, and low on washer fluid: the words change in place
    await sends(page, origin, { values: { front_oil_c: 14, front_oil_sure: false, front_oil_flow_lpm: 0, washer_fluid_ok: false, brake_fluid_ok: null } });
    await page.waitForFunction(() => document.querySelector('[data-fluid="washer_fluid_ok"]').textContent === 'Low', null, { timeout: 5000 });
    assert.deepEqual((await cells()).map((r) => r[1]), ['about 14.0 °C', '0.0 L/min']);
    assert.equal(await oil.locator('.note').textContent(), 'The car is still working out the oil temperature. This takes about 8 minutes after it wakes.');
    assert.deepEqual(await words(), ['OK', '—No reading', 'Low']);
    const colour = (s) => page.locator(s).evaluate((e) => getComputedStyle(e).color);
    assert.notEqual(await colour('[data-fluid="washer_fluid_ok"]'), await colour('[data-fluid="coolant_ok"]'));
    await sends(page, origin, { values: Object.fromEntries(['rear', 'front'].flatMap((m) => ['c', 'sure', 'flow_lpm'].map((k) => [`${m}_oil_${k}`, null]))) });
    await page.waitForFunction(() => document.querySelector('.th-oil .note').textContent === 'Shown while the motors are awake.', null, { timeout: 5000 });
    assert.ok((await cells()).every((r) => r.slice(1).every((x) => x === '—No reading')));
    await prefs(context, origin, { units: { temperature: 'f' } });
    await open(page, `${origin}/cars/c2/thermal`);
    assert.deepEqual([await oil.locator('thead th').allTextContents(), (await cells())[0]], [['Rear motor'], ['Temperature', 'about 57.2 °F']], 'one motor has one column');
  });
});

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

test('a car that never sent any: dashes, neutral valves, grey pipes, no joins and no made-up number', OPTS, () => withPage([], LAPTOP, async ({ page, origin }) => {
  await answers(page, (v, b) => { for (const k in v) v[k] = null; b.at_ms = null; });
  await open(page, `${origin}/cars/c3/thermal?screen=both`);
  const values = await page.locator('[data-reading]').allTextContents();
  assert.ok(values.length >= 30 && values.every((t) => t === '—No reading'), values.join('|'));
  for (const s of ['coolant', 'refrigerant']) {
    const t = await drawn(page, s);
    assert.ok(t.filter((x) => x.startsWith('—')).length >= 7, t.join('|'));
    assert.ok(!t.some((x) => /\d|null|undefined|NaN|Running|Off|Not in use|Bypass|Parallel/.test(x)), t.join('|'));
  }
  assert.deepEqual(await page.locator('.th-valve').evaluateAll((l) => [...new Set(l.map((e) => e.dataset.state))]), ['unknown']);
  assert.equal(await page.locator('.th-live .th-pipe:visible, .th-arrow:visible').count(), 0);
  assert.equal(await page.locator('.th-doing').textContent(), '', 'nothing is said of what it does');
  assert.equal(await offsets(page), '', 'no fluid is drawn');
}));

test('a laptop: the whole drawing in the window, and no word under 10 px', OPTS, () => withPage([], LAPTOP, async ({ page, origin }) => {
  await page.route('**/api/v1/notices*', (r) => r.fulfill({ json: { items: [] } }));
  for (const [s, [width, height]] of [['coolant', [1440, 900]], ['refrigerant', [1440, 900]], ['coolant', [1280, 720]], ['refrigerant', [1100, 700]]]) {
    await page.setViewportSize({ width, height });
    await open(page, `${origin}/cars/c1/thermal?screen=${s}`);
    const r = await page.evaluate(() => {
      const svg = document.querySelector('.th-panel:not([hidden]) .th-svg'), b = svg.getBoundingClientRect();
      // (no words out of their card, nor on each other)
      const out = [];
      for (const g of svg.querySelectorAll('.th-card')) {
        const c = g.querySelector('rect').getBBox(), t = [...g.querySelectorAll('text')].map((e) => [e.textContent, e.getBBox()]).filter(([, x]) => x.width);
        for (const [i, [words, x]] of t.entries()) if (x.x < c.x + 4 || x.x + x.width > c.x + c.width - 4 || t.some(([, y], j) => j > i && x.x < y.x + y.width && y.x < x.x + x.width && x.y + 6 < y.y + y.height && y.y + 6 < x.y + x.height)) out.push(words);
      }
      return { out, layout: svg.dataset.layout, bottom: b.bottom, least: Math.min(...[...svg.querySelectorAll('text, tspan')].map((t) => parseFloat(getComputedStyle(t).fontSize))) * (b.height / svg.viewBox.baseVal.height), over: document.documentElement.scrollWidth - innerWidth };
    });
    assert.ok(r.least >= 10 && r.over <= 0 && !r.out.length, `${s} ${width}: ${JSON.stringify(r)}`);
    if (width >= 1280) assert.ok(r.layout === 'wide' && r.bottom <= height, `${s} ${width}: ${JSON.stringify(r)}`);
  }
}));

test('what the valves do: cabin heat and how the octovalve stands, with the car\'s names on the parts', OPTS, () => withPage(['--live-now', 'live'], LAPTOP, async ({ page, origin }) => {
  await sends(page, origin, { values: { octovalve_deg: 95 } });
  await open(page, `${origin}/cars/c1/thermal?screen=both`);
  assert.equal(await page.locator('.th-doing').textContent(), 'Warming the cabin with heat from the coolant');
  const states = await page.locator('.th-valve').evaluateAll((l) => Object.fromEntries(l.map((e) => [e.querySelector('title').textContent, e.dataset.state])));
  assert.deepEqual(states, { 'CCL Valve': 'open', 'CCR Valve': 'open', 'LCC Valve': 'closed', 'LCC Solenoid': 'closed', 'Evaporator Valve': 'closed', 'Chiller Valve': 'open', 'Recirc Valve': 'closed' });
  const rings = () => page.locator('.th-panel[data-screen="coolant"] .th-live .th-pipe:visible').count();
  assert.equal(await rings(), 1);
  await sends(page, origin, { values: { octovalve_deg: 125 } });
  await page.waitForFunction(() => [...document.querySelectorAll('.th-panel[data-screen="coolant"] text')].some((t) => t.textContent === 'Parallel'), null, { timeout: 5000 });
  assert.equal(await rings(), 2, 'two loops');
  assert.equal(await page.evaluate(() => new Set([...document.querySelectorAll('.th-panel[data-screen="coolant"] .th-flow')].filter((e) => !e.closest('[display="none"]')).map((e) => e.getAttribute('stroke-dasharray').split(' ').length)).size), 2, 'each loop has dashes of its own');
  await sends(page, origin, { values: { octovalve_deg: 40 } });
  await page.waitForFunction(() => [...document.querySelectorAll('.th-panel[data-screen="coolant"] text')].some((t) => t.textContent === 'Unknown position'), null, { timeout: 5000 });
  assert.equal(await rings(), 0, 'no joins that are not known');
}));

test('the order the coolant and the refrigerant take: one arrow on each length of coolant pipe, none in the octovalve, on a computer and a phone', OPTS, async () => {
  for (const view of [LAPTOP, PHONE]) await withPage(['--live-now', 'live'], view, async ({ page, origin }) => {
    const set = (values) => sends(page, origin, { values });
    await set({ octovalve_deg: 95, powertrain_pump_rpm: 3300 });
    await open(page, `${origin}/cars/c1/thermal?screen=both`);
    /** The boxes on screen: the cards by the car's name, the valve's body, the arrows that show and the electronics' rows. */
    const look = () => page.evaluate(() => {
      const box = (e) => { const b = e.getBoundingClientRect(); return { x: b.x + b.width / 2, y: b.y + b.height / 2, l: b.left, r: b.right, t: b.top, b: b.bottom }; };
      const svg = document.querySelector('.th-panel[data-screen="coolant"] .th-svg'), seen = (e) => !e.closest('[display="none"]');
      const cards = Object.fromEntries([...svg.querySelectorAll('.th-card')].map((g) => [g.querySelector('title').textContent, box(g.querySelector('rect'))]));
      const rows = Object.fromEntries([...svg.querySelectorAll('.th-card text')].map((t) => [t.textContent, box(t)]));
      // (the pipes' own arrows: those between the rows of a card are in the card)
      return { cards, rows, valve: box(svg.querySelector('.th-octo > rect')), arrows: [...svg.querySelectorAll('.th-heads .th-arrow')].filter(seen).map(box), inCard: [...svg.querySelectorAll('.th-card .th-arrow')].filter(seen).length,
        grey: [...svg.querySelectorAll('.th-idle .th-pipe')].filter((e) => seen(e) && !e.dataset.tone).map(box) };
    });
    const inside = (a, v) => a.x > v.l && a.x < v.r && a.y > v.t && a.y < v.b;
    const s = await look();
    assert.ok(!s.arrows.some((a) => inside(a, s.valve) || Object.values(s.cards).some((c) => a.l < c.r - 3 && a.r > c.l + 3 && a.t < c.b - 3 && a.b > c.t + 3)), 'no arrow in the valve or over a card');
    assert.equal(s.arrows.length, 3, 'one arrow on each of the three lengths in use');
    assert.ok(s.grey.some((g) => inside(g, s.valve)), 'the bypassed radiator has a grey passage');
    // the coolant comes in beside the DC-DC converter and leaves beside the front inverter
    const far = (row, card) => Math.hypot(view === LAPTOP ? 0 : row.x - card.x, row.y - card.y), near = (card, names) => names.sort((a, b) => far(s.rows[a], card) - far(s.rows[b], card))[0], names = ['DC-DC', 'Charger', 'Rear inverter', 'Front inverter'];
    assert.deepEqual([near(s.cards['PT Loop Inlet'], [...names]), near(s.cards['Coolant Bottle'], [...names])], ['DC-DC', 'Front inverter']);
    assert.equal(s.inCard, 0);
    const until = (f, a) => page.waitForFunction(f, a, { timeout: 5000 });
    await set({ octovalve_deg: 125, powertrain_pump_rpm: 0, coolant_ok: false, lcc_pct: 0, lcc_solenoid: null });
    await until(() => document.querySelector('[data-reading="coolant_ok"]').textContent === 'Low');
    const p = await look();
    assert.equal(p.arrows.length, 2, 'a loop that stands has no arrow');
    assert.equal(p.inCard, 0);
    assert.ok((await drawn(page, 'coolant')).includes('Low'));
    // one of its two valves says nothing: both drawings say so of the condenser
    const lcc = (s2, name) => page.evaluate(([a, b]) => [...document.querySelectorAll(`.th-panel[data-screen="${a}"] .th-card`)].find((g) => g.querySelector('title').textContent === b).lastElementChild.textContent, [s2, name]);
    assert.deepEqual([await lcc('coolant', 'LCC'), await lcc('refrigerant', 'Liquid Cooled Condenser (LCC)')], ['Unknown', 'Unknown']);
    await set({ lcc_solenoid: false });
    await until(() => [...document.querySelectorAll('.th-panel[data-screen="refrigerant"] .th-card text')].filter((t) => t.textContent === 'Not in use').length === 2);
    // every stretch of the refrigerant has arrows that touch no card
    await set({ evaporator_pct: 40, recirc_pct: 30, lcc_pct: 50, lcc_solenoid: true });
    await until(() => ![...document.querySelectorAll('.th-panel[data-screen="refrigerant"] .th-valve')].some((v) => v.dataset.state !== 'open'));
    const hit = await page.evaluate(() => {
      const svg = document.querySelector('.th-panel[data-screen="refrigerant"] .th-svg'), b = (e) => e.getBoundingClientRect();
      const cards = [...svg.querySelectorAll('.th-card rect, .th-valve circle')].map(b), arrows = [...svg.querySelectorAll('.th-heads .th-arrow')].filter((e) => !e.closest('[display="none"]')).map(b);
      return { n: new Set(arrows.map((a) => `${Math.round(a.x)} ${Math.round(a.y)}`)).size, hidden: arrows.filter((a) => cards.some((c) => a.left < c.right - 3 && a.right > c.left + 3 && a.top < c.bottom - 3 && a.bottom > c.top + 3)).length };
    });
    assert.ok(hit.n >= 17 && hit.hidden === 0, JSON.stringify(hit));
  });
});

test('the cabin\'s air: the ways it goes are lit, on a computer and a phone, with the fan, defrost and defog; in words in the list too', OPTS, async () => {
  for (const view of [LAPTOP, PHONE]) await withPage(['--live-now', 'live'], view, async ({ page, origin }) => {
    const set = (values) => sends(page, origin, { values });
    /** The box: how each way is shown, whether it has its arrows and a dash, and the words beside them. */
    const look = () => page.evaluate(() => {
      const box = document.querySelector('.th-panel[data-screen="refrigerant"] .th-card[data-tone="air"]'), seen = (e) => !e.closest('[display="none"]');
      const ways = [...box.querySelectorAll('.th-way')].map((w) => `${w.dataset.way} ${w.dataset.state}${seen(w.querySelector('.th-air')) ? ' air' : ''}${seen(w.querySelector('.th-state')) ? ' —' : ''}`);
      return { shown: seen(box), ways, words: [...box.querySelectorAll('text')].filter((t) => seen(t) && t.textContent && !t.closest('.th-way')).map((t) => t.textContent) };
    });
    const list = async () => Promise.all(['climate_on', 'cabin_air', 'cabin_fan_level', 'defrost'].map((k) => read(page, k)));
    await set({ climate_on: true, cabin_air: 'vents_floor', cabin_fan_level: 7, defrost: 'off' });
    await open(page, `${origin}/cars/c1/thermal?screen=refrigerant`);
    assert.deepEqual(await look(), { shown: true, ways: ['windshield dim', 'vents lit air', 'floor lit air'], words: ['Cabin air', 'Fan 7 of 10'] });
    assert.deepEqual(await list(), ['On', 'Vents and floor', '7 of 10', 'Off']);
    const height = () => page.locator('.th-panel[data-screen="refrigerant"] .th-svg').evaluate((e) => e.getBoundingClientRect().height), before = await height();
    // it fits its place: in the drawing, over no other part, its words in it and not on each other
    const fits = () => page.evaluate(() => {
      const svg = document.querySelector('.th-panel[data-screen="refrigerant"] .th-svg'), box = svg.querySelector('.th-card[data-tone="air"]'), b = (e) => { const r = e.getBoundingClientRect(); return { l: r.left, r: r.right, t: r.top, b: r.bottom, s: e.textContent }; };
      const over = (p, q, by) => p.l < q.r - by && p.r > q.l + by && p.t < q.b - by && p.b > q.t + by, seen = (e) => !e.closest('[display="none"]');
      const c = b(box.querySelector('rect')), s = b(svg), mine = [...box.querySelectorAll('text')].filter((e) => seen(e) && e.textContent), out = [];
      if (c.l < s.l || c.r > s.r || c.t < s.t || c.b > s.b) out.push('out of the drawing');
      for (const e of [...svg.querySelectorAll('.th-card > rect, .th-valve circle, text, .th-heads .th-arrow')]) if (!box.contains(e) && seen(e) && over(c, b(e), 1)) out.push(`over ${e.textContent || e.className.baseVal}`);
      const l = mine.map(b);
      for (const [i, p] of l.entries()) { if (p.l < c.l || p.r > c.r || p.b > c.b + 2) out.push(`${p.s} out of it`); for (const q of l.slice(i + 1)) if (over(p, q, 3)) out.push(`${p.s} over ${q.s}`); }
      if (document.documentElement.scrollWidth > document.documentElement.clientWidth) out.push('sideways');
      return out;
    });
    await set({ cabin_air: 'windshield_vents_floor', cabin_fan_level: 10, defrost: 'defrost' });
    await shows(page, 'defrost', 'Defrost on');
    assert.deepEqual(await look(), { shown: true, ways: ['windshield lit air', 'vents lit air', 'floor lit air'], words: ['Cabin air', 'Defrost on', 'Fan 10 of 10'] });
    assert.deepEqual(await fits(), []);
    await set({ cabin_air: 'windshield_floor', cabin_fan_level: 8, defrost: 'defog' });
    await shows(page, 'defrost', 'Defog on');
    assert.deepEqual(await look(), { shown: true, ways: ['windshield lit air', 'vents dim', 'floor lit air'], words: ['Cabin air', 'Defog on', 'Fan 8 of 10'] });
    assert.equal(await read(page, 'cabin_air'), 'Windshield and floor');
    // off, with what was said before still there
    await set({ climate_on: false, cabin_air: 'floor', cabin_fan_level: 10, defrost: 'defrost' });
    await shows(page, 'climate_on', 'Off');
    assert.deepEqual(await look(), { shown: true, ways: ['windshield dim', 'vents dim', 'floor dim'], words: ['Cabin air', 'Climate off'] });
    assert.deepEqual(await list(), ['Off', 'Off', 'Off', 'Off']);
    // no longer sent: dashes in the same place
    await set({ climate_on: null, cabin_air: null, cabin_fan_level: null, defrost: null });
    await shows(page, 'climate_on', '—No reading');
    assert.deepEqual(await look(), { shown: true, ways: ['windshield unknown —', 'vents unknown —', 'floor unknown —'], words: ['Cabin air', 'Fan —'] });
    assert.deepEqual(await fits(), []);
    assert.equal(await height(), before, 'the drawing keeps its size');
    // a page opened on a car that says nothing of it, or on an older server: no box, and no room left for one
    const bare = async () => { await open(page, `${origin}/cars/c1/thermal?screen=refrigerant`); return { ...await look(), tall: await page.locator('.th-panel[data-screen="refrigerant"] .th-svg').evaluate((e) => e.viewBox.baseVal.height) }; };
    const none = await bare();
    assert.deepEqual([none.shown, none.tall], [false, view === PHONE ? 730 : 566]);
    await answers(page, (v) => { for (const k of ['climate_on', 'cabin_air', 'cabin_fan_level', 'defrost']) delete v[k]; });
    assert.equal((await bare()).shown, false);
  });
});

test('the cabin\'s air of a log keeps its last word, with the age in the list; a car with its climate off says so', OPTS, () => withPage(['--live-now', 'live'], LAPTOP, async ({ page, origin }) => {
  const old = (value) => ({ value, age_ms: 120_000, live: false });
  await sends(page, origin, { values: { climate_on: old(true), cabin_air: old('vents'), cabin_fan_level: old(3), defrost: old('off') } });
  await open(page, `${origin}/cars/c1/thermal?screen=refrigerant`);
  const row = await page.locator('[data-reading="cabin_air"]').evaluate((e) => [e.textContent, e.nextElementSibling.textContent]);
  assert.equal(row[0], 'Vents');
  assert.match(row[1], /2\smin/);
  await open(page, `${origin}/cars/c2/thermal?screen=refrigerant`);
  assert.ok((await drawn(page, 'refrigerant')).includes('Climate off'));
}));

test('long readings with their decimals fit: no words over each other or out of their card', OPTS, async () => {
  for (const view of [LAPTOP, PHONE]) await withPage(['--live-now', 'live'], view, async ({ page, context, origin }) => {
    await prefs(context, origin, { units: { temperature: 'f' } });
    const hot = Object.fromEntries(['powertrain_inlet_c', 'battery_inlet_c', 'outside_c', 'dcdc_c', 'charger_c', 'infotainment_c', 'autopilot_c', 'battery_max_c', 'battery_min_c', 'rear_inverter_c', 'front_inverter_c', 'suction_c', 'discharge_c', 'liquid_c'].map((k) => [k, 48.2]));
    await sends(page, origin, { values: { ...hot, powertrain_flow_lpm: 14.4, battery_flow_lpm: 14.4, powertrain_pump_rpm: 6060, battery_pump_rpm: 5850, fan_rpm: 1840, radiator_w_per_c: 232, compressor_rpm: 8990, suction_kpa: 1600, discharge_kpa: 2400, liquid_kpa: 2400 } });
    await open(page, `${origin}/cars/c1/thermal?screen=both`);
    const bad = await page.evaluate(() => [...document.querySelectorAll('.th-svg')].flatMap((svg) => {
      const b = (e) => { const r = e.getBoundingClientRect(); return { l: r.left, r: r.right, t: r.top, b: r.bottom, s: e.textContent }; };
      const all = [...svg.querySelectorAll('text')].filter((e) => !e.closest('[display="none"]') && e.textContent), l = all.map(b), out = [];
      // (a line's box is taller than its letters)
      l.forEach((p, i) => l.slice(i + 1).forEach((q) => { if (p.l < q.r && p.r > q.l && p.t + 4 < q.b - 4 && p.b - 4 > q.t + 4) out.push(`${p.s} over ${q.s}`); }));
      for (const g of svg.querySelectorAll('.th-card')) { const c = b(g.querySelector('rect')); for (const e of g.querySelectorAll('text')) { const x = b(e); if (!e.closest('[display="none"]') && x.s && (x.l < c.l || x.r > c.r)) out.push(`${x.s} out of its card`); } }
      return out;
    }));
    assert.deepEqual(bad, []);
  });
});

test('the list is folded on a computer, for the eye alone', OPTS, () => withPage([], LAPTOP, async ({ page, origin }) => {
  await open(page, `${origin}/cars/c1/thermal`);
  const folded = () => page.locator('.th-panel:visible .th-list .kv').evaluate((e) => e.classList.contains('sr-only') && e.getBoundingClientRect().height <= 1);
  assert.equal(await folded(), true);
  await page.getByRole('button', { name: 'Show all readings: coolant loops' }).click();
  assert.equal(await folded(), false);
  await page.getByRole('button', { name: 'Hide all readings: coolant loops' }).click();
  assert.equal(await folded(), true);
}));

test('a phone: an upright drawing with readable words, the list open under it, nothing sideways; turned, it fits again', OPTS, () => withPage([], PHONE, async ({ page, context, origin }) => {
  await prefs(context, origin, { units: { temperature: 'f' } });
  for (const s of ['coolant', 'refrigerant', 'both']) {
    await open(page, `${origin}/cars/c1/thermal?screen=${s}`);
    const r = await page.evaluate(() => {
      const svg = document.querySelector('.th-panel:not([hidden]) .th-svg'), list = document.querySelector('.th-panel:not([hidden]) .th-list .kv'), b = svg.getBoundingClientRect(), v = svg.viewBox.baseVal;
      // (no words that stick out of the drawing)
      const out = [...svg.querySelectorAll('text')].filter((t) => { const x = t.getBBox(); return x.width && (x.x < 0 || x.x + x.width > v.width); }).map((t) => t.textContent);
      // (nor out of their card)
      for (const t of svg.querySelectorAll('.th-card > text')) { const x = t.getBBox(), c = t.parentNode.querySelector('rect').getBBox(); if (x.width && (x.x < c.x + 4 || x.x + x.width > c.x + c.width - 4)) out.push(t.textContent); }
      return { layout: svg.dataset.layout, over: document.documentElement.scrollWidth - document.documentElement.clientWidth, scale: b.width / v.width, out, open: !list.classList.contains('sr-only'), under: list.getBoundingClientRect().top >= b.bottom };
    });
    assert.ok(r.layout === 'tall' && r.over <= 0 && r.scale >= 0.98 && !r.out.length && r.open && r.under, `${s}: ${JSON.stringify(r)}`);
  }
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.waitForFunction(() => [...document.querySelectorAll('.th-svg')].every((e) => e.dataset.layout === 'wide'), null, { timeout: 5000 });
}));
