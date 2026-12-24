// Software and Timeline: an update known only between two readings (TeslaFi's history: the last poll with the old
// version, the first one with the new), in Chromium on the dev server with made-up rows. It is dated by the first
// reading of the new version, says "between X and Y" and that how long it took is not known, and speaks of no
// fingerprints; an imported TeslaMate update beside it still shows its own length.
// An update that changed no module says so above the cards of those that did, with the modules not read since.
// Run: node --test ui/tools/software-between.test.js. Skipped when Playwright is not installed.
'use strict';

const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const SKIP = !playwright && 'Playwright is not installed';

function devServer(extra) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'),
      '--port', '0', ...extra], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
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
  server = await devServer(['--freeze-clock']);
});
after(async () => {
  await browser?.close();
  await server?.stop();
});

const MIN = 60000, HOUR = 60 * MIN, DAY = 24 * HOUR;
const NOW = 1794850200000; // the dev server's frozen clock (2026-11-16T17:30:00Z)
const SEEN = NOW - 10 * DAY, LAST = SEEN - 40 * DAY, EARLIER = LAST - 20 * DAY;

/** A page of its own; body(page) runs on it, and no script error may happen meanwhile. */
async function withPage(body) {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: 'en-US', timezoneId: 'America/Los_Angeles', serviceWorkers: 'block' });
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  try {
    await body(page);
    assert.deepEqual(errors, []);
  } finally { await context.close(); }
}
const ready = (page, id) => page.waitForFunction((x) => document.documentElement.dataset.ready === x, id, { timeout: 30000 });

test('Software: a TeslaFi row says between which dates it was installed, not how long it took', { skip: SKIP, timeout: 90000 }, () => withPage(async (page) => {
  await page.route((u) => u.pathname === '/api/v1/cars/c1/updates', async (route) => {
    const res = await route.fetch(), json = await res.json();
    const row = (id, site, over) => ({
      ...json.items[0], id, car: 'c1', detected_by: site, version_source: site, version_others: [], build_id: null, changed_modules: [], changes: [],
      named_by: null, between_ms: null, readings_gap: false, charges: 0, full_pack_kwh: null, source: site, sources: [site], ...over,
    });
    json.items = [
      row('9001', 'teslafi', { version: '2025.32.7', start_ms: LAST, end_ms: SEEN, changed_ms: SEEN, duration_ms: null, between_ms: [LAST, SEEN], since_previous_ms: 60 * DAY - 27 * MIN, until_ms: null }),
      row('9002', 'teslamate', { version: '2025.28.3', start_ms: EARLIER, end_ms: EARLIER + 27 * MIN, changed_ms: EARLIER, duration_ms: 27 * MIN, since_previous_ms: null, until_ms: SEEN }),
    ];
    json.next = null;
    json.summary = { ...json.summary, count: 2, median_gap_ms: 60 * DAY - 27 * MIN, last_update: { id: '9001', start_ms: LAST, end_ms: SEEN, changed_ms: SEEN, version: '2025.32.7', version_source: 'teslafi' } };
    await route.fulfill({ response: res, json });
  });
  await page.goto(`${server.origin}/cars/c1/software?preset=all`);
  await ready(page, 'software');
  const row = (v) => page.locator('.sw-table tbody tr', { hasText: v }).first();
  await row('2025.32.7').waitFor();
  const cell = (v, label) => row(v).locator(`td[data-label="${label}"]`);

  const started = await cell('2025.32.7', 'Started').innerText();
  assert.match(started, /Nov 6, 2026/, 'dated by the first reading of the new version');
  assert.match(started, /between Sep 27, 2026 and Nov 6, 2026/);
  assert.match(await cell('2025.32.7', 'Took').innerText(), /not known\s*seen /);
  const html = await row('2025.32.7').innerHTML();
  assert.doesNotMatch(html, /fingerprint/i);
  assert.match(html, /TeslaFi's history last had the old version/);

  assert.match(await cell('2025.28.3', 'Took').innerText(), /27\s*min/);
  assert.doesNotMatch(await cell('2025.28.3', 'Started').innerText(), /between/);
}));

test('Software: an update that changed no module says so, and which modules were not read since', { skip: SKIP, timeout: 90000 }, () => withPage(async (page) => {
  const AT = NOW - 2 * HOUR, OLD = NOW - 30 * DAY, FIRST = NOW - 60 * DAY;
  let mods = null;
  const span = (hex, first_seen_ms, last_seen_ms) => ({ hex, first_seen_ms, last_seen_ms });
  const module = (id, name, ...history) => ({ id, name, can_id: 769, fields: [{ field: `${id}_appCrc`, bits: 32, ...history.at(-1), history }] });
  await page.route((u) => u.pathname === '/api/v1/cars/c1/firmware', (route) => route.fulfill({ json: { car: 'c1', time_zone: 'UTC', updated_ms: NOW, updates: 0, bridge_hints: { count: 0, last_ms: null }, modules: mods } }));
  await page.route((u) => u.pathname === '/api/v1/cars/c1/updates', async (route) => {
    const res = await route.fetch(), json = await res.json();
    const row = (id, version, at) => ({ ...json.items[0], id, car: 'c1', detected_by: 'tesla_api', version, version_source: 'tesla_api', version_others: [], build_id: null, changed_modules: [], changes: [],
      named_by: null, between_ms: null, readings_gap: false, start_ms: at - 2 * MIN, end_ms: at, changed_ms: at, duration_ms: null, until_ms: null, charges: 0, full_pack_kwh: null });
    // (the second one came before the first fingerprint: nothing is known of it)
    json.items = [row('9011', '2026.38.4', AT), row('9012', '2025.20.1', FIRST - 10 * DAY)];
    json.next = null;
    await route.fulfill({ response: res, json });
  });
  const lines = async (list) => {
    mods = list;
    await page.goto(`${server.origin}/cars/c1/software?preset=all`);
    await ready(page, 'software');
    assert.equal(await page.locator('#fingerprint-updates').isVisible(), await page.locator('.sw-fp-same p').count() > 0);
    return page.locator('.sw-fp-same p').allInnerTexts();
  };
  const body = module('vcfront', 'Front body controller', span('0a11', FIRST, OLD), span('0b22', OLD + MIN, NOW));
  const rear = (last) => module('dir', 'Rear drive unit', span('0c33', FIRST, last));
  const front = (last) => module('dif', 'Front drive unit', span('0d44', FIRST, last));

  assert.deepEqual(await lines([body, rear(NOW), front(NOW), { id: 'bms', name: 'Battery management', can_id: 768, fields: [] }]), ['2026.38.4 (Mon, Nov 16, 2026): no module changed.']);
  assert.deepEqual(await lines([body, rear(AT - 10 * MIN), front(AT - 10 * MIN)]),
    ['2026.38.4 (Mon, Nov 16, 2026): no module change seen yet. Not read since: the rear drive unit and the front drive unit.']);
  // one changed as it installed, or none read since: nothing is said
  assert.deepEqual(await lines([body, module('dir', 'Rear drive unit', span('0c33', FIRST, AT - 9 * MIN), span('0e55', AT - 8 * MIN, NOW))]), []);
  assert.deepEqual(await lines([rear(AT - 10 * MIN)]), []);
}));

test('Software: an install the fingerprints found weeks late shows the date another source gave', { skip: SKIP, timeout: 90000 }, () => withPage(async (page) => {
  await page.route((u) => u.pathname === '/api/v1/cars/c1/updates', async (route) => {
    const res = await route.fetch(), json = await res.json();
    const at = LAST + 8 * DAY;
    json.items = [{
      ...json.items[0], id: '9003', car: 'c1', detected_by: 'fingerprint', version: '2025.32.7', version_source: 'teslamate', version_others: [], named_by: 'auto',
      changed_modules: ['bms'], changes: [{ module: 'bms', module_name: 'Battery', field: 'BMS_appCrc', old: '0a11', new: '0b22' }],
      start_ms: at, end_ms: at + 25 * MIN, changed_ms: at, duration_ms: 25 * MIN, since_previous_ms: null, until_ms: null,
      between_ms: [LAST, SEEN], readings_gap: true, dated_by: 'teslamate', charges: 0, full_pack_kwh: null,
    }];
    json.next = null;
    await route.fulfill({ response: res, json });
  });
  await page.goto(`${server.origin}/cars/c1/software?preset=all`);
  await ready(page, 'software');
  const row = page.locator('.sw-table tbody tr', { hasText: '2025.32.7' }).first();
  await row.waitFor();
  assert.match(await row.locator('td[data-label="Started"]').innerText(), /Oct 5, 2026/);
  assert.match(await row.locator('td[data-label="Took"]').innerText(), /25\s*min/);
  assert.match(await page.locator('#fingerprint-updates').innerText(), /TeslaMate's history has this install .*Oct 5, 2026[\s\S]*first seen .*Nov 6, 2026/);
}));

test('Timeline: an update known only between two readings is a moment that says so', { skip: SKIP, timeout: 90000 }, () => withPage(async (page) => {
  const src = { source: 'teslafi', sources: ['teslafi'], source_label: 'TeslaFi', ref: null };
  const items = [{
    id: `update:${SEEN}`, kind: 'update', start_ms: SEEN, end_ms: SEEN, duration_ms: 0, version: '2025.32.7', version_source: 'teslafi', flags: { between_ms: [LAST, SEEN] }, ...src,
  }];
  await page.route(/\/api\/v1\/cars\/c1\/timeline\?/, (route) => route.fulfill({ json: { car: 'c1', time_zone: 'America/Los_Angeles', items, next: null } }));
  await page.goto(`${server.origin}/cars/c1/timeline?from=${SEEN - DAY}&to=${SEEN + DAY}`);
  await ready(page, 'timeline');
  const row = page.locator('.tl-rows .tl-item:not(.tl-skel)').first();
  assert.match(await row.locator('.detail').first().innerText(), /installed some time between .+ and .+/);
  assert.equal((await row.locator('.tl-dur').innerText()).trim(), '', 'no length');
  assert.doesNotMatch(await row.innerText(), /fingerprint/i);
}));
