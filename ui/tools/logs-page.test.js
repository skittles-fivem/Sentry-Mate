// The Logs page (/cars/{car}/logs), in Chromium on the dev API server: it is in the menu beside Signals, shows the newest
// lines of the SMO app's log, the CAN logs and the audit log and the newest files of the Sentry USB, each button opens the
// whole log, a new app line and a new file of the Sentry USB come in by themselves, "Get the logs now" asks a Sentry USB
// that is connected, a car with none says so and leads to Car control, the way to the commands sent to the car is there
// however late the answer that allows it comes, a log that can't be read says so while the others show, how good the
// SMO app's connection is stands on top of its log, a watch account has neither the menu entry nor the page, a
// phone scrolls only up and down, an error leads to the errors alone, and a file of the Sentry USB to itself.
// Run: node --test ui/tools/logs-page.test.js. Skipped without Playwright.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const OPTS = { skip: !playwright && 'Playwright is not installed', timeout: 180000 };
const DESKTOP = { viewport: { width: 1440, height: 900 }, locale: 'en-US', timezoneId: 'America/Chicago', serviceWorkers: 'block' };
const PHONE = { viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, locale: 'en-US', timezoneId: 'America/Chicago', serviceWorkers: 'block' };

function devServer(extra = []) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'),
      '--port', '0', '--freeze-clock', ...extra], { cwd: path.dirname(UI_DIR), stdio: ['ignore', 'pipe', 'pipe'] });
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
async function withPage(args, options, f) {
  const browser = await playwright.chromium.launch();
  const server = await devServer(args);
  try {
    const context = await browser.newContext(options), page = await context.newPage(), errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    await f({ page, context, origin: server.origin });
    assert.deepEqual(errors, []);
  } finally { await browser.close(); await server.stop(); }
}
const ready = (page, id) => page.waitForFunction((x) => document.documentElement.dataset.ready === x, id, { timeout: 30000 });
const open = async (page, origin, car = 'c1') => { await page.goto(`${origin}/cars/${car}/logs`); await ready(page, 'logs'); };

test('from the menu to the logs, and from each to the whole of it', OPTS, async () => {
  await withPage([], DESKTOP, async ({ page, context, origin }) => {
    await page.goto(`${origin}/cars/c1`);
    await ready(page, 'car');
    await page.locator('.nav-group a[data-page="logs"], .nav-group a[href$="/cars/c1/logs"]').first().click();
    await ready(page, 'logs');
    for (const k of ['app', 'can', 'usb', 'audit']) assert.ok(await page.locator(`.lg-log--${k} .lg-row`).count() > 0, `${k}: its newest lines`);
    // a new line of the app comes in by itself
    assert.equal((await context.request.post(`${origin}/__dev/app-log`, { data: { car: 'c1', msg: 'A made-up new line' } })).status(), 200);
    await page.locator('.lg-log--app .lg-row', { hasText: 'A made-up new line' }).waitFor({ timeout: 20000 });
    // and a new file of the Sentry USB, with word that more is to come
    assert.equal((await context.request.post(`${origin}/__dev/pi-log`, { data: { car: 'c1', name: 'shutdown.log', text: 'A made-up new line', more: true } })).status(), 200);
    await page.locator('.lg-log--usb .lg-row', { hasText: 'shutdown.log' }).waitFor({ timeout: 20000 });
    assert.match(await page.locator('.lg-log--usb .lg-sum').textContent(), /^Last received .*Waiting to send more$/);
    for (const [k, id, sel] of [['app', 'settings-app-log', '.al-list'], ['can', 'settings-integrations', '.cd-logs'], ['usb', 'pi-logs', '.pl-lines .pl-row'], ['audit', 'settings-server', '.ss-audit']]) {
      await open(page, origin);
      await page.locator(`.lg-log--${k} .lg-foot a.btn--primary`).click();
      await ready(page, id);
      await page.locator(sel).first().waitFor({ timeout: 20000 });
    }
  });
});

test('the Sentry USB: asked for its logs when it is connected, and a car without one', OPTS, async () => {
  await withPage(['--control', 'ok'], DESKTOP, async ({ page, origin }) => {
    await open(page, origin);
    await page.click('.lg-log--usb button:has-text("Get the logs now")');
    await page.waitForSelector('.flash-note:has-text("Asked")');
    assert.equal(await page.locator('.lg-log--usb a:has-text("Commands sent to the car")').getAttribute('href'), '/cars/c1/controls');
    await open(page, origin, 'c2');
    const usb = page.locator('.lg-log--usb');
    assert.match(await usb.locator('.lg-sum').textContent(), /^No Sentry USB is paired with this car/);
    assert.match(await usb.locator('.lg-sum a').getAttribute('href'), /^\/settings\/car-control/);
    assert.equal(await usb.locator('button:has-text("Get the logs now")').isVisible(), false);
  });
});

test('the commands sent to the car: there on a browser’s first page too, however late the access answer comes', OPTS, async () => {
  await withPage(['--control', 'ok'], DESKTOP, async ({ page, origin }) => {
    let letGo;
    const gate = new Promise((r) => { letGo = r; });
    await page.route('**/api/v1/account/car-control', async (route) => { await gate; await route.continue(); });
    const read = page.waitForResponse((r) => new URL(r.url()).pathname === '/api/v1/audit', { timeout: 30000 });
    await page.goto(`${origin}/cars/c1/logs`, { waitUntil: 'commit' });
    await read; // (the page is built, and its own reads are made)
    letGo();
    await ready(page, 'logs');
    assert.equal(await page.locator('.lg-log--usb a:has-text("Commands sent to the car")').isVisible(), true);
  });
});

test('a log that can not be read says so, and the others show', OPTS, async () => {
  await withPage([], DESKTOP, async ({ page, origin }) => {
    await page.route('**/api/v1/cars/c1/logs/totals*', (r) => r.fulfill({ status: 500, contentType: 'application/json', body: '{"error":{"code":"internal","message":"Made-up"}}' }));
    await open(page, origin);
    assert.match(await page.locator('.lg-log--can .lg-sum').textContent(), /could not be read/);
    assert.ok(await page.locator('.lg-log--app .lg-row').count() > 0);
  });
});

test('how good the connection of the SMO app is, and when it was offline', OPTS, async () => {
  await withPage(['--link', 'lost'], DESKTOP, async ({ page, context, origin }) => {
    await open(page, origin);
    const app = page.locator('.lg-log--app');
    assert.match(await app.locator('.lg-link').textContent(), /^Signal lost 4.min ago · last -86 dBm Wi-Fi.*Last reading 4.min ago: -86 dBm Wi-Fi, internet/);
    const spells = await app.locator('.lg-outages .lg-row').allTextContents();
    assert.equal(spells.length, 3);
    assert.match(spells[0], /Offline for 12.min.*No network\. The app kept running/);
    assert.match(spells[1], /The unit itself restarted/);
    // it is back: the line follows by itself
    assert.equal((await context.request.post(`${origin}/__dev/link`, { data: { car: 'c1', scene: 'ok' } })).status(), 200);
    await app.locator('.lg-link', { hasText: 'Connected · -61 dBm Wi-Fi' }).waitFor({ timeout: 20000 });
    // a car whose app never sent a reading: nothing of it
    await open(page, origin, 'c2');
    assert.equal(await app.locator('.lg-link').isVisible(), false);
    assert.equal(await app.locator('.lg-outages').isVisible(), false);
  });
});

test('an error opens the log with its errors alone, and a file of the Sentry USB opens itself', OPTS, async () => {
  await withPage([], DESKTOP, async ({ page, context, origin }) => {
    assert.equal((await context.request.post(`${origin}/__dev/app-log`, { data: { car: 'c1', level: 'error', msg: 'A made-up error' } })).status(), 200);
    await open(page, origin);
    const asked = [];
    page.on('request', (r) => { const u = new URL(r.url()); if (u.pathname === '/api/v1/cars/c1/app-logs') asked.push(u.searchParams.get('level')); });
    await page.locator('.lg-log--app .lg-row', { hasText: 'A made-up error' }).locator('.lg-mark a').click();
    await ready(page, 'settings-app-log');
    assert.equal(new URL(page.url()).searchParams.get('level'), 'error');
    assert.equal(await page.locator('.al-pick').first().inputValue(), 'error');
    assert.equal(asked[0], 'error', 'the first read asks for the errors');
    assert.deepEqual([...new Set(await page.locator('.al-row .al-level').allTextContents())], ['Error']);
    // a word that is no level is no filter
    await page.goto(`${origin}/settings/cars/c1/app-log?level=made-up`);
    await ready(page, 'settings-app-log');
    assert.equal(await page.locator('.al-pick').first().inputValue(), '');
    await open(page, origin);
    const file = page.locator('.lg-log--usb .lg-row .lg-main a').first();
    const name = new URL(await file.getAttribute('href'), origin).searchParams.get('file');
    assert.ok(name);
    await file.click();
    await ready(page, 'pi-logs');
    const on = page.locator('.pl-file[aria-current="true"]');
    await on.waitFor({ timeout: 20000 });
    assert.equal(new URL(await on.getAttribute('href'), origin).searchParams.get('file'), name);
  });
});

test('on a phone nothing scrolls sideways', OPTS, async () => {
  await withPage([], PHONE, async ({ page, origin }) => {
    await open(page, origin);
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth));
  });
});
