// The Battery page of every built-in pack (Instrument; the others are archived) in Chromium on the dev API server, with an answer of `/battery` the made-up
// cars do not give: a capacity that reads above the value when new (the server then answers no loss, full health
// and the note `reading_above_new`), and logged charges of no known kind (`lifetime.unknown_kwh`). Every pack says
// why no loss is shown, and shows the charges of no known kind as their own part of the energy into the pack,
// not as AC. Without them the page says neither.
// Its list of parked spells starts with 20 of them and loads the rest as its box is scrolled to its end.
// Run: node --test ui/tools/battery-figures.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const { BUILTIN_PACKS } = require('./builtin-packs');
const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

function devServer(pack) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', pack),
      '--port', '0', '--freeze-clock'], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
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

const ABOVE = /reads above the value when new/i;
const UNKNOWN = /kind not known/i;

/** The Battery page's text once it is ready and `wanted` (or nothing more) has been drawn. */
async function batteryText(context, origin, car, change, wanted) {
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  if (change) {
    await page.route((u) => u.pathname === `/api/v1/cars/${car}/battery`, async (route) => {
      const res = await route.fetch();
      if (res.status() === 304) return route.fulfill({ response: res }); // (an unchanged answer, 304, has no body: the page keeps the one it has, this test's)
      const body = await res.json();
      change(body);
      await route.fulfill({ response: res, json: body });
    });
  }
  await page.goto(`${origin}/cars/${encodeURIComponent(car)}/battery`);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'battery', null, { timeout: 30000 });
  if (wanted.length) {
    await page.waitForFunction((res) => res.every((r) => new RegExp(r, 'i').test(document.body.innerText)), wanted.map((r) => r.source), { timeout: 20000 });
  } else {
    await page.waitForLoadState('networkidle', { timeout: 20000 });
  }
  const text = await page.evaluate(() => document.body.innerText);
  assert.deepEqual(errors, []);
  await page.close();
  return text;
}

for (const pack of BUILTIN_PACKS) {
  test(`${pack}: Battery says why no loss is shown, and shows charges of no known kind as their own part`, { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const cars = await (await context.request.get(`${server.origin}/api/v1/cars`)).json();
      const car = (cars.items || cars)[0].id;

      // as the made-up car is: a loss, every charge AC or DC
      const plain = await batteryText(context, server.origin, car, null, []);
      assert.doesNotMatch(plain, ABOVE);
      assert.doesNotMatch(plain, UNKNOWN);

      const text = await batteryText(context, server.origin, car, (b) => {
        Object.assign(b.capacity, { difference_kwh: -4, degradation_pct: 0, health_pct: 100 });
        b.notes = [...(b.notes || []), 'reading_above_new'];
        b.lifetime.unknown_kwh = 4321;
        b.lifetime.charged_kwh += 4321;
      }, [ABOVE, UNKNOWN]);
      assert.match(text, ABOVE);
      assert.match(text, UNKNOWN);
      // the energy of those charges is on the page (4,321 kWh, or 4.32 MWh, however the pack writes it)
      assert.match(text.replace(/[\s,.\u00a0\u202f]/g, ''), /432/, 'the energy of the charges of no known kind');
      await context.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });
}

for (const pack of BUILTIN_PACKS) {
  test(`${pack}: Battery's parked spells come a first page at a time, and the rest as their box is scrolled to its end`, { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: 'block' });
      const api = `${server.origin}/api/v1/cars/c1/parked`;
      const newest = (await (await context.request.get(`${api}?limit=60`)).json()).items;
      assert.equal(newest.length, 60, 'the made-up car has more than two pages of spells');
      const page = await context.newPage();
      const errors = [], asked = [];
      page.on('pageerror', (e) => errors.push(e.message));
      page.on('request', (r) => { const u = new URL(r.url()); if (u.pathname === '/api/v1/cars/c1/parked') asked.push(u); });
      // a period of about 50 spells
      await page.goto(`${server.origin}/cars/c1/battery?from=${newest[49].start_ms}&to=${newest[0].start_ms}`);
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'battery', null, { timeout: 30000 });
      assert.equal(asked.length, 1, `one read of the spells before the page is ready: ${asked.map((u) => u.search).join(' ')}`);
      const all = new URL(asked[0]);
      all.searchParams.set('limit', '500');
      const total = (await (await context.request.get(all.href)).json()).items.length;
      assert.ok(total > 40, `a list of three pages: ${total}`);
      const rows = page.locator('.vd-table .tbl-box tbody tr');
      assert.equal(await rows.count(), 20, 'the first page');
      assert.match(await page.locator('.vd-table .tbl-count').innerText(), /^20 shown$/);
      const until = Date.now() + 30000;
      while (await rows.count() < total && Date.now() < until) {
        await page.locator('.vd-table .tbl-box').evaluate((e) => { e.scrollTop = e.scrollHeight; });
        await page.waitForTimeout(50);
      }
      assert.equal(await rows.count(), total, 'every spell, once');
      await page.waitForFunction((n) => document.querySelector('.vd-table .tbl-count').textContent === `${n} rows`, total, { timeout: 5000 });
      assert.deepEqual(errors, []);
      await context.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });
}

const NOW = 1794850200000, DAY = 86400000; // the dev server's frozen clock (2026-11-16T17:30:00Z)

// Before the page's own scripts: a live stream the test speaks on (window.__say)
function ownStream() {
  window.EventSource = class extends EventTarget {
    constructor() { super(); window.__es = this; setTimeout(() => this.dispatchEvent(new Event('open')), 0); }
    close() { /* nothing to close */ }
  };
  window.__say = (type, data) => window.__es.dispatchEvent(new MessageEvent(type, { data: JSON.stringify(data) }));
}

/** Battery of c1 with the answers of `change` ({ end of the path: (body) => void }) and a live stream of the test's own;
 * `routes(page)` before it opens. No script error may happen while `body(page)` runs. */
async function withBattery(change, body, routes = async () => {}) {
  const browser = await playwright.chromium.launch();
  const server = await devServer('instrument');
  try {
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: 'block' });
    const page = await context.newPage();
    const errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    await page.addInitScript(ownStream);
    for (const [end, fn] of Object.entries(change)) {
      await page.route((u) => u.pathname.startsWith('/api/v1/') && u.pathname.endsWith(end), async (route) => {
        const { 'if-none-match': _, ...headers } = route.request().headers(); // (whole, never a 304)
        const res = await route.fetch({ headers });
        const b = await res.json();
        fn(b);
        await route.fulfill({ json: b }).catch(() => {});
      });
    }
    await routes(page);
    await page.goto(`${server.origin}/cars/c1/battery`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'battery', null, { timeout: 30000 });
    await body(page);
    assert.deepEqual(errors, []);
    await context.close();
  } finally {
    await server.stop();
    await browser.close();
  }
}
const skipPage = { skip: !playwright && 'Playwright is not installed', timeout: 180000 };
const pair = (value, at_ms) => ({ value, at_ms, sources: [{ kind: 'smo', label: 'SMO' }] });
const pack = (more) => (b) => {
  Object.assign(b.capacity, { usable_kwh: 75, buffer_kwh: 3.5 }, more);
  Object.assign(b, { energy_now_kwh: 60.1, as_of_ms: NOW - 3 * 3600000 });
  b.band = { ...(b.band || {}), charge_limit_pct: 80 };
};
const notCharging = (b) => { if (b.charge) Object.assign(b.charge, { to_full_kwh: null, to_full_kwh_basis: null }); };
const nowCard = (page) => page.evaluate(() => ({
  side: document.querySelector('.bat-now-side').innerText,
  toGo: [...document.querySelectorAll('.bat-now .kv-row')].find((r) => /still to the charge limit/.test(r.innerText)).querySelector('dd').innerText,
  asOf: [...document.querySelectorAll('.battery-page span')].map((s) => s.textContent).find((t) => /^Pack readings as of/.test(t)),
}));

test('Battery: the buffer the car keeps back is not usable energy, in the first answer and after a live event', skipPage, () => withBattery({ '/cars/c1/battery': pack(), '/cars/c1/now': notCharging }, async (page) => {
  const a = await nowCard(page);
  assert.match(a.side, /56\.6/);
  assert.match(a.side, /of 75(\.0)?\s?kWh usable when full/);
  assert.match(a.toGo, /^3\.4\s?kWh/);
  await page.evaluate((d) => window.__say('now', d), { car: 'c1', now: { at_ms: NOW, energy_remaining_kwh: pair(59.1, NOW) } });
  await page.waitForFunction(() => /55\.6/.test(document.querySelector('.bat-now-side').innerText), null, { timeout: 10000 });
  const b = await nowCard(page);
  assert.match(b.toGo, /^4\.4\s?kWh/);
  assert.notEqual(b.asOf, a.asOf, 'the time of the readings moves with them');
  // while it charges the car's own figure goes first
  await page.evaluate((d) => window.__say('now', d), { car: 'c1', now: { at_ms: NOW, charge: { to_full_kwh: pair(5.2, NOW), to_full_kwh_basis: 'can' } } });
  await page.waitForFunction(() => /5\.2\s?kWh/.test(document.querySelector('.bat-now .kv').innerText), null, { timeout: 10000 });
}));

test('Battery: with no known buffer the reading is not called usable and nothing is worked out from it', skipPage, () => withBattery({ '/cars/c1/battery': pack({ buffer_kwh: null }), '/cars/c1/now': notCharging }, async (page) => {
  const a = await nowCard(page);
  assert.match(a.side, /60\.1/);
  assert.match(a.side, /Energy in the pack now/i);
  assert.doesNotMatch(a.side, /usable/i);
  assert.equal(a.toGo.trim(), '—');
}));

test('Battery: a hidden line and a kept brick outlive a live refresh', skipPage, () => withBattery({}, async (page) => {
  const chip = page.locator('.bat-cl .legend-chip', { hasText: 'Moving median' });
  const brick = page.locator('.pk-b[data-n="7"]');
  await chip.click();
  await brick.click();
  await page.evaluate(() => { window.__old = document.querySelector('.battery-page'); window.__say('rows', { car: 'c1', kinds: ['drives', 'charges', 'states', 'visits'], from_ms: 1, to_ms: 2 }); });
  await page.waitForFunction(() => !window.__old.isConnected, null, { timeout: 60000 });
  assert.equal(await chip.getAttribute('aria-pressed'), 'false');
  assert.equal(await brick.getAttribute('aria-pressed'), 'true');
  await page.locator('.chart--cl').scrollIntoViewIfNeeded();
  await page.waitForFunction(() => document.querySelector('.chart--cl').__smPlot?.u, null, { timeout: 20000 });
  assert.deepEqual(await page.evaluate(() => document.querySelector('.chart--cl').__smPlot.u.series.map((s) => s.show !== false)), [true, true, true, false, true, true, true]);
}));

test('Battery: the last press of a chart control wins, and one that fails says so', skipPage, async () => {
  let letGo, fail = false;
  const gate = new Promise((r) => { letGo = r; });
  await withBattery({}, async (page) => {
    const seg = page.locator('.bat-pr .seg-btn'), day = seg.filter({ hasText: 'Day' }), week = seg.filter({ hasText: 'Week' });
    const says = (word) => page.waitForFunction((w) => document.querySelector('.bat-pr .pr-slot').innerText.includes(`Each point is one ${w} bucket`), word, { timeout: 20000 });
    await day.click();
    await week.click();
    await says('week');
    const late = page.waitForResponse((r) => /projected-range\?.*bucket=day/.test(r.url()), { timeout: 20000 });
    letGo();
    await late;
    await page.waitForTimeout(500);
    await says('week');
    fail = true;
    await seg.filter({ hasText: 'Auto' }).click(); // (kept from the first drawing, or read again and refused)
    await day.click();
    await page.locator('.bat-pr .pr-slot [role="alert"]').waitFor({ timeout: 30000 });
    assert.equal(await day.getAttribute('aria-pressed'), 'true', 'the pressed one is the one that failed');
    fail = false;
    await page.locator('.bat-pr .pr-slot [role="alert"] button').first().click();
    await says('day');
  }, async (page) => {
    await page.route((u) => u.pathname.endsWith('/projected-range') && u.searchParams.get('bucket') === 'day', async (route) => {
      if (fail) return route.fulfill({ status: 500, json: { error: { code: 'internal', message: 'Made to fail.' } } });
      const { 'if-none-match': _, ...headers } = route.request().headers();
      const res = await route.fetch({ headers });
      // (never kept by the page, so that the next press asks again)
      const all = { 'content-type': 'application/json', 'cache-control': 'no-store' };
      const text = await res.text();
      await gate;
      return route.fulfill({ status: 200, headers: all, body: text }).catch(() => {});
    });
  });
});

test('Battery: a car with no usable % has no line, key or word of it', skipPage, () => withBattery({ '/projected-range': (b) => { b.values.full_range_usable_km = b.values.full_range_usable_km.map(() => null); } }, async (page) => {
  const text = await page.locator('.bat-pr').innerText();
  assert.match(text, /From battery %/);
  assert.doesNotMatch(text, /usable %/i);
}));

test('Battery: the trend starts at the pack in the car now', skipPage, () => withBattery({ '/cars/c1/battery': (b) => { b.pack = { replaced_ms: NOW - 200 * DAY, source: 'owner' }; } }, async (page) => {
  await page.locator('.chart--cap').scrollIntoViewIfNeeded();
  await page.waitForFunction(() => document.querySelector('.chart--cap').__smPlot?.u, null, { timeout: 20000 });
  const [xs, trend] = await page.evaluate(() => { const d = document.querySelector('.chart--cap').__smPlot.u.data; return [[...d[0]], [...d[3]]]; });
  const from = xs.filter((x, i) => trend[i] != null);
  assert.ok(from.length > 2 && xs[0] < (NOW - 200 * DAY) / 1000, 'readings on both sides');
  assert.ok(Math.min(...from) >= (NOW - 200 * DAY) / 1000, 'the line covers the new pack only');
}));

test('Battery: with no health, trend or chemistry known, none is drawn or explained', skipPage, () => withBattery({
  '/cars/c1/battery': (b) => { b.capacity.health_pct = null; b.chemistry = { value: null, source: 'detected', confidence: null, evidence: null }; b.lifetime.regen_kwh = null; },
  '/battery/capacity': (b) => { b.trend = { slope_kwh_per_10000_km: null, projection: null }; },
}, async (page) => {
  await page.locator('.chart--cap').scrollIntoViewIfNeeded();
  await page.waitForFunction(() => document.querySelector('.chart--cap').__smPlot?.u, null, { timeout: 20000 });
  assert.equal(await page.evaluate(() => [...document.querySelector('.chart--cap').__smPlot.u.data[3]].some((v) => v != null)), false, 'no line');
  assert.deepEqual((await page.locator('.cap-chart-slot .chart-label .key').allInnerTexts()).filter((t) => /Trend/.test(t)), [], 'and no key of it');
  assert.equal(await page.locator('.cap-ring .ring-fill').count(), 0);
  assert.equal((await page.locator('.cap-ring-val').innerText()).trim(), '—');
  assert.match(await page.locator('.bat-ref').textContent(), /Chemistry: not known\./);
  assert.match(await page.locator('.acdc-bar').getAttribute('aria-label'), /Regen braking not known/);
  // the parked spells' own CSV button stands after their count, as in every table
  const [count, csv] = [await page.locator('.vd-table .tbl-count').boundingBox(), await page.locator('.vd-table .vd-csv').boundingBox()];
  assert.ok(csv.x >= count.x + count.width, `CSV at ${csv.x}, the count ends at ${count.x + count.width}`);
}));

for (const [source, readings, words, not] of [
  ['owner', 0, /range stands for, typed in Car settings\./, /pack readings\. Used/],
  ['imported', 0, /range stands for, from an import\./, /pack readings\. Used/],
  ['energy_and_range', 120, /range stands for, from 120 pack readings\./, /typed in Car settings|from an import\./],
]) {
  test(`Battery: the range factor says where it is from (${source}), and a car with no place marked as home how to mark one`, skipPage, () => withBattery({
    '/cars/c1/efficiency': (b) => { Object.assign(b.factor, { source, readings }); },
    '/cars/c1/parked': (b) => { Object.assign(b.summary, { cost: null, cost_missing: 'no_home_place' }); },
  }, async (page) => {
    const factor = await page.locator('.bat-cap .metric', { hasText: 'Energy per distance of range' }).innerText();
    assert.match(factor, words);
    assert.doesNotMatch(factor, not);
    const cost = page.locator('.vd-summary .metric', { hasText: 'What it cost' });
    assert.match(await cost.innerText(), /No place is marked as home/i);
    assert.match(await cost.innerText(), /set its kind to Home/);
    assert.equal(await cost.getByRole('link', { name: 'Places' }).getAttribute('href'), '/places');
  }));
}

test('Battery: too few believable readings are said so, with no health figure', skipPage, () => withBattery({
  '/cars/c1/battery': (b) => {
    Object.assign(b.capacity, { basis: null, usable_basis: null, full_pack_kwh: null, usable_kwh: null, readings: 0, difference_kwh: null, degradation_pct: null, health_pct: null });
    b.notes = [...(b.notes || []), 'too_few_readings'];
  },
}, async (page) => {
  assert.equal((await page.locator('.cap-ring-val').innerText()).trim(), '—');
  assert.equal((await page.locator('.cap-ring-sub').innerText()).trim(), 'Not enough data');
  assert.match(await page.locator('.bat-cap').textContent(), /not enough data for a health figure yet/);
}));

test('Battery: the lifetime totals and the parked spells say what is known', skipPage, () => withBattery({
  '/cars/c1/battery': (b) => { Object.assign(b.lifetime, { basis: 'logged charges and drives', regen_kwh: null, standing_kwh: null, discharged_kwh: null }); },
  '/totals': (b) => { b.grid_coverage_pct = 50; },
  '/cars/c1/parked': (b) => {
    const spell = (i, p) => Object.assign(b.items[i], { cold: false, awake_reasons: [], asleep_ms: 0, awake_ms: 0, awake_vehicle_bus_only_ms: 0, unknown_ms: 0 }, p);
    if (b.items.length < 4) return;
    spell(0, { awake_vehicle_bus_only_ms: 600000 });
    spell(1, { unknown_ms: b.items[1].duration_ms });
    spell(2, { asleep_ms: b.items[2].duration_ms });
    spell(3, { asleep_ms: 1000, unknown_ms: b.items[3].duration_ms - 1000, moved_unlogged: true, energy_kwh: null, energy_method: null });
    Object.assign(b.summary, { hours: 41, cost: null, cost_missing: 'energy_unknown' });
  },
}, async (page) => {
  const life = await page.locator('.bat-life').innerText();
  assert.doesNotMatch(life, /own lifetime counters/);
  assert.match(life, /logged charges and drives/);
  assert.match(life, /known for 50\s?% of charges/);
  assert.doesNotMatch(life, /% of energy/);
  const why = await page.locator('.vd-table tbody .why-cell').allInnerTexts();
  assert.deepEqual(why.slice(0, 4).map((t) => t.trim()), ['No reason sent', 'No log', 'Slept throughout', 'Slept, part of it with no log']);
  // (one the car drove in with no log says so, and only that one)
  const lost = await page.locator('.vd-table tbody tr').allInnerTexts();
  assert.deepEqual(lost.slice(0, 4).map((t) => /drove without a log/.test(t)), [false, false, false, true]);
  // (the hours are those the energy was measured over, not all the time parked)
  const spells = await page.locator('.vd-summary .metric', { hasText: 'Parked spells' }).innerHTML();
  assert.match(spells, /the energy is known for 41 h/);
  const cost = await page.locator('.vd-summary .metric', { hasText: 'What it cost' }).innerText();
  assert.match(cost, /not known/i);
  assert.doesNotMatch(cost, /home price/i);
}));
