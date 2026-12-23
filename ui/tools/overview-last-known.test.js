// The Overview of a car that an import alone knows (no newest values, `last_known` of GET /cars/{car}/now) in Chromium
// on the dev API server: its last known battery %, range, odometer, place and time are shown as last known, never as
// live, and give way to the car's own values once there are any. A car with nothing at all stays blank. Made-up data.
// Run: node --test ui/tools/overview-last-known.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

function devServer() {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'), '--port', '0', '--freeze-clock'],
      { cwd: path.dirname(UI_DIR), stdio: ['ignore', 'pipe', 'ignore'] });
    let out = '';
    const timer = setTimeout(() => { child.kill('SIGKILL'); reject(new Error('no dev server in 60 s')); }, 60000);
    child.stdout.on('data', (d) => {
      out += d;
      const m = /listening on (http:\/\/\S+?)\/?\s/.exec(out);
      if (m) { clearTimeout(timer); resolve({ origin: m[1], stop: () => new Promise((r) => { child.once('exit', r); child.kill('SIGTERM'); }) }); }
    });
  });
}

// a live stream the test speaks on (window.__say)
function ownStream() {
  window.EventSource = class extends EventTarget {
    constructor() { super(); window.__es = this; setTimeout(() => this.dispatchEvent(new Event('open')), 0); }
    close() { /* nothing to close */ }
  };
  window.__say = (type, data) => window.__es.dispatchEvent(new MessageEvent(type, { data: JSON.stringify(data) }));
}

const END = Date.UTC(2025, 2, 4, 18, 30);
const SOURCES = [{ kind: 'import', site: 'teslamate', label: 'Imported from TeslaMate' }];
const pair = (value, at_ms = END, sources = SOURCES) => ({ value, at_ms, sources });
const EMPTY = { car: 'c1', time_zone: 'UTC', state: 'unknown', since_ms: null, here_since_ms: null, at_ms: null, received_ms: null, smo_received_ms: null, delay_s: null,
  stale: true, inputs: [], buses: [], driving: false, soc_pct: null, usable_soc_pct: null, range_km: null, odometer_km: null, location: null, flags: {}, charge: {}, live: null, last_known: null };
const LAST = { at_ms: END, sources: SOURCES, soc_pct: pair(64), range_km: pair(250), odometer_km: pair(5000),
  location: { lat: pair(-30.5), lon: pair(-140.5), accuracy_m: null, elevation_m: null, heading_deg: null, place: { id: 'p1', name: 'Made-up harbour' }, address: null } };

async function withOverview(now, body) {
  const server = await devServer();
  const browser = await playwright.chromium.launch();
  try {
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: 'block' });
    await context.route(/^https?:\/\/(?!127\.0\.0\.1)/, (r) => r.abort());
    const page = await context.newPage(), errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    await page.addInitScript(ownStream);
    await page.route((u) => u.pathname === '/api/v1/cars/c1/now', (route) => route.fulfill({ json: now }));
    await page.goto(`${server.origin}/cars/c1`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 });
    await body(page);
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
    await server.stop();
  }
}
const RUN = { skip: !playwright && 'Playwright is not installed', timeout: 120000 };
const words = (page, sel) => page.locator(sel).first().innerText();

test('the Overview of a car only an import knows shows what is last known of it, as last known', RUN, () => withOverview({ ...EMPTY, last_known: LAST }, async (page) => {
  assert.match(await words(page, '.now-head'), /Last known: .*2025.*Imported from TeslaMate/s);
  const gauge = await words(page, '.gauge-panel');
  assert.match(gauge, /64/);
  assert.match(gauge, /last known/);
  assert.doesNotMatch(gauge, /Unknown since/);
  assert.equal(await page.locator('.gauge-wrap.gauge--stale').count(), 1, 'drawn as an old value');
  assert.match(await words(page, '.place-card'), /Made-up harbour/);
  assert.doesNotMatch(await words(page, '.map-panel'), /No position recorded yet/);
  assert.match(await words(page, '.now-panels'), /Odometer/);
  const live = page.locator('.now-live');
  assert.match(await live.innerText(), /^Not live/);

  // the same word again on the stream changes nothing; a value of the car's own takes its place
  await page.evaluate((now) => window.__say('now', { car: 'c1', now }), { ...EMPTY, last_known: LAST });
  await page.waitForTimeout(1500);
  assert.match(await words(page, '.gauge-panel'), /64/);
  const at = Date.UTC(2026, 10, 16, 17, 29), smo = [{ kind: 'smo', label: 'Data from SMO' }];
  await page.evaluate((now) => window.__say('now', { car: 'c1', now }), { ...EMPTY, state: 'parked', since_ms: at, at_ms: at, received_ms: at, stale: false, soc_pct: pair(41, at, smo) });
  await page.waitForFunction(() => /41/.test(document.querySelector('.gauge-panel').innerText), null, { timeout: 10000 });
  assert.match(await words(page, '.gauge-panel'), /Parked since/);
  assert.doesNotMatch(await words(page, '.now-head'), /Last known|Imported from/);
  assert.doesNotMatch(await words(page, '.place-card'), /Made-up harbour/);
}));

test('a car with no data at all still says so', RUN, () => withOverview(EMPTY, async (page) => {
  assert.match(await words(page, '.now-head'), /Unknown since —/);
  await page.locator('.map-panel').getByText('No position recorded yet.').waitFor({ timeout: 10000 });
  assert.match(await words(page, '.stale-banner'), /No data for now/);
}));
