// Data health's "Rebuild all data" button and its row, and the GPS layout fit, in Chromium on the dev API server.
//  - The full rebuild is a button in the list of "Is data arriving?", with how far it is beside it: no panel of its own;
//    paused (--full-rebuild paused) it says so, "Start now" names the step and the percent, and an older event never
//    brings back the state before.
//  - The fit's progress is weighed by the work (--gps-fit running: 272 of 22,402 logs read is 1 %, not 30 %) and shows
//    a time left from the measured speed.
//  - Past fits (--gps-fit history): the list newest first with the best layout and its errors in metres, good or weak
//    and whether it was applied; a row opens to the full result; a past result is applied with the password asked
//    again; one can be removed; the layouts used over time are listed. Phone and desktop size.
//  - An admin of some cars, while a run of every car is under way: Data health offers no Cancel, Start now, Tonight or
//    Pause (the run as a whole is every car's: the server answers 403) and says why; Settings: Server and access has no
//    Full rebuild panel (every car's), nor the empty column it would leave.
// Run: node --test ui/tools/rebuild_panel.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
const PASSWORD = 'sentry-mate-dev';
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

function devServer(extra = []) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'),
      '--port', '0', '--freeze-clock', ...extra], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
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

async function openHealth(page, origin) {
  await page.goto(`${origin}/cars/c1/health?preset=all`);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'health', null, { timeout: 30000 });
  await page.waitForLoadState('networkidle', { timeout: 20000 });
}

const rowText = (page) => page.locator('[data-keep="rebuild-row"]').innerText();

async function withPage(extra, fn, viewport = { width: 1440, height: 900 }) {
  const browser = await playwright.chromium.launch();
  const server = await devServer(extra);
  try {
    const context = await browser.newContext({ viewport, serviceWorkers: 'block' });
    // (the page's live stream, for a test that sends it an event of its own)
    await context.addInitScript(() => {
      const Real = window.EventSource;
      window.EventSource = class extends Real {
        constructor(...a) { super(...a); window.__stream = this; }
      };
    });
    const page = await context.newPage();
    const errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    await openHealth(page, server.origin);
    await fn(page, server);
    assert.deepEqual(errors, [], `page errors: ${errors}`);
  } finally {
    await browser.close();
    await server.stop();
  }
}

test('Data health has the full rebuild as a button in the row that says how far it is', { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
  const acts = (page) => page.locator('#full-rebuild button:visible').allInnerTexts().then((x) => x.map((t) => t.trim()));
  await withPage([], async (page) => {
    // none runs: the one button where the row's name was, no panel and no heading of its own
    assert.deepEqual(await acts(page), ['Rebuild all data']);
    assert.equal(await page.locator('.hl-health .kv-row dt #full-rebuild').count(), 1, 'in the list of Is data arriving?');
    assert.equal(await page.locator('.fr-panel').count(), 0, 'no panel');
    assert.equal(await page.locator('h3', { hasText: 'Rebuild all data' }).count(), 0, 'no section');
    // it asks for the password first
    await page.locator('#full-rebuild button', { hasText: 'Rebuild all data' }).click();
    await page.locator('dialog[open] input[name="password"]').waitFor();
    await page.keyboard.press('Escape');
    // a phone: nothing wider than the window
    await page.setViewportSize({ width: 390, height: 844 });
    await page.waitForTimeout(300);
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= document.documentElement.clientWidth), 'no wider than the phone');
  });
  await withPage(['--full-rebuild', 'paused'], async (page) => {
    await page.waitForFunction(() => /paused/i.test(document.querySelector('[data-keep="rebuild-row"]')?.textContent || ''));
    const row = await rowText(page);
    assert.match(row, /^Full rebuild paused: starts when you start it$/, row);
    assert.deepEqual(await acts(page), ['Cancel full rebuild', 'Start now', 'Tonight']);
    // Start now: the step and how far it is
    await page.locator('#full-rebuild button', { hasText: 'Start now' }).click();
    await page.waitForFunction(() => /^Running: (Copying|Decoding|Working|Waiting|Switching).* · \d+%$/i.test(document.querySelector('[data-keep="rebuild-row"]')?.textContent || ''));
    // (the buttons are off until the answer to Start now is in: a press before that does nothing)
    await page.locator('#full-rebuild button:enabled:visible', { hasText: 'Pause' }).waitFor();
    // Pause again: an event the server had read before the Pause and sent after it does not bring back the state before
    const [paused, after] = await page.evaluate(async () => {
      const shown = () => document.querySelector('[data-keep="rebuild-row"]')?.textContent || '';
      const status = await (await fetch('/api/v1/system/full-rebuild')).json();
      [...document.querySelectorAll('#full-rebuild button')].find((b) => b.textContent.trim() === 'Pause').click();
      while (!/paused/i.test(shown())) await new Promise((r) => { requestAnimationFrame(r); });
      const first = shown();
      window.__stream.dispatchEvent(new MessageEvent('job', { data: JSON.stringify({ kind: 'full_rebuild', id: '', status }) }));
      return [first, shown()];
    });
    for (const x of [paused, after]) assert.match(x, /^Full rebuild paused/);
  });
});

test('the fit says how far it is by the work, with a time left', { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
  await withPage(['--gps-fit', 'running'], async (page) => {
    await page.waitForSelector('#gps-layout .gf-head');
    await page.waitForFunction(() => /Finding the layout/.test(document.querySelector('#gps-layout .gf-head')?.textContent || ''));
    const head = await page.locator('#gps-layout .gf-head').innerText();
    const step = await page.locator('#gps-layout .gf-step').innerText();
    // 272 of 22,402 logs read is about 1 %, not the 30 % the weights of the phases gave
    assert.equal(head, 'Finding the layout (1%)');
    assert.match(step, /Reading the logs’ GPS frames: 272 of 22,402 logs/);
    assert.match(await page.locator('#gps-layout .gf-pct').innerText(), /^1%$/);
    // the time left from the speed so far (272 logs in 55 s): about 1 h 19 min
    assert.match(step, /· about 1 h 1\d min left$/, step);
    assert.equal(await page.locator('#gps-layout .gf-bar').getAttribute('aria-valuenow'), '1');
  });
});

test('past fits: listed, opened, applied with the password, removed; on desktop and phone', { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
  await withPage(['--gps-fit', 'history'], async (page, server) => {
    await page.waitForSelector('#gps-fits .gp-row');
    const rows = page.locator('#gps-fits .gp-list:not(.gp-changes) > .gp-row');
    assert.equal(await rows.count(), 4);
    // newest first; the best layout with its errors in metres, good or weak, applied or not
    const t = await rows.allInnerTexts();
    assert.match(t[0], /Good/);
    assert.match(t[0], /14 days · 412 logs · 18,240 pairs/);
    assert.match(t[0], /5 m median · 14 m 95th pct/);
    assert.match(t[1], /Applied by admin/);
    assert.match(t[2], /Weak/);
    assert.match(t[3], /Far off/);
    assert.match(t[3], /410 m median · 650 m 95th pct/);
    for (const x of t) assert.ok(!/-30\.|29\.9|latitude: -?\d/.test(x), x);
    // the layouts used over time, newest first: when, by whom, the layout before
    const changes = await page.locator('#gps-fits .gp-changes > .gp-row').allInnerTexts();
    assert.equal(changes.length, 2);
    assert.match(changes[0], /by admin/);
    assert.match(changes[0], /before: lat 0\|27@1- \(2e-6,0\)/);
    assert.match(changes[1], /before: standard \(DBC\)/);

    // a row opens to its full result
    await rows.nth(3).locator('button', { hasText: 'Open' }).click();
    await page.waitForFunction(() => /Best layout found/.test(document.querySelector('#gps-fits .gp-result .gp-head')?.textContent || ''));
    const open = await rows.nth(3).innerText();
    assert.match(open, /Best layout found, but it is far off/);
    assert.match(open, /Latitude/);
    assert.match(open, /Longitude/);
    await rows.nth(3).locator('button', { hasText: 'Close' }).click();
    assert.equal(await page.locator('#gps-fits .gp-result').count(), 0);

    // apply the far-off one: the password asked again, a wrong one said in the dialog
    await rows.nth(3).locator('button', { hasText: 'Apply' }).click();
    const dlg = page.locator('dialog[open]');
    await dlg.waitFor();
    assert.match(await dlg.innerText(), /lon 28\|27@1- \(2e-6,0\)/);
    await dlg.locator('input[name="password"]').fill('not it');
    await dlg.locator('button[type="submit"]').click();
    await dlg.locator('.form-error:not([hidden])').waitFor();
    await dlg.locator('input[name="password"]').fill(PASSWORD);
    await dlg.locator('button[type="submit"]').click();
    await dlg.waitFor({ state: 'detached' });
    await page.waitForFunction(() => /Applied by admin/.test(document.querySelectorAll('#gps-fits .gp-list:not(.gp-changes) > .gp-row')[3]?.textContent || ''));
    await page.waitForFunction(() => document.querySelectorAll('#gps-fits .gp-changes > .gp-row').length === 3);
    assert.match(await page.locator('#gps-fits .gp-changes > .gp-row').first().innerText(), /from a fit/);

    // remove the newest: asked first, then gone
    await rows.nth(0).locator('button', { hasText: 'Remove' }).click();
    const ask = page.locator('dialog[open]');
    await ask.waitFor();
    await ask.locator('button', { hasText: 'Remove' }).click();
    await page.waitForFunction(() => document.querySelectorAll('#gps-fits .gp-list:not(.gp-changes) > .gp-row').length === 3);

    // a phone: nothing wider than the window
    await page.setViewportSize({ width: 390, height: 844 });
    await page.waitForTimeout(300);
    const wide = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
    assert.ok(wide <= 0, `the page is ${wide}px wider than the phone`);
    const outside = await page.evaluate(() => [...document.querySelectorAll('#gps-fits .gp-row *')]
      .filter((e) => e.getBoundingClientRect().right > window.innerWidth + 1).map((e) => e.className).slice(0, 5));
    assert.deepEqual(outside, []);
    void server;
  });
});

test('GPS layout: reads that fail are told as that, and are read again', { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
  await withPage(['--gps-fit', 'history'], async (page) => {
    let failing = true;
    const failed = (route) => route.fulfill({ status: 503, json: { error: { code: 'busy', message: 'The made-up server is busy.' } } });
    await page.route((u) => u.pathname.startsWith('/api/v1/cars/c1/gps-layout'), (route) => (failing ? failed(route) : route.fallback()));
    await page.reload();
    const lost = page.locator('#gps-layout .gl-lost');
    await lost.waitFor({ timeout: 30000 });
    assert.match(await lost.innerText(), /The GPS layout could not be read: The made-up server is busy\./);
    assert.equal(await page.locator('#gps-layout .gl-val').innerText(), 'not known');
    const fits = page.locator('#gps-fits');
    assert.match(await fits.innerText(), /The past fits could not be read\./);
    assert.match(await fits.innerText(), /The layouts used over time could not be read\./);
    assert.doesNotMatch(await page.locator('#gps-layout').innerText(), /has run yet|Not run yet|not been changed/);
    failing = false;
    await lost.getByRole('button', { name: 'Try again' }).click();
    await lost.waitFor({ state: 'hidden', timeout: 15000 });
    await page.waitForFunction(() => document.querySelectorAll('#gps-fits .gp-list:not(.gp-changes) > .gp-row').length > 0);
    assert.doesNotMatch(await page.locator('#gps-layout .gl-val').innerText(), /not known|…/);

    // a past fit whose details cannot be read says so, not that none ran; opened again it is read again
    await page.route((u) => /\/gps-layout\/fits\/[^/]+$/.test(u.pathname), (route) => (failing ? failed(route) : route.fallback()));
    failing = true;
    const row = page.locator('#gps-fits .gp-list:not(.gp-changes) > .gp-row').nth(3);
    await row.getByRole('button', { name: 'Open' }).click();
    await row.locator('.gp-wait', { hasText: 'This fit could not be read' }).waitFor({ timeout: 10000 });
    failing = false;
    await row.getByRole('button', { name: 'Close' }).click();
    await row.getByRole('button', { name: 'Open' }).click();
    await row.locator('.gp-result .gp-head').waitFor({ timeout: 10000 });

    // Show more that fails says so
    await page.route((u) => u.pathname === '/api/v1/cars/c1/gps-layout/fits', async (route) => {
      if (new URL(route.request().url()).searchParams.has('after')) { await failed(route); return; }
      const { 'if-none-match': _, ...headers } = route.request().headers();
      const res = await route.fetch({ headers });
      await route.fulfill({ response: res, json: { ...await res.json(), next: 'p2', total: 9 } });
    });
    await page.reload();
    await page.locator('#gps-fits button', { hasText: 'Show more' }).first().click();
    await page.locator('.flash-note', { hasText: 'The made-up server is busy.' }).waitFor({ timeout: 10000 });
  });
});

test('a watch account sees no past fits', { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer(['--gps-fit', 'history', '--role', 'watch']);
  try {
    const page = await (await browser.newContext({ viewport: { width: 1440, height: 900 } })).newPage();
    await openHealth(page, server.origin);
    assert.equal(await page.locator('#gps-fits').count(), 0);
    assert.match(await page.locator('#gps-layout').innerText(), /GPS layout/);
  } finally {
    await browser.close();
    await server.stop();
  }
});

test('an admin of some cars is offered none of the every-car actions of a run', { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer(['--full-rebuild', 'paused']);
  try {
    const H = { 'X-Sentry-Mate': '1' };
    const base = `${server.origin}/api/v1`;
    const every = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const made = await every.request.post(`${base}/accounts`, { headers: H,
      data: { name: 'fleet', password: 'made-up-pass-9', role: 'admin', cars: ['c1'], confirm_password: PASSWORD } });
    assert.equal(made.status(), 201, await made.text());
    const some = await browser.newContext({ viewport: { width: 1600, height: 900 } });
    const signed = await some.request.post(`${base}/session`, { headers: H, data: { name: 'fleet', password: 'made-up-pass-9' } });
    assert.equal(signed.status(), 200, await signed.text());
    const page = await some.newPage();
    const errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    await openHealth(page, server.origin);
    await page.waitForFunction(() => /paused/i.test(document.querySelector('[data-keep="rebuild-row"]')?.textContent || ''));
    const shown = await page.$$eval('#full-rebuild .fr-acts button', (bs) => bs.filter((b) => !b.hidden && b.offsetParent).map((b) => b.textContent.trim()));
    assert.deepEqual(shown, [], `no button of the run: ${shown}`);
    assert.ok(await page.locator('#full-rebuild .fr-limited').isVisible(), 'says why');
    assert.match(await page.locator('#full-rebuild .fr-limited').innerText(), /admin who sees every car/);
    // Settings: Server and access: no Full rebuild panel of every car
    await page.goto(`${server.origin}/settings/server`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-server', null, { timeout: 30000 });
    assert.equal(await page.locator('#full-rebuild').count(), 0, 'no Full rebuild panel');
    assert.deepEqual(errors, [], `page errors: ${errors}`);
    await some.close();
    await every.close();
  } finally {
    await browser.close();
    await server.stop();
  }
});
test('a cancel that waits for a car\'s switch says so, and its button stays off', { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
  await withPage(['--full-rebuild', 'running'], async (page) => {
    let cancelled = false;
    // the run is in a car's switch: the cancel is taken once that car is switched
    await page.route((u) => /\/full-rebuild$/.test(u.pathname), async (route) => {
      const m = route.request().method();
      if (m === 'DELETE') cancelled = true;
      if (!cancelled) { await route.continue(); return; }
      const body = await (await page.request.get(route.request().url(), { headers: { 'X-Sentry-Mate': '1' } })).json();
      await route.fulfill({ status: 200, json: { ...body, state: 'running', cancelling: true, phase: 'switching', cars_done: 1 } });
    });
    await page.locator('#full-rebuild button:enabled:visible', { hasText: 'Cancel full rebuild' }).click();
    await page.locator('dialog[open] button', { hasText: 'Cancel full rebuild' }).click();
    const note = page.locator('.flash-note', { hasText: /full rebuild/i });
    await note.waitFor({ timeout: 10000 });
    const text = await note.innerText();
    assert.match(text, /stops once the car under way is switched/);
    assert.doesNotMatch(text, /old history was kept/);
    await page.waitForTimeout(500);
    const btn = page.locator('#full-rebuild button:visible', { hasText: 'Cancelling' });
    assert.equal(await btn.count(), 1);
    assert.ok(await btn.isDisabled(), 'nothing more to press while it stops');
  });
});
