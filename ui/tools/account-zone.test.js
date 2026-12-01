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
