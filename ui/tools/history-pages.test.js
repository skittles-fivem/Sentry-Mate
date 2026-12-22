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
  ['a busy server', { status: 503, json: { error: { code: 'busy', message: 'Busy.' } } }, /^The route could not be loaded\. Try again/],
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
