// The account's own time zone (Settings: Display and units, `/me/preferences` `time_zone`), in Chromium on the dev API
// server (its clock held at 17:30 UTC on Nov 16; the dev cars' zone is Pacific time), with the browser itself in UTC:
//   - picked in the Time zone list, it is saved with the account;
//   - Pacific/Auckland (UTC+13, far from both the cars' zone and UTC): the clock at the top says 6:30 AM NZDT (or
//     GMT+13, as the browser names it); the Connections overview's "Today" counts the hourly counters from Auckland's
//     midnight (7 hours, not the server's own count since midnight UTC) and says "since 0:00 NZDT"; a build made at
//     01:14 UTC on Dec 1 is "Dec 1" (2:14 PM on hover), where the cars' zone would say Nov 30; Settings: Server and
//     access says its times are in "your own time zone";
//   - Statistics by day: the server's days are the viewer's (the answer's time_zone): Nov 17 is a day in Auckland,
//     not yet in Los Angeles;
//   - America/Los_Angeles: 9:30 AM PST, 10 hours since 0:00 PST, the build "Nov 30";
//   - Automatic again: the setting is null and the cars' own zone is back.
// And what goes with it:
//   - Statistics: the mileage charts name the same months and days as the table in Auckland, and, on Automatic with
//     cars of two zones, a month only the car further east has by its own name;
//   - the period picker says whose midnight the days start at: "your own time zone", else "the car’s time zone";
//   - a pack replacement typed as a date is shown as typed, in a zone west of the car's too;
//   - a charge's cost note names the zone its price is applied in: the place's, else the car's, never the account's.
// Run: node --test ui/tools/account-zone.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

const NOW = 1794850200000; // the dev server's held clock: 17:30 UTC on Nov 16, 2026
const HOUR = 3600e3;
const BUILT = Date.UTC(2026, 11, 1, 1, 14); // 01:14 UTC on Dec 1
const SHA = '2f44a52'.padEnd(40, '0');

function devServer() {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'),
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

// the build made just after midnight UTC, and every connection with one try in each of the last 24 hours (the server's
// own count since midnight UTC a made-up 999, so a page that showed it would be caught)
async function routes(page, origin) {
  const fresh = async (route, p) => {
    const headers = { ...route.request().headers() };
    delete headers['if-none-match']; delete headers['if-modified-since'];
    const res = await route.fetch({ headers, url: `${origin}${p}` });
    return { res, d: await res.json() };
  };
  await page.route('**/api/v1/about', async (route) => {
    const { res, d } = await fresh(route, '/api/v1/about');
    d.build = { version: d.build?.version || '0.1.0', number: 164, commit: SHA, short: SHA.slice(0, 7), built_ms: BUILT, dev: false };
    await route.fulfill({ response: res, json: d });
  });
  await page.route((u) => u.pathname === '/api/v1/integrations/overview', async (route) => {
    const { res, d } = await fresh(route, '/api/v1/integrations/overview');
    const last = Math.floor(NOW / HOUR) * HOUR;
    for (const c of d.connections || []) {
      c.hourly = Array.from({ length: 24 }, (_, i) => ({ hour_ms: last - (23 - i) * HOUR, count: 1, errors: 0 }));
      c.today = { count: 999, cap: null };
    }
    await route.fulfill({ response: res, json: d });
  });
  // (a live event would bring the dev server's own counts over the made-up ones)
  await page.route((u) => u.pathname === '/api/v1/events', (route) => route.abort());
}

async function pickZone(page, origin, zone) {
  await page.goto(`${origin}/settings/display`);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-display', null, { timeout: 30000 });
  const saved = page.waitForResponse((r) => r.request().method() === 'PATCH' && new URL(r.url()).pathname === '/api/v1/me/preferences');
  await page.locator('#set-zone').selectOption(zone);
  const r = await saved;
  assert.equal(r.status(), 200);
  return (await r.json()).time_zone;
}

async function check(page, origin, { clock, hours, abbr, built, zone, newest }) {
  assert.match(await page.locator('.clock').innerText(), clock, 'the clock at the top');
  await page.goto(`${origin}/settings/integrations`);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-integrations', null, { timeout: 30000 });
  await page.waitForSelector('.co-row', { timeout: 30000 });
  const today = (await page.locator('.co-row').first().locator('.co-today').innerText()).replace(/\s+/g, ' ');
  assert.match(today, new RegExp(`\\b${hours}\\b.*since 0:00 ${abbr}`), `Today from the viewer's midnight: ${today}`);
  assert.doesNotMatch(today, /999|UTC/);
  await page.goto(`${origin}/settings/server`);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-server', null, { timeout: 30000 });
  const row = page.locator('#updates .kv-row', { has: page.locator('dt', { hasText: 'Built' }) });
  assert.equal((await row.locator('dd').innerText()).trim(), built.day);
  assert.match(await row.locator('[title]').first().getAttribute('title'), built.hover);
  // Statistics by day: the server groups the car's days in the viewer's own zone (the answer says which), so the
  // newest row is the viewer's today
  const stats = page.waitForResponse((r) => /\/api\/v1\/cars\/c1\/statistics\b/.test(new URL(r.url()).pathname) && r.status() === 200);
  await page.goto(`${origin}/cars/c1/statistics?preset=7d&group=day`);
  const items = (await (await stats).json()).items || [];
  assert.ok(items.length && items.every((x) => x.time_zone === zone), `every day in ${zone}`);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'statistics', null, { timeout: 30000 });
  await page.waitForFunction((d) => document.querySelector('main')?.innerText.includes(d), newest.shown, { timeout: 30000 });
  if (newest.absent) assert.doesNotMatch(await page.locator('main').innerText(), new RegExp(newest.absent));
}

const ready = (page, id) => page.waitForFunction((x) => document.documentElement.dataset.ready === x, id, { timeout: 30000 });
const HEADERS = { 'X-Sentry-Mate': '1' };
/** The account's zone (null: Automatic), set without the Settings page. */
async function setZone(page, origin, zone) {
  const r = await page.request.patch(`${origin}/api/v1/me/preferences`, { headers: HEADERS, data: { time_zone: zone } });
  assert.equal(r.status(), 200, await r.text());
  assert.equal((await r.json()).time_zone, zone);
}

/** A page of its own on a dev server of its own; `run` gets them, and an error on the page fails the test. */
async function onPage(run) {
  const server = await devServer();
  const browser = await playwright.chromium.launch();
  try {
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: 'en-US', timezoneId: 'UTC', serviceWorkers: 'block' });
    // the words the charts' canvases draw
    await context.addInitScript(() => {
      window.__drawn = [];
      const fill = CanvasRenderingContext2D.prototype.fillText;
      CanvasRenderingContext2D.prototype.fillText = function (text, ...rest) { window.__drawn.push(String(text)); return fill.call(this, text, ...rest); };
    });
    const page = await context.newPage();
    const errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    await run(page, server.origin);
    assert.deepEqual(errors, []);
    await context.close();
  } finally {
    await browser.close();
    await server.stop();
  }
}

/** An answer of the dev server with `edit` done to it, whole each time. */
const edited = (page, pathname, edit) => page.route((u) => u.pathname === pathname, async (route) => {
  const headers = { ...route.request().headers() };
  delete headers['if-none-match']; delete headers['if-modified-since'];
  const res = await route.fetch({ headers });
  const body = await res.json();
  edit(body);
  await route.fulfill({ response: res, json: body });
});

/** The names the distance chart's readout gives its bars, oldest first: the pointer goes across the chart. */
async function barNames(page) {
  await page.locator('.st-chart--dist').evaluate((e) => e.scrollIntoView({ block: 'center' }));
  const over = page.locator('.st-chart--dist .u-over');
  await over.waitFor({ timeout: 20000 });
  const box = await over.boundingBox();
  const names = [];
  for (let x = 2; x < box.width - 1; x += 4) {
    await page.mouse.move(box.x + x, box.y + box.height / 2);
    const name = await page.evaluate(() => new Promise((r) => { requestAnimationFrame(() => r(document.querySelector('.st-chart--dist + .st-readout b')?.textContent || '')); }));
    if (name && name !== names[names.length - 1]) names.push(name);
  }
  return names;
}

async function periodWords(page) {
  await page.locator('.period-btn').click();
  const text = await page.locator('.period-tz').innerText();
  await page.keyboard.press('Escape');
  return text;
}

const skip = !playwright && 'Playwright is not installed';

test('Statistics: the mileage charts name the months and days the table does', { skip, timeout: 180000 }, () => onPage(async (page, origin) => {
  // Auckland is ahead of the car's zone: its November began on Oct 31 in Los Angeles
  await setZone(page, origin, 'Pacific/Auckland');
  for (const [group, preset, newest, label] of [['month', '30d', /^November 2026$/, 'Nov 2026'], ['day', '7d', /Nov 17, 2026$/, 'Nov 17']]) {
    await page.goto(`${origin}/cars/c1/statistics?preset=${preset}&group=${group}`);
    await ready(page, 'statistics');
    const row = (await page.locator('.st-table a.main').first().innerText()).trim();
    assert.match(row, newest, `the newest row by ${group}`);
    const names = await barNames(page);
    assert.equal(names[names.length - 1], row, `the last bar by ${group}: ${names.join(' | ')}`);
    const drawn = await page.evaluate(() => window.__drawn);
    assert.ok(drawn.includes(label), `the axis says ${label}: ${[...new Set(drawn)].join(' | ')}`);
  }
  assert.match(await periodWords(page), /in your own time zone, Pacific\/Auckland/);
  assert.match(await page.locator('.period-btn').getAttribute('title'), /in your own time zone/);
  assert.equal(await page.locator('.clock').getAttribute('aria-label'), 'The time in your own time zone');

  // Automatic, a car in Los Angeles first and one in Chicago: the older months are the second car's alone
  await setZone(page, origin, null);
  await edited(page, '/api/v1/cars/c1/mileage', (d) => { d.items = [...d.items].sort((a, b) => a.period_start_ms - b.period_start_ms).slice(-3); });
  const { items } = await (await page.request.get(`${origin}/api/v1/cars/c2/mileage?group=month&limit=500`)).json();
  const month = new Intl.DateTimeFormat('en-US', { timeZone: 'America/Chicago', month: 'long', year: 'numeric' });
  // (by its last moment: the first month starts where the data does)
  const months = [...items].sort((a, b) => a.period_start_ms - b.period_start_ms).map((x) => month.format(x.period_end_ms - 1));
  assert.ok(months.length > 6, months.join(' | '));
  await page.goto(`${origin}/statistics?cars=c1,c2&preset=all&group=month`);
  await ready(page, 'statistics');
  assert.deepEqual(await barNames(page), months);
  await page.goto(`${origin}/cars/c1/statistics?preset=7d&group=day`);
  await ready(page, 'statistics');
  assert.match(await periodWords(page), /in the car’s time zone, America\/Los Angeles/);
}));

test('a pack replacement typed as a date is shown as typed', { skip, timeout: 120000 }, () => onPage(async (page, origin) => {
  // midnight of May 10 in Los Angeles is still May 9 in Honolulu
  await setZone(page, origin, 'Pacific/Honolulu');
  const settings = await (await page.request.get(`${origin}/api/v1/cars/c1/settings`)).json();
  const r = await page.request.patch(`${origin}/api/v1/cars/c1/settings`, { headers: HEADERS, data: { version: settings.version, pack_replaced_date: '2026-05-10' } });
  assert.equal(r.status(), 200, await r.text());
  await page.goto(`${origin}/cars/c1/battery`);
  await ready(page, 'battery');
  assert.match(await page.locator('.bat-note', { hasText: 'Pack replaced on' }).innerText(), /Pack replaced on May 10, 2026 \(typed by the owner\)/);
}));

test('a charge\'s cost note names the zone its price is applied in', { skip, timeout: 180000 }, () => onPage(async (page, origin) => {
  // a charge of the car in Chicago at its home, whose tiered price has a billing cycle from the 1st
  const list = (await (await page.request.get(`${origin}/api/v1/cars/c2/charges?places=p30&limit=100`)).json()).items;
  let id = null;
  for (const c of list) {
    if (!c.end_ms || c.cost?.source !== 'tariff') continue;
    const d = await (await page.request.get(`${origin}/api/v1/cars/c2/charges/${c.id}`)).json();
    if (d.cost_breakdown?.cycle) { id = c.id; break; }
  }
  assert.ok(id, 'a charge with a tiered price');
  const note = async () => {
    await page.goto(`${origin}/cars/c2/charges/${id}`);
    await ready(page, 'charge');
    return (await page.locator('.tbl-note', { hasText: 'Each rate of the place price' }).innerText()).replace(/\s+/g, ' ');
  };
  // (the charge brings its place's zone; the place itself is read only where it does not)
  const charge = `/api/v1/cars/c2/charges/${id}`, place = '/api/v1/places/p30';
  // the place has a zone of its own, not the car's; the account none
  await edited(page, charge, (d) => { d.place_time_zone = 'America/Denver'; });
  assert.match(await note(), /, in the place's time zone \((MST|MDT)\)/);
  // no zone of its own: the car's, and the cycle's day in it, whatever the account's (midnight of the 1st in Chicago is
  // the day before in Los Angeles)
  await page.unrouteAll();
  await edited(page, charge, (d) => { d.place_time_zone = null; });
  await setZone(page, origin, 'America/Los_Angeles');
  const own = await note();
  assert.match(own, /, in the car's time zone \((CST|CDT)\)/);
  assert.match(own, /This billing cycle \(from [A-Z][a-z]{2} 1, \d{4}\) had/);
  // the place could not be read: its zone is not known, so none is named
  await page.unrouteAll();
  await edited(page, charge, (d) => { delete d.place_price; delete d.place_time_zone; });
  await page.route((u) => u.pathname === place, (route) => route.fulfill({ status: 404, json: { error: { code: 'not_found', message: 'There is no such place.' } } }));
  const none = await note();
  assert.doesNotMatch(none, /time zone|\(from /);
  assert.match(none, /This billing cycle had/);
}));

test('the account\'s own time zone: the clock, Connections\' Today and build dates follow it', { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
  const server = await devServer();
  const browser = await playwright.chromium.launch();
  try {
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, timezoneId: 'UTC' });
    const page = await context.newPage();
    const errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    await routes(page, server.origin);

    // Auckland: its midnight was 11:00 UTC, so 7 of the hourly counters are today's
    assert.equal(await pickZone(page, server.origin, 'Pacific/Auckland'), 'Pacific/Auckland');
    await check(page, server.origin, { clock: /6:30\s?AM (NZDT|GMT\+13)/, hours: 7, abbr: '(NZDT|GMT\\+13)', built: { day: 'Dec 1', hover: /^Dec 1, 2026, 2:14 PM (NZDT|GMT\+13)$/ },
      zone: 'Pacific/Auckland', newest: { shown: 'Nov 17, 2026' } });
    // Settings: Server and access says whose zone its times are in
    await page.goto(`${server.origin}/settings/server`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-server', null, { timeout: 30000 });
    assert.match(await page.locator('.ss-sessions .tbl-note').evaluate((e) => `${e.textContent} ${e.title}`), /your own time zone/);

    // Los Angeles: midnight at 08:00 UTC, 10 hours
    assert.equal(await pickZone(page, server.origin, 'America/Los_Angeles'), 'America/Los_Angeles');
    await check(page, server.origin, { clock: /9:30\s?AM PST/, hours: 10, abbr: 'PST', built: { day: 'Nov 30', hover: /^Nov 30, 2026, 5:14 PM PST$/ },
      zone: 'America/Los_Angeles', newest: { shown: 'Nov 16, 2026', absent: 'Nov 17, 2026' } });

    // Automatic: the setting is gone and the cars' own zone (Pacific time) is shown again
    assert.equal(await pickZone(page, server.origin, ''), null);
    await page.goto(`${server.origin}/settings/server`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-server', null, { timeout: 30000 });
    assert.match(await page.locator('.clock').innerText(), /9:30\s?AM PST/);
    assert.deepEqual(errors, []);
    await context.close();
  } finally {
    await browser.close();
    await server.stop();
  }
});

test('Places: the last visit is in the viewer’s own zone, as the other times are', { skip, timeout: 120000 }, () => onPage(async (page, origin) => {
  await setZone(page, origin, 'Pacific/Auckland');
  // 2026-11-15 12:00 UTC: 1:00 on Nov 16 in Auckland, 4:00 on Nov 15 at a place in Los Angeles
  await edited(page, '/api/v1/places', (d) => { for (const p of d.items) Object.assign(p, { last_visit_ms: 1794744000000, time_zone: 'America/Los_Angeles' }); });
  await page.goto(`${origin}/places`);
  await ready(page, 'places');
  const row = page.locator('tr', { has: page.locator('.pl-name') }).first();
  await row.waitFor({ timeout: 20000 });
  const text = await row.innerText();
  assert.match(text, /\b0?1:00/, text);
  assert.doesNotMatch(text, /\b0?4:00/, text);
}));

test('Places opened first shows its times in the zone the clock shows, and the same after Back from a page of a car', { skip, timeout: 120000 }, () => onPage(async (page, origin) => {
  await setZone(page, origin, null);
  // 2026-11-15 12:00 UTC: 4:00 on Nov 15 for the cars (Pacific time), 12:00 in this browser; no place has a zone of its own
  await edited(page, '/api/v1/places', (d) => { for (const p of d.items) Object.assign(p, { last_visit_ms: 1794744000000, time_zone: null }); });
  const visit = async () => {
    await ready(page, 'places');
    const row = page.locator('tr', { has: page.locator('.pl-name') }).first();
    await row.waitFor({ timeout: 20000 });
    return row.innerText();
  };
  await page.goto(`${origin}/places`);
  const first = await visit();
  assert.match(await page.locator('.clock').innerText(), /9:30\s?AM PST/);
  assert.match(first, /\b0?4:00/, first);
  assert.doesNotMatch(first, /\b12:00/, first);
  // no car was opened in this browser yet, so a page of one car asks for which: the car switcher opens, and a car picked there opens Drives
  await page.evaluate(() => { document.querySelector('.nav-link[data-page="drives"]').click(); });
  await page.locator('.switcher .sw-opt').first().click();
  await ready(page, 'drives');
  await page.goBack();
  assert.match(await visit(), /\b0?4:00/);
}));
