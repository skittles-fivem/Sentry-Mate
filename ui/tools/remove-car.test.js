// "Remove this car" on a car's settings page (pages/settings-cars-remove.js), in Chromium on the dev API server, on a
// computer (1440 px) and a phone (390 px): what the dialog says, that nothing goes without the name, the tick and the
// password, one request for two presses, the page while the car goes (also while the server is away), a removal that
// stops, and what another tab that shows the car does. The other cars stay.
// Run: node --test ui/tools/remove-car.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const OPTS = { skip: !playwright && 'Playwright is not installed', timeout: 180000 };
const PW = 'sentry-mate-dev';
const SIZES = [[1440, 900, 'desktop'], [390, 844, 'phone']];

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

async function withServer(extra, fn) {
  const browser = await playwright.chromium.launch();
  const server = await devServer(extra);
  try { await fn(browser, server.origin); } finally { await browser.close(); await server.stop(); }
}

const ready = (page, id) => page.waitForFunction((x) => document.documentElement.dataset.ready === x, id, { timeout: 30000 });
async function open(browser, origin, url, id, [width, height, kind] = SIZES[0]) {
  const context = await browser.newContext({ viewport: { width, height }, serviceWorkers: 'block', ...(kind === 'phone' ? { isMobile: true, hasTouch: true } : {}) });
  const page = await context.newPage();
  const errors = [], deletes = [];
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('request', (r) => { if (r.method() === 'DELETE') deletes.push([new URL(r.url()).pathname, JSON.parse(r.postData() || 'null')]); });
  await page.goto(origin + url);
  await ready(page, id);
  return { page, context, errors, deletes };
}
const ids = (page) => page.evaluate(async () => (await (await fetch('/api/v1/cars')).json()).items.map((c) => c.id).sort());
const says = (page, re, timeout = 30000) => page.waitForFunction(([s, f]) => new RegExp(s, f).test(document.body.innerText), [re.source, re.flags], { timeout });
const wide = (page) => page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
const dialog = (page) => page.locator('dialog[open]');
async function ask(page) {
  await page.locator('#remove-car button').click();
  await dialog(page).waitFor();
}
async function fill(page, name, { tick = true, password = PW } = {}) {
  await dialog(page).locator('input[name="car_name"]').fill(name);
  await dialog(page).locator('input[name="sure"]').setChecked(tick);
  await dialog(page).locator('input[name="password"]').fill(password);
}
const send = (page) => dialog(page).locator('button[type="submit"]').click();

for (const size of SIZES) {
  test(`a car is removed for good (${size[2]}, ${size[0]} px)`, OPTS, () => withServer([], async (browser, origin) => {
    const { page, context, errors, deletes } = await open(browser, origin, '/settings/cars/c2', 'settings-cars', size);
    const last = await page.evaluate(() => [...document.querySelectorAll('.settings-stack section.panel')].at(-1).id);
    assert.equal(last, 'remove-car', 'the last panel of the page');
    assert.match(await page.locator('#remove-car').innerText(), /cannot be undone/);
    assert.ok(await wide(page) <= 0, 'the page is no wider than its window');

    // what the dialog says
    await ask(page);
    const words = await dialog(page).innerText();
    for (const re of [/This cannot be undone/, /Remove Maple for good\?/, /cbk_e04d6a58/, /Export files? waiting|export file waiting/i, /Backups and export files/,
      /Wall Connector energy/, /starts again/, /Tesla account/, /audit log/, /only if an admin sets it up again/]) assert.match(words, re);
    assert.ok(await wide(page) <= 0);
    const over = await dialog(page).evaluate((d) => [...d.querySelectorAll('*')].filter((e) => e.getClientRects().length && e.getBoundingClientRect().right > d.getBoundingClientRect().right + 1).length);
    assert.equal(over, 0, 'nothing ends past the dialog');

    // nothing goes without all of it
    await fill(page, 'Comet');
    await send(page);
    await says(page, /That is not the car's name/);
    await fill(page, 'Maple', { tick: false });
    await send(page);
    await says(page, /Tick this first/);
    assert.deepEqual(deletes, [], 'nothing was sent yet');
    await fill(page, 'Maple', { password: 'not-the-password' });
    await send(page);
    await says(page, /That is not your password/);
    assert.equal(deletes.length, 1);
    assert.deepEqual(await ids(page), ['c0', 'c1', 'c2', 'c3']);

    // two presses send one request, and the dialog can't be left while it runs
    await page.route('**/api/v1/cars/c2', async (route) => {
      if (route.request().method() === 'DELETE') await new Promise((r) => setTimeout(r, 700));
      await route.continue();
    });
    await fill(page, 'Maple');
    await dialog(page).locator('button[type="submit"]').dblclick();
    await page.keyboard.press('Escape');
    assert.equal(await dialog(page).count(), 1, 'Esc does nothing while the request runs');
    await says(page, /Maple is being removed/);
    assert.ok(await wide(page) <= 0);
    assert.equal(deletes.length, 2);
    assert.deepEqual(Object.keys(deletes[1][1]).sort(), ['confirm_password', 'name', 'version']);
    assert.equal(deletes[1][0], '/api/v1/cars/c2');

    // done: the list of cars, without it
    await says(page, /Maple was removed/);
    assert.equal(new URL(page.url()).pathname, '/settings/cars');
    await ready(page, 'settings-cars');
    assert.deepEqual(await ids(page), ['c0', 'c1', 'c3']);
    assert.equal(await page.locator('#car-removals:visible').count(), 0);
    assert.ok(await wide(page) <= 0);
    // (nothing beside the page shows it any more either)
    assert.doesNotMatch(await page.evaluate(() => document.querySelector('#sidebar .car-switch-name')?.textContent || ''), /Maple/);
    assert.deepEqual(errors, []);
    for (const p of context.pages()) await p.unrouteAll({ behavior: 'ignoreErrors' }); await context.close();
  }));
}

test('Cancel and Esc send nothing', OPTS, () => withServer([], async (browser, origin) => {
  const { page, deletes, errors } = await open(browser, origin, '/settings/cars/c2', 'settings-cars');
  await ask(page);
  await dialog(page).locator('button:has-text("Cancel")').click();
  await dialog(page).waitFor({ state: 'detached' });
  await ask(page);
  await page.keyboard.press('Escape');
  await dialog(page).waitFor({ state: 'detached' });
  assert.deepEqual(deletes, []);
  assert.deepEqual(await ids(page), ['c0', 'c1', 'c2', 'c3']);
  assert.deepEqual(errors, []);
}));

test('something in the way is told before the form', OPTS, () => withServer(['--full-rebuild', 'running'], async (browser, origin) => {
  const { page, deletes } = await open(browser, origin, '/settings/cars/c2', 'settings-cars');
  await ask(page);
  assert.match(await dialog(page).innerText(), /can't be removed right now[\s\S]*full rebuild/);
  assert.equal(await dialog(page).locator('input').count(), 0);
  assert.deepEqual(deletes, []);
}));

test('the server is away meanwhile: the page waits, and another tab leaves the car\'s page', OPTS, () => withServer(['--car-removal', 'restart'], async (browser, origin) => {
  const other = await open(browser, origin, '/cars/c2/drives', 'drives');
  const { page, errors } = await open(browser, origin, '/settings/cars/c2', 'settings-cars', SIZES[1]);
  await ask(page);
  await fill(page, 'Maple');
  await send(page);
  await says(page, /The server is starting again/);
  assert.equal(await page.locator('.flash-note[data-kind="error"]').count(), 0, 'no failure is told');
  await says(page, /Maple was removed/);
  assert.equal(new URL(page.url()).pathname, '/settings/cars');
  // (it finds out by a read of its own: the frame's, then it leaves, or the page's, then it says so)
  await says(other.page, /This car is no longer here|There is no car at this address/, 60000);
  assert.deepEqual([...errors, ...other.errors], []);
}));

test('another tab leaves the car\'s page when the server tells it, and a tab of another car stays', OPTS, () => withServer([], async (browser, origin) => {
  const gone = await open(browser, origin, '/cars/c2/drives', 'drives');
  const stays = await open(browser, origin, '/cars/c1/drives', 'drives');
  const { page } = await open(browser, origin, '/settings/cars/c2', 'settings-cars');
  await ask(page);
  await fill(page, 'Maple');
  await send(page);
  await says(page, /Maple was removed/);
  await says(gone.page, /This car is no longer here/);
  assert.doesNotMatch(new URL(gone.page.url()).pathname, /c2/);
  assert.equal(new URL(stays.page.url()).pathname, '/cars/c1/drives');
  assert.deepEqual([...gone.errors, ...stays.errors], []);
}));

test('a removal that stops says why, and can be tried again', OPTS, () => withServer(['--car-removal', 'fail'], async (browser, origin) => {
  const { page, errors } = await open(browser, origin, '/settings/cars/c3', 'settings-cars');
  await ask(page);
  await fill(page, 'Atlas');
  await send(page);
  await page.locator('#remove-car .sc-rm-last').waitFor({ timeout: 30000 });
  assert.match(await page.locator('#remove-car').innerText(), /could not be removed[\s\S]*Could not delete the car's folder/);
  assert.deepEqual(await ids(page), ['c0', 'c1', 'c2', 'c3']);
  await page.locator('#remove-car button:has-text("Try again")').click();
  await dialog(page).waitFor();
  await fill(page, 'Atlas');
  await send(page);
  await says(page, /Atlas was removed/);
  assert.deepEqual(await ids(page), ['c0', 'c1', 'c2']);
  assert.deepEqual(errors, []);
}));

test('a car that is gone with files left over is listed, with the reason', OPTS, () => withServer(['--car-removal', 'stuck'], async (browser, origin) => {
  const { page } = await open(browser, origin, '/settings/cars/c3', 'settings-cars', SIZES[1]);
  await ask(page);
  await fill(page, 'Atlas');
  await send(page);
  await page.locator('#car-removals').waitFor({ timeout: 30000 });
  assert.match(await page.locator('#car-removals').innerText(), /Atlas[\s\S]*Could not delete 2 files/);
  assert.ok(await wide(page) <= 0);
}));

test('two-step sign-in: the code is asked for and sent', OPTS, () => withServer(['--signed-out'], async (browser, origin) => {
  const { page, deletes } = await signIn(browser, origin, 'alex', '/settings/cars/c2');
  await ask(page);
  await fill(page, 'Maple');
  await send(page);
  await says(page, /type the code from your authenticator app as well/);
  assert.deepEqual(await ids(page), ['c0', 'c1', 'c2', 'c3']);
  await fill(page, 'Maple');
  await dialog(page).locator('input[name="two_step"]').fill('000000');
  await send(page);
  await says(page, /Maple was removed/);
  assert.equal(deletes.at(-1)[1].code, '000000');
}));

test('no such panel for an account that may not', OPTS, () => withServer(['--signed-out'], async (browser, origin) => {
  const { page } = await signIn(browser, origin, 'watch', '/settings/cars/c1');
  assert.equal(await page.locator('#remove-car').count(), 0);
}));

test('no answer to the request: the page asks the server, and says what is true', OPTS, () => withServer([], async (browser, origin) => {
  const { page, errors } = await open(browser, origin, '/settings/cars/c2', 'settings-cars');
  // it never came in: nothing is said to be removed, and the car stays
  let through = false;
  await page.route('**/api/v1/cars/c2', async (route) => {
    if (route.request().method() !== 'DELETE') { await route.continue(); return; }
    if (through) await route.fetch();
    await route.abort();
  });
  await ask(page);
  await fill(page, 'Maple');
  await send(page);
  await says(page, /Asking whether Maple is being removed/);
  await says(page, /did not take the request: Maple is still here/);
  assert.deepEqual(await ids(page), ['c0', 'c1', 'c2', 'c3']);
  // it came in, only the answer was lost: the removal is followed to its end
  through = true;
  await ask(page);
  await fill(page, 'Maple');
  await send(page);
  await says(page, /Maple was removed/);
  assert.deepEqual(await ids(page), ['c0', 'c1', 'c3']);
  assert.deepEqual(errors, []);
}));

test('no such panel for an admin of some cars', OPTS, () => withServer(['--signed-out'], async (browser, origin) => {
  const all = await signIn(browser, origin, 'admin', '/settings/cars/c1');
  assert.equal(await all.page.locator('#remove-car').count(), 1);
  const status = await all.page.evaluate(async (pw) => (await fetch('/api/v1/accounts', { method: 'POST', headers: { 'X-Sentry-Mate': '1', 'Content-Type': 'application/json' },
    body: JSON.stringify({ name: 'some', password: pw, role: 'admin', cars: ['c1', 'c2'], confirm_password: pw }) })).status, PW);
  assert.equal(status, 201);
  const { page } = await signIn(browser, origin, 'some', '/settings/cars/c2');
  assert.equal(await page.locator('#remove-car').count(), 0);
}));

// a page signed in as this account (by the API: the sign-in page has tests of its own)
async function signIn(browser, origin, name, url) {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: 'block' });
  const page = await context.newPage();
  const deletes = [];
  page.on('request', (r) => { if (r.method() === 'DELETE') deletes.push([new URL(r.url()).pathname, JSON.parse(r.postData() || 'null')]); });
  await page.goto(origin + '/');
  await ready(page, 'sign-in');
  await page.evaluate(async ([who, password]) => {
    const post = async (path, body) => (await fetch(`/api/v1/${path}`, { method: 'POST', headers: { 'X-Sentry-Mate': '1', 'Content-Type': 'application/json' }, body: JSON.stringify(body) })).json();
    const r = await post('session', { name: who, password });
    if (r.pending) await post('session/two-step', { pending: r.pending, code: '000000' });
  }, [name, PW]);
  await page.goto(origin + url);
  await ready(page, 'settings-cars');
  return { page, context, deletes };
}
