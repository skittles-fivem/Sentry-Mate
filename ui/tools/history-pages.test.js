// The pages of a car's past in Chromium on the dev server with made-up data: what Timeline, Trip and Travel do with a
// long list, a long period and an answer that fails.
// - the activity CSV of Timeline and Trip has every drive of a long period with its own times, not the strip's answer;
// - Timeline leaves a page alone when rows changed outside its period, and keeps the entries loaded when they changed
//   inside it, in one read, also when Back was drawn from answers that turn out changed; a failed "Show older entries"
//   keeps the list and asks for the same page again;
// - Trip offers every saved trip; Travel blames the number of drives only when that is the reason.
// Run: node --test ui/tools/history-pages.test.js. Skipped when Playwright is not installed.
'use strict';

const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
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

const HOUR = 3600000, DAY = 24 * HOUR;
const NOW = 1794850200000; // the dev server's frozen clock (2026-11-16T17:30:00Z)

/** A page of its own; body({ page }) runs on it, and no script error may happen meanwhile. */
async function withPage(body) {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: 'en-US', timezoneId: 'America/Los_Angeles', acceptDownloads: true, serviceWorkers: 'block' });
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  try {
    await body(page);
    assert.deepEqual(errors, []);
  } finally { await context.close(); }
}
const ready = (page, id) => page.waitForFunction((x) => document.documentElement.dataset.ready === x, id, { timeout: 30000 });

for (const id of ['timeline', 'trip']) {
  test(`${id}: the activity CSV of 30 days has every short drive with its own times`, { skip: SKIP, timeout: 90000 }, () => withPage(async (page) => {
    const from = NOW - 30 * DAY;
    const url = `${server.origin}/api/v1/cars/c1/activity?from_ms=${from}&to_ms=${NOW}`;
    const drivesOf = async (u) => (await (await page.request.get(u)).json()).items.filter((s) => s.kind === 'driving');
    const all = await drivesOf(`${url}&full=1`), strip = await drivesOf(url);
    assert.ok(all.length > strip.length, `the strip's answer is folded: ${strip.length} of ${all.length} drives`);

    await page.goto(`${server.origin}/cars/c1/${id}?from=${from}&to=${NOW}`);
    await ready(page, id);
    const panel = page.locator('.panel', { has: page.getByRole('heading', { name: 'What the car did' }) });
    const [dl] = await Promise.all([page.waitForEvent('download', { timeout: 15000 }), panel.locator('.csv-btn').click()]);
    const lines = fs.readFileSync(await dl.path(), 'utf8').replace('\ufeff', '').split('\r\n').filter(Boolean);
    const head = lines[0].split(',');
    const [at, to] = [head.indexOf('Start'), head.indexOf('End')];
    const got = lines.slice(1).map((l) => l.split(',')).filter((c) => c.includes('Driving')).map((c) => [Date.parse(c[at]), Date.parse(c[to])]);
    // (the file's times are whole seconds)
    const sec = (ms) => Math.floor(ms / 1000) * 1000;
    assert.deepEqual(got.map(([a, b]) => [sec(a), sec(b)]), all.map((s) => [sec(s.start_ms), sec(s.end_ms)]));
  }));
}

test('Travel, Statistics and Charges leave a sold car out until it is asked for', { skip: SKIP, timeout: 240000 }, () => withPage(async (page) => {
  const cars = (await (await page.request.get(`${server.origin}/api/v1/cars?limit=200`)).json()).items;
  const sold = cars.filter((c) => c.sold), kept = cars.filter((c) => !c.sold);
  assert.ok(sold.length && kept.length > 1, 'the made-up fleet has a sold car');
  const read = { travel: '/visits/summary', statistics: '/statistics', charges: '/charges' };
  for (const id of ['travel', 'statistics', 'charges']) {
    const asked = [];
    const on = (r) => { const u = new URL(r.url()); if (u.pathname === `/api/v1${read[id]}`) asked.push(u.searchParams.get('cars')); };
    page.on('request', on);
    const eyebrow = async () => (await page.locator('.page-head').first().innerText()).toLowerCase();
    await page.goto(`${server.origin}/${id}?preset=30d`);
    await ready(page, id);
    assert.deepEqual([...new Set(asked)], ['current'], `${id}: the first read and the page ask in the same words`);
    assert.ok((await eyebrow()).includes(`${kept.length} cars, sold ones left out`), `${id}: ${await eyebrow()}`);
    // the sold ones too: a pick of its own, kept in the address
    asked.length = 0;
    await page.locator('button[title*="this page covers"], button[title*="Which cars"]').first().click();
    await page.getByRole('button', { name: 'Sold ones too' }).click();
    await page.waitForFunction((x) => new URLSearchParams(location.search).get('cars') === 'all' && document.documentElement.dataset.ready === x, id, { timeout: 30000 });
    assert.deepEqual([...new Set(asked)], ['all'], id);
    assert.ok((await eyebrow()).includes(`all ${cars.length} cars`), `${id}: ${await eyebrow()}`);
    page.off('request', on);
  }
}));

test('Travel says which figures its filters narrow, and over how many AC charges the efficiency is', { skip: SKIP, timeout: 90000 }, () => withPage(async (page) => {
  await page.goto(`${server.origin}/travel?preset=30d`);
  await ready(page, 'travel');
  const s = await (await page.request.get(`${server.origin}/api/v1/visits/summary?cars=current&from_ms=${NOW - 30 * DAY}&to_ms=${NOW}`)).json();
  const text = await page.locator('.tv-page').innerText();
  assert.match(text, /Distance, energy, efficiency and cost are of every drive and charge/);
  assert.doesNotMatch(text, /narrow every figure/);
  assert.ok(s.efficiency.charges_counted > 1);
  assert.match(text, new RegExp(`over ${s.efficiency.charges_counted} AC charges that know both`));
}));

test('Charges: a rebuild that takes long is said to run, is followed to its end, and one car that fails stops no other', { skip: SKIP, timeout: 120000 }, () => withPage(async (page) => {
  const rows = (await (await page.request.get(`${server.origin}/api/v1/charges?cars=current&limit=2`)).json()).items;
  const gap = (car) => ({ ...rows[0], car, id: `${rows[0].id}-${car}`, flags: { ...rows[0].flags, gap_ms: 60000 } });
  // the second car is only on the list's later rows
  await page.route((u) => u.pathname === '/api/v1/charges' && u.searchParams.get('flags') === 'gap,in_progress', (route) => {
    const all = new URL(route.request().url()).searchParams.get('limit') === '500';
    return route.fulfill({ json: { items: all ? [gap('c1'), gap('c2')] : [gap('c1')], next: all ? null : 'more' } });
  });
  const asked = [];
  let pending = true, health = 0;
  await page.route(/\/cars\/c\d+\/rebuild$/, (route) => {
    const car = /cars\/(c\d+)/.exec(route.request().url())[1];
    asked.push(car);
    return car === 'c1' ? route.fulfill({ status: 500, json: { error: { code: 'rebuild_failed', message: 'The rebuild failed.' } } })
      : route.fulfill({ json: { car, status: 'running', logs_read: 1, logs_total: 9, took_ms: null } });
  });
  await page.route(/\/cars\/c2\/health/, (route) => { health += 1; return route.fulfill({ json: { rebuild_pending: pending } }); });
  await page.goto(`${server.origin}/charges?preset=30d`);
  await ready(page, 'charges');
  const btn = page.getByRole('button', { name: 'Rebuild the period' });
  await btn.scrollIntoViewIfNeeded();
  await page.locator('.missing-table a').first().waitFor({ timeout: 15000 });
  await btn.click();
  await page.getByText(/goes on by itself/).first().waitFor({ timeout: 10000 });
  assert.deepEqual(asked, ['c1', 'c2'], 'each car of the whole list, also after one that failed');
  assert.equal(await btn.isDisabled(), true);
  assert.equal(await page.getByText(/^Rebuilt from/).count(), 0, 'nothing says it is done');
  pending = false;
  await page.getByText(/The rebuild is over/).first().waitFor({ timeout: 15000 });
  assert.ok(health >= 1);
}));

test('Charges: a number below 0 in a filter is no filter', { skip: SKIP, timeout: 90000 }, () => withPage(async (page) => {
  const refused = [], asked = [];
  page.on('response', (r) => { if (r.status() >= 400) refused.push(r.url()); });
  page.on('request', (r) => { if (/\/charges\?/.test(r.url()) && r.url().includes('/api/')) asked.push(new URL(r.url()).searchParams); });
  await page.goto(`${server.origin}/charges?preset=30d&min_cost=-5&min_dur=-1`);
  await ready(page, 'charges');
  await page.getByLabel('Shortest charging time (minutes)').fill('-3');
  await page.waitForTimeout(1200);
  assert.deepEqual(refused, []);
  assert.ok(asked.length && asked.every((q) => !q.has('min_cost') && !q.has('min_duration_min')));
  // and one above the most the server takes is sent as the most
  asked.length = 0;
  await page.getByLabel('Shortest charging time (minutes)').fill('999999999');
  await page.getByLabel('Lowest cost').fill('99999999999');
  await page.waitForTimeout(1200);
  assert.deepEqual(refused, []);
  assert.ok(asked.some((q) => q.get('min_duration_min') === '1000000' && q.get('min_cost') === '1000000000'), asked.map(String).join('\n'));
  await page.getByLabel('Shortest charging time (minutes)').fill('');
  await page.getByLabel('Lowest cost').fill('');
  await page.waitForTimeout(1200);
  // the place takes what width is left in the table
  assert.ok(await page.locator('.charges-table .col-place.col-grow').count() > 0);
}));

test('a CSV that cannot be read says so and leaves the button for another try', { skip: SKIP, timeout: 90000 }, () => withPage(async (page) => {
  await page.route(/\/activity\?.*full=1/, (route) => route.fulfill({ status: 503, json: { error: { code: 'busy', message: 'Busy.' } } }));
  await page.goto(`${server.origin}/cars/c1/timeline?preset=7d`);
  await ready(page, 'timeline');
  const button = page.locator('.tl-panel .csv-btn');
  await button.click();
  await page.locator('.flash-note[data-kind="error"]', { hasText: 'The CSV could not be made.' }).waitFor({ timeout: 15000 });
  assert.equal(await button.getAttribute('aria-busy'), null);
}));

/* ---------- Timeline's list: 230 made-up drives, one an hour, in a period that ended 5 days ago */
const FROM = NOW - 15 * DAY, TO = NOW - 5 * DAY;
const ROWS = Array.from({ length: 230 }, (_, i) => {
  const start = TO - (i + 1) * HOUR;
  return { id: `drive:${start}`, kind: 'drive', start_ms: start, end_ms: start + 20 * 60000, duration_ms: 20 * 60000, start: { label: 'Home' }, end: { label: 'Work' }, ref: null, distance_km: 10, source: 'smo', sources: ['smo'], source_label: 'SMO' };
});

// Before the page's own scripts: a live stream the test speaks on (window.__rows), and what the page does with an event
// is known at once: the wait before it builds itself again (2 s) is noted and cut short.
function ownStream() {
  let dispatching = null;
  const real = window.setTimeout;
  window.setTimeout = (f, ms, ...a) => {
    if (dispatching && ms === 2000) { dispatching.push(ms); return real(f, 0, ...a); }
    return real(f, ms, ...a);
  };
  window.EventSource = class extends EventTarget {
    constructor() { super(); window.__es = this; real(() => this.dispatchEvent(new Event('open')), 0); }
    close() { /* nothing to close */ }
  };
  // a `rows` event; answers whether the page is going to build itself again
  window.__rows = (data) => {
    dispatching = [];
    window.__es.dispatchEvent(new MessageEvent('rows', { data: JSON.stringify(data) }));
    const n = dispatching.length;
    dispatching = null;
    return n > 0;
  };
}

/** Timeline over ROWS; calls: every page asked for by its offset, limits: and by its size; fail: how many next answers are a 503. */
async function openList(page) {
  const asked = { calls: [], limits: [], fail: 0 };
  await page.addInitScript(ownStream);
  await page.route(/\/api\/v1\/cars\/c1\/timeline\?/, async (route) => {
    const q = new URL(route.request().url()).searchParams;
    const at = Number((q.get('after') || 'p0').slice(1)), n = Number(q.get('limit'));
    asked.calls.push(at); asked.limits.push(n);
    if (asked.fail > 0) { asked.fail--; await route.fulfill({ status: 503, json: { error: { code: 'busy', message: 'Busy.' } } }); return; }
    await route.fulfill({ json: { car: 'c1', time_zone: 'America/Los_Angeles', items: ROWS.slice(at, at + n), next: at + n < ROWS.length ? `p${at + n}` : null } });
  });
  await page.goto(`${server.origin}/cars/c1/timeline?from=${FROM}&to=${TO}`);
  await ready(page, 'timeline');
  return asked;
}
const entries = (page) => page.locator('.tl-rows .tl-item:not(.tl-skel)').count();
const entriesAre = (page, n) => page.waitForFunction((x) => document.querySelectorAll('.tl-rows .tl-item:not(.tl-skel)').length === x, n, { timeout: 30000 });
const older = (page) => page.getByRole('button', { name: 'Show older entries' });

test('Timeline: live rows outside the period change nothing, rows inside it keep the entries loaded', { skip: SKIP, timeout: 90000 }, () => withPage(async (page) => {
  const asked = await openList(page);
  for (const n of [100, 150]) { await older(page).click(); await entriesAre(page, n); }
  const rows = (from_ms, to_ms) => page.evaluate((d) => window.__rows(d), { car: 'c1', kinds: ['drives', 'states'], from_ms, to_ms });

  assert.equal(await rows(NOW - HOUR, NOW), false, 'a log of today is nothing to a period that is over');
  assert.equal(await rows(FROM - 2 * DAY, FROM), false, 'nor is one that ends where it starts');
  assert.deepEqual(asked.calls, [0, 50, 100]);

  await page.evaluate(() => { window.__old = document.querySelector('.tl-list'); });
  assert.equal(await rows(TO - 2 * DAY, TO - DAY), true, 'a change inside the period builds the page again');
  await page.waitForFunction(() => !window.__old.isConnected, null, { timeout: 30000 });
  assert.equal(await entries(page), 150, 'with every entry that was loaded');
  assert.deepEqual([asked.calls.slice(3), asked.limits.slice(3)], [[0], [150]], 'in one read');
  await older(page).click();
  await entriesAre(page, 200);
  assert.equal(asked.limits.at(-1), 50, 'the next press asks for one page');

  // another visit starts at the newest entries again
  await page.reload();
  await ready(page, 'timeline');
  assert.equal(await entries(page), 50);
}));

test('Timeline: Back on answers that turn out changed keeps the entries loaded, also once it is built again', { skip: SKIP, timeout: 90000 }, () => withPage(async (page) => {
  const asked = await openList(page);
  for (const n of [100, 150]) { await older(page).click(); await entriesAre(page, n); }
  await page.evaluate(() => { const a = document.createElement('a'); a.href = '/help'; document.querySelector('main').append(a); a.click(); });
  await ready(page, 'help');
  // the states come once the page is drawn from the ones kept, and are others: it is built again
  let letGo;
  const gate = new Promise((r) => { letGo = r; });
  await page.route((u) => u.pathname === '/api/v1/cars/c1/states', async (route) => {
    const { 'if-none-match': _, ...headers } = route.request().headers(); // (whole, never a 304)
    const res = await route.fetch({ headers });
    const body = await res.json();
    body.share_pct = { ...body.share_pct, asleep: 12.5 };
    await gate;
    await route.fulfill({ json: body }).catch(() => {}); // (the page may have left it)
  });
  await page.goBack();
  await ready(page, 'timeline');
  assert.equal(await entries(page), 150, 'as many as before');
  await page.evaluate(() => { window.__old = document.querySelector('.tl-list'); });
  letGo();
  await page.waitForFunction(() => !window.__old.isConnected, null, { timeout: 30000 });
  assert.equal(await entries(page), 150, 'and after it was built again');
  assert.deepEqual([asked.calls.slice(3), asked.limits.slice(3)], [[0, 0], [150, 150]]);
}));

test('Logbook: Back keeps the order, the search and the place in the list', { skip: SKIP, timeout: 90000 }, () => withPage(async (page) => {
  await page.goto(`${server.origin}/cars/c1/logbook?preset=all`);
  await ready(page, 'logbook');
  const read = (k, v) => page.waitForResponse((r) => { const u = new URL(r.url()); return u.pathname.endsWith('/cars/c1/logbook') && u.searchParams.get(k) === v; }, { timeout: 15000 });
  const box = page.locator('.lb-table .vl-box'), drawn = () => page.waitForSelector('.lb-table tbody tr[data-vl-row]:not(.tbl-skel)', { timeout: 15000 });
  await Promise.all([read('q', 'a'), page.locator('.lb-table .vl-search').fill('a')]);
  await Promise.all([read('sort', 'from'), page.locator('.lb-table th button:has-text("From")').click()]);
  await drawn();
  await box.evaluate((b) => { b.scrollTop = 1000; });
  assert.equal(await box.evaluate((b) => b.scrollTop), 1000, 'the made-up logbook is long enough');
  await page.evaluate(() => { const a = document.createElement('a'); a.href = '/help'; document.querySelector('main').append(a); a.click(); });
  await ready(page, 'help');
  await page.goBack();
  await ready(page, 'logbook');
  await page.waitForFunction(() => Math.abs(document.querySelector('.lb-table .vl-box').scrollTop - 1000) <= 2, null, { timeout: 15000 });
  await drawn();
  assert.equal(await page.locator('.lb-table .vl-search').inputValue(), 'a');
  assert.equal(await page.locator('.lb-table th:has-text("From")').getAttribute('aria-sort'), 'ascending');
}));

test('Timeline: a failed "Show older entries" keeps the list, and the next press goes on where it stopped', { skip: SKIP, timeout: 90000 }, () => withPage(async (page) => {
  const asked = await openList(page);
  for (const n of [100, 150]) { await older(page).click(); await entriesAre(page, n); }
  asked.fail = 1;
  await older(page).click();
  const error = page.locator('.tl-rows .list-foot [role="alert"]');
  await error.waitFor({ timeout: 15000 });
  assert.match(await error.innerText(), /Older entries could not be loaded/);
  assert.equal(await entries(page), 150, 'the entries on screen stay');
  await older(page).click();
  await entriesAre(page, 200);
  assert.equal(await error.isVisible(), false);
  assert.deepEqual(asked.calls, [0, 50, 100, 150, 150]);
  const days = await page.locator('.tl-rows .day-head').allInnerTexts();
  assert.equal(new Set(days).size, days.length, 'each day has one heading');
}));

test('Trip: every saved trip is offered, and the oldest of 130 can be renamed and removed', { skip: SKIP, timeout: 90000 }, () => withPage(async (page) => {
  const trips = Array.from({ length: 130 }, (_, i) => ({ id: `t${i}`, car: 'c1', name: `Trip ${i}`, from_ms: NOW - (i + 2) * DAY, to_ms: NOW - (i + 1) * DAY }));
  // (pages of 100, whatever is asked for: a list goes on while there is a next)
  await page.route(/\/api\/v1\/trips\?/, (route) => {
    const at = Number((new URL(route.request().url()).searchParams.get('after') || 'p0').slice(1));
    return route.fulfill({ json: { items: trips.slice(at, at + 100), next: at + 100 < trips.length ? `p${at + 100}` : null } });
  });
  const oldest = trips[129];
  await page.goto(`${server.origin}/cars/c1/trip?from=${oldest.from_ms}&to=${oldest.to_ms}`);
  await ready(page, 'trip');
  const menu = page.getByLabel('Open a saved trip');
  assert.equal(await menu.locator('option').count(), 131, 'the 130 trips and the menu\'s own line');
  assert.equal(await menu.locator('option').first().textContent(), 'Saved trips (130)');
  assert.equal(await menu.inputValue(), oldest.id);
  assert.equal(await page.locator('.trip-window').getByRole('button', { name: 'Rename' }).count(), 1);
  assert.equal(await page.locator('.trip-window').getByRole('button', { name: 'Remove' }).count(), 1);
}));

for (const [what, answer, want] of [
  ['a busy server', { status: 503, json: { error: { code: 'busy', message: 'Busy.' } } }, /^The route could not be loaded\. Busy\./],
  ['too many drives', { status: 400, json: { error: { code: 'bad_input', message: 'Check the fields.', fields: { max_points: 'too few for the drives of the period' } } } }, /too many drives for one map/],
]) {
  test(`Travel: the route that could not be loaded says why: ${what}`, { skip: SKIP, timeout: 90000 }, () => withPage(async (page) => {
    await page.route(/\/api\/v1\/tracks\?/, (route) => route.fulfill(answer));
    await page.goto(`${server.origin}/travel?preset=7d`);
    const read = page.locator('.tv-route-read', { hasText: 'The route could not be loaded' });
    await read.waitFor({ timeout: 30000 });
    assert.match(await read.innerText(), want);
    if (answer.status !== 400) assert.doesNotMatch(await read.innerText(), /too many drives/);
  }));
}

test('Timeline: an update found from fingerprints says when it was, not how long, and a parked row that gained energy did not use it', { skip: SKIP, timeout: 90000 }, () => withPage(async (page) => {
  const t = TO - DAY, src = { source: 'smo', sources: ['smo'], source_label: 'SMO', ref: null };
  const items = [
    { id: `update:${t}`, kind: 'update', start_ms: t, end_ms: t + 9 * HOUR, duration_ms: 9 * HOUR, detected_by: 'fingerprint', version: null, changed_modules: ['bms'], ...src },
    { id: `parked:${t - 5 * HOUR}`, kind: 'parked', start_ms: t - 5 * HOUR, end_ms: t, duration_ms: 5 * HOUR, start: { label: 'Home' }, parked_ms: { asleep: 5 * HOUR }, energy_delta_kwh: 0.4, energy_basis: 'measured', ...src },
    { id: `parked:${t - 9 * HOUR}`, kind: 'parked', start_ms: t - 9 * HOUR, end_ms: t - 6 * HOUR, duration_ms: 3 * HOUR, start: { label: 'Home' }, parked_ms: { asleep: 3 * HOUR }, energy_delta_kwh: -0.6, energy_basis: 'measured', ...src },
  ];
  await page.route(/\/api\/v1\/cars\/c1\/timeline\?/, (route) => route.fulfill({ json: { car: 'c1', time_zone: 'America/Los_Angeles', items, next: null } }));
  await page.goto(`${server.origin}/cars/c1/timeline?from=${FROM}&to=${TO}`);
  await ready(page, 'timeline');
  const row = (n) => page.locator('.tl-rows .tl-item:not(.tl-skel)').nth(n);
  assert.match(await row(0).locator('.detail').innerText(), /some time between .+ and .+/);
  assert.equal((await row(0).locator('.tl-dur').innerText()).trim(), '', 'no length');
  assert.match(await row(1).locator('.detail').innerText(), /more in the pack/);
  assert.doesNotMatch(await row(1).locator('.detail').innerText(), /used/);
  assert.match(await row(2).locator('.detail').innerText(), /0\.60\skWh used/); // (under 1 kWh: two decimals, on every page)
}));

test('A drive with no position at either end is named once: never as two dashes with an arrow', { skip: SKIP, timeout: 120000 }, () => withPage(async (page) => {
  const list = (await (await page.request.get(`${server.origin}/api/v1/cars/c1/drives?limit=25`)).json()).items.filter((d) => d.end_ms != null && !d.flags?.in_progress);
  const [none, half] = list;
  const nowhere = { lat: null, lon: null, place: null, address: { short: null }, label: null };
  let going = false; // (the first one as still under way)
  // the first drive with neither end, the second with no start, in every answer that has them
  const blank = (v) => {
    if (Array.isArray(v)) { v.forEach(blank); return v; }
    if (!v || typeof v !== 'object') return v;
    if (v.start && typeof v.start === 'object' && v.start_ms != null) {
      if (v.start_ms === none.start_ms) { v.start = { ...nowhere }; v.end = { ...nowhere }; }
      if (going && v.start_ms === none.start_ms) { v.end_ms = null; v.flags = { ...v.flags, in_progress: true }; }
      if (v.start_ms === half.start_ms) v.start = { ...nowhere };
    }
    Object.values(v).forEach(blank);
    return v;
  };
  await page.route(/\/api\/v1\/cars\/c1\/(drives|timeline)/, async (route) => {
    const response = await route.fetch();
    if (!/json/.test(response.headers()['content-type'] || '')) { await route.fulfill({ response }); return; }
    await route.fulfill({ response, json: blank(await response.json()) });
  });
  const clean = (s) => s.replace(/\s+/g, ' ').trim();
  const span = `from=${half.start_ms - HOUR}&to=${none.end_ms + HOUR}`;

  await page.goto(`${server.origin}/cars/c1/drives?${span}`);
  await ready(page, 'drives');
  const route = (d) => page.locator('.drives-table tr', { has: page.locator(`a.main[href*="${d.id}"]`) }).locator('.col-route .cell-text');
  assert.equal(clean(await route(none).innerText()), 'Place not known');
  assert.match(clean(await route(half).innerText()), /^Place not known → [^—]+$/);

  await page.goto(`${server.origin}/cars/c1/drives/${none.id}`);
  await ready(page, 'drive');
  assert.equal(clean(await page.locator('.page-head h1').innerText()), 'Place not known');
  assert.deepEqual((await page.locator('.route-end b').allInnerTexts()).map(clean), ['Place not known', 'Place not known']);
  going = true;
  await page.reload();
  await ready(page, 'drive');
  assert.match(clean(await page.locator('.page-head h1').innerText()), /^Place not known → driving now/, 'one under way has no end yet');
  going = false;

  await page.goto(`${server.origin}/cars/c1/timeline?${span}`);
  await ready(page, 'timeline');
  const titles = (await page.locator('.tl-rows .tl-item:not(.tl-skel)').allInnerTexts()).map(clean).filter((t) => t.includes('Place not known'));
  assert.equal(titles.length, 2, titles.join(' | '));
  assert.equal(titles.filter((t) => /Place not known →/.test(t)).length, 1, titles.join(' | '));
}));

test('Charges: a chosen place that is not on the page of places read is still named as chosen', { skip: SKIP, timeout: 90000 }, () => withPage(async (page) => {
  await page.route((u) => u.pathname === '/api/v1/places', (route) => route.fulfill({ json: { items: [{ id: 'p1', name: 'Home', lat: 34, lon: -118, kind: 'home', radius_m: 100, counts: { charges: 3 } }], next: null } }));
  await page.goto(`${server.origin}/cars/c1/charges?places=p9999`);
  await ready(page, 'charges');
  const btn = page.locator('[data-cover~="charges.filter.geofence"]').first();
  assert.match(await btn.innerText(), /The place in the link/);
  assert.doesNotMatch(await btn.innerText(), /Any place/);
}));

test('Travel: stops with no known town are named so, never "null", and are no city of their country', { skip: SKIP, timeout: 90000 }, () => withPage(async (page) => {
  await page.route((u) => u.pathname === '/api/v1/visits/cities', async (route) => {
    const res = await route.fetch(), json = await res.json();
    for (const x of json.items || []) Object.assign(x, { label: null, locality: null });
    await route.fulfill({ response: res, json });
  });
  await page.goto(`${server.origin}/travel?preset=30d`);
  await ready(page, 'travel');
  assert.ok(await page.locator('.tv-city-btn', { hasText: 'No known town' }).count() > 0, 'the row of the cities table');
  const counts = await page.locator('.tv-page td[data-label="Cities"]').allInnerTexts();
  assert.ok(counts.length > 0 && counts.every((t) => t.trim() === '—'), `the countries' number of cities: ${counts.join()}`);
  assert.equal(await page.locator('.tv-page [title*="null"]').count(), 0);
  assert.doesNotMatch(await page.locator('.tv-page').innerText(), /\bnull\b/);
}));

test('Travel: a stop in another time zone than the page says which, and a car has one colour on every page', { skip: SKIP, timeout: 90000 }, () => withPage(async (page) => {
  // (the two newest stops are one of each car, whatever the made-up days hold)
  await page.route((u) => u.pathname === '/api/v1/visits', async (route) => {
    const res = await route.fetch(), json = await res.json();
    Object.assign(json.items[0], { car: 'c2', time_zone: 'America/Chicago' });
    Object.assign(json.items[1], { car: 'c1', time_zone: 'America/Los_Angeles' });
    await route.fulfill({ response: res, json });
  });
  await page.goto(`${server.origin}/travel?preset=30d`);
  await ready(page, 'travel');
  const stops = page.locator('.tv-tbl', { hasText: 'Recent stops' }).locator('tbody tr');
  assert.match(await stops.filter({ hasText: 'Maple' }).first().innerText(), /[AP]M CST/);
  assert.doesNotMatch(await stops.filter({ hasText: 'Comet' }).first().innerText(), /[AP]M [CP]ST/);
  const got = await page.evaluate(async () => {
    const { carColors } = await import('/core/fmt.js');
    const list = (ids, o) => Object.fromEntries(carColors(ids, o));
    return { some: list(['c3', 'c1']), other: list(['c1', 'c2', 'c3'], { warm: false }), many: [...carColors(['c6', 'c5', 'c4', 'c3', 'c2', 'c1']).values()] };
  });
  assert.equal(got.some.c1, got.other.c1);
  assert.equal(got.some.c3, got.other.c3);
  assert.equal(new Set(Object.values(got.other)).size, 3);
  assert.equal(new Set(got.many).size, 6, `each its own while there are enough: ${got.many.join()}`);
}));

test('Statistics: a minute of unknown time is never 100% recorded', { skip: SKIP, timeout: 90000 }, () => withPage(async (page) => {
  await page.route((u) => u.pathname === '/api/v1/cars/c1/statistics', async (route) => {
    const res = await route.fetch(), json = await res.json();
    for (const x of json.items || []) Object.assign(x.completeness, { recorded_pct: 99.99, unknown_ms: 60000 });
    await route.fulfill({ response: res, json });
  });
  await page.goto(`${server.origin}/cars/c1/statistics?preset=year`);
  await ready(page, 'statistics');
  const value = page.locator('.st-totals .metric', { has: page.locator('.metric-label', { hasText: /^Data recorded$/ }) }).locator('.metric-value');
  assert.match(await value.textContent(), /^\s*99\.9\s*%/);
}));

test('Places: with none saved the page says so once, and the map does not blame the filters', { skip: SKIP, timeout: 90000 }, () => withPage(async (page) => {
  await page.route((u) => u.pathname === '/api/v1/places', (route) => route.fulfill({ json: { items: [], next: null, total: 0 } }));
  await page.goto(`${server.origin}/places`);
  await ready(page, 'places');
  assert.equal(await page.getByText('No places yet').filter({ visible: true }).count(), 1);
  await page.locator('.pl-map-card', { hasText: 'No place is saved yet.' }).waitFor({ timeout: 30000 });
}));

test('Trip on a phone: figures read from the left, and no hint for a mouse', { skip: SKIP, timeout: 90000 }, () => withPage(async (page) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(`${server.origin}/cars/c1/trip?preset=7d`);
  await ready(page, 'trip');
  const cell = page.locator('.trip-page .tbl:not(.tbl--keep) .cell-num').first();
  await cell.waitFor({ state: 'attached', timeout: 30000 });
  // (Chromium 161 gives the style sheet's flex-start back under its newer name)
  assert.match(await cell.evaluate((e) => getComputedStyle(e).alignItems), /^(flex|flow)-start$/);
  // and where the figures really stand: each part of a cell at the cell's left edge, in cells with room to its right
  const parts = await page.locator('.trip-page .tbl:not(.tbl--keep) .cell-num:visible').evaluateAll((cells) => cells.flatMap((c) => {
    const box = c.getBoundingClientRect();
    return [...c.children].map((x) => { const r = x.getBoundingClientRect(); return { text: x.textContent, off: r.left - box.left, room: box.right - r.right }; });
  }));
  assert.ok(parts.some((p) => p.room > 8), 'a figure narrower than its cell');
  assert.deepEqual(parts.filter((p) => Math.abs(p.off) >= 1), []);
  assert.equal(await page.locator('.trip-page .zoom-hint').filter({ visible: true }).count(), 0);
}));
