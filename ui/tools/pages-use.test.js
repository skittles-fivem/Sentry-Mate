// Pages in use, in Chromium on the dev API server: a filter whose list fails says so, the place price editor waits
// for its answer and leaves with its page, the CSV of a temperature group, answers that come after a newer choice, a
// currency outside the list, a few words, unsaved place edits, pins made in two tabs, and two logbook purposes saved
// one after the other, and what Drives, Trip and Statistics say of what is not known. Made-up data.
// Run: node --test ui/tools/pages-use.test.js. Skipped when Playwright is not installed.
'use strict';

const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const RUN = { skip: !playwright && 'Playwright is not installed', timeout: 120000 };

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
      if (m) {
        clearTimeout(timer);
        resolve({ origin: m[1], stop: () => new Promise((r) => { child.once('exit', r); child.kill('SIGTERM'); }) });
      }
    });
    child.once('exit', (code) => { clearTimeout(timer); reject(new Error(`the dev server stopped (${code}): ${err}`)); });
  });
}

let browser = null;
before(async () => { if (playwright) browser = await playwright.chromium.launch(); });
after(async () => { await browser?.close(); });

/** A dev server of its own and a page; body({ page, context, origin }) runs on it, and no script error may happen. */
async function withPage(body, extra = []) {
  const server = await devServer(extra);
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: 'en-US', timezoneId: 'America/Los_Angeles', acceptDownloads: true, serviceWorkers: 'block' });
  try {
    // nothing leaves the machine: a request to another host gets a 1 x 1 picture
    await context.route(/^https?:\/\/(?!127\.0\.0\.1)/, (r) => r.fulfill({ status: 200, contentType: 'image/png',
      body: Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==', 'base64') }));
    const page = await context.newPage();
    const errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    await body({ page, context, origin: server.origin });
    assert.deepEqual(errors, []);
  } finally {
    for (const p of context.pages()) await p.unrouteAll({ behavior: 'ignoreErrors' }); await context.close();
    await server.stop();
  }
}

const H = { 'X-Sentry-Mate': '1' };
const ready = (page, id) => page.waitForFunction((x) => document.documentElement.dataset.ready === x, id, { timeout: 30000 });
const open = async (page, url, id) => { await page.goto(url); await ready(page, id); };
/** Goes to another page of the app through a link, as a reader does (no page load). */
const follow = (page, href) => page.evaluate((to) => {
  const a = document.createElement('a');
  a.href = to;
  document.body.append(a);
  a.click();
  a.remove();
}, href);
const back = (page) => page.evaluate(() => { history.back(); });
const address = (page) => page.evaluate(() => location.pathname + location.search);
const getJson = async (context, url) => { const r = await context.request.get(url); assert.equal(r.status(), 200, url); return r.json(); };
const patchJson = async (context, url, data) => { const r = await context.request.patch(url, { headers: H, data }); assert.equal(r.status(), 200, await r.text()); return r.json(); };
const problem = (route, status) => route.fulfill({ status, json: { error: { code: status === 400 ? 'bad_input' : 'internal', message: 'Made to fail.' } } });
const gate = () => { let release; const wait = new Promise((r) => { release = r; }); return { wait, release }; };
/** The server's whole answer (never "not changed"), for a test to change or hold. */
async function whole(route) {
  const headers = { ...route.request().headers() };
  delete headers['if-none-match']; delete headers['if-modified-since'];
  const response = await route.fetch({ headers });
  return { response, json: await response.json() };
}
const edited = (page, pathname, edit) => page.route((u) => u.pathname === pathname, async (route) => {
  const got = await whole(route);
  edit(got.json, new URL(route.request().url()));
  await route.fulfill(got);
});

/* ------------------------------------------------------------------ 1: a filter whose list fails */

const LISTS = [
  { name: 'Drives', url: '/cars/c1/drives?preset=30d', id: 'drives', api: '/api/v1/cars/c1/drives', param: 'min_distance_km', summary: '.drives-summary',
    filter: async (page) => { const e = page.locator('main input[aria-label^="Shortest drive"]'); await e.fill('3'); await e.blur(); } },
  { name: 'Charges', url: '/cars/c1/charges?preset=30d', id: 'charges', api: '/api/v1/cars/c1/charges', param: 'min_duration_min', summary: '.charges-summary',
    filter: async (page) => { const e = page.locator('main input[aria-label="Shortest charging time (minutes)"]'); await e.fill('5'); await e.blur(); } },
  { name: 'Fleet', url: '/', id: 'fleet', api: '/api/v1/cars', param: 'state', summary: null,
    filter: (page) => page.locator('main select[aria-label="State"]').selectOption('asleep') },
];
for (const x of LISTS) {
  for (const status of [500, 400]) {
    test(`${x.name}: a filter whose list fails (${status}) shows the error, not the rows before`, RUN, () => withPage(async ({ page, origin }) => {
      await open(page, origin + x.url, x.id);
      const failing = (u) => u.pathname === x.api && u.searchParams.has(x.param);
      await page.route(failing, (route) => problem(route, status));
      await x.filter(page);
      const alert = page.locator('main tbody [role="alert"]').first();
      await alert.waitFor({ timeout: 15000 });
      const rows = await alert.evaluate((e) => e.closest('tbody').rows.length);
      assert.equal(rows, 1, 'the error row alone');
      if (x.summary) {
        const words = await page.locator(x.summary).innerText();
        assert.match(words, /could not be loaded/i);
        assert.doesNotMatch(words, /loading/i);
      }
      await page.unroute(failing);
      await alert.getByRole('button', { name: 'Try again' }).click();
      await alert.waitFor({ state: 'detached', timeout: 15000 });
      if (x.summary) await page.waitForFunction((s) => !/could not be loaded|loading/i.test(document.querySelector(s).innerText), x.summary, { timeout: 15000 });
    }));
  }
}

test('Drives: a live refresh that fails keeps the rows', RUN, () => withPage(async ({ page, context, origin }) => {
  await open(page, `${origin}/cars/c1/drives?preset=30d`, 'drives');
  const rows = page.locator('main tbody tr');
  const n = await rows.count();
  assert.ok(n > 1, 'the list has rows');
  await page.route((u) => u.pathname === '/api/v1/cars/c1/drives', (route) => problem(route, 500));
  const failed = page.waitForResponse((r) => new URL(r.url()).pathname === '/api/v1/cars/c1/drives' && r.status() === 500, { timeout: 30000 });
  // a place that changed tells the page that its drives did
  const place = await getJson(context, `${origin}/api/v1/places/p12`);
  await patchJson(context, `${origin}/api/v1/places/p12`, { name: 'Tall trees', version: place.version });
  await failed;
  await page.waitForTimeout(700);
  assert.equal(await page.locator('main tbody [role="alert"]').count(), 0);
  assert.equal(await rows.count(), n);
}));

/* ------------------------------------------------------------------ 2, 3: the place price editor */

/** On a place's page: opens the price editor and types another price per kWh. */
async function typePrice(page, amount) {
  await page.locator('.pl-dated button').click();
  const dlg = page.locator('dialog.pp-dialog[open]');
  await dlg.waitFor({ timeout: 15000 });
  await dlg.getByRole('button', { name: /^Edit the price/ }).first().click();
  await dlg.getByLabel('Price per kWh', { exact: true }).fill(amount);
  await dlg.getByRole('button', { name: 'Keep this change' }).click();
  return dlg;
}
/** Holds the PATCH of a place until released: `answer(route)` then answers it. */
async function holdSave(page, pid, answer) {
  const { wait, release } = gate();
  const url = (u) => u.pathname === `/api/v1/places/${pid}`;
  await page.route(url, async (route) => {
    if (route.request().method() !== 'PATCH') { await route.fallback(); return; }
    await wait;
    await answer(route).catch(() => {}); // (the session ended: the request is gone)
  });
  return release;
}
const noDialog = (page) => page.waitForFunction(() => !document.querySelector('dialog[open]'), null, { timeout: 10000 });
const isSave = (pid) => (r) => r.method() === 'PATCH' && new URL(r.url()).pathname === `/api/v1/places/${pid}`;

for (const works of [true, false]) {
  test(`the price editor stays until its save is answered: ${works ? 'saved' : 'failed'}`, RUN, () => withPage(async ({ page, origin }) => {
    await open(page, `${origin}/places?place=p11`, 'places');
    const release = await holdSave(page, 'p11', (route) => (works ? route.continue() : problem(route, 500)));
    const dlg = await typePrice(page, '0.77');
    const sent = page.waitForRequest(isSave('p11'));
    await dlg.getByRole('button', { name: 'Save prices' }).click();
    await sent;
    await page.keyboard.press('Escape');
    await page.keyboard.press('Escape');
    assert.equal(await dlg.getByRole('button', { name: 'Cancel' }).isDisabled(), true);
    await dlg.getByRole('button', { name: 'Cancel' }).evaluate((b) => b.click());
    await page.waitForTimeout(200);
    assert.equal(await dlg.count(), 1, 'the editor is still open');
    release();
    if (works) {
      await noDialog(page);
      await page.waitForFunction(() => /0\.77/.test(document.querySelector('.pl-dated-list')?.innerText || ''), null, { timeout: 15000 });
    } else {
      await dlg.locator('.pp-msg:not([hidden])').waitFor({ timeout: 10000 });
      assert.notEqual((await dlg.locator('.pp-msg').innerText()).trim(), '');
      await dlg.getByRole('button', { name: 'Cancel' }).click();
      await noDialog(page);
    }
  }));
}

test('the price editor: an emptied first day is asked for, not taken as "From the start"', RUN, () => withPage(async ({ page, origin }) => {
  await open(page, `${origin}/places?place=p11`, 'places');
  await page.locator('.pl-dated button').click();
  const dlg = page.locator('dialog.pp-dialog[open]');
  await dlg.waitFor({ timeout: 15000 });
  await dlg.getByRole('button', { name: /^Add a price/ }).click();
  await dlg.getByLabel('Price per kWh', { exact: true }).fill('0.66');
  const start = dlg.getByLabel('From the start');
  if (await start.isChecked()) await start.uncheck();
  const day = dlg.getByLabel('First day', { exact: true });
  await day.fill('');
  await dlg.getByRole('button', { name: 'Add this price' }).click();
  await dlg.locator('.pp-msg', { hasText: 'Give the first day' }).waitFor({ timeout: 10000 });
  assert.equal(await day.count(), 1, 'still being typed');
  await day.fill('2026-03-01');
  await dlg.getByRole('button', { name: 'Add this price' }).click();
  await dlg.locator('.pp-row', { hasText: 'From 2026-03-01' }).waitFor({ timeout: 10000 });
}));

/** A charge of the car at a saved place: [its page's address, the place's id]. */
async function chargeAtPlace(context, origin) {
  const { items } = await getJson(context, `${origin}/api/v1/cars/c1/charges?limit=100`);
  const c = items.find((x) => x.place?.id && x.end_ms);
  assert.ok(c, 'a charge at a saved place');
  return [`/cars/c1/charges/${c.id}`, c.place.id];
}
/** The page before was reached and takes a press. */
async function usable(page) {
  await noDialog(page);
  await page.locator('.nav-link[data-page="fleet"]').click({ timeout: 10000 });
  await ready(page, 'fleet');
}

test('Back takes the price editor away with the page it was opened on', RUN, () => withPage(async ({ page, context, origin }) => {
  const [charge] = await chargeAtPlace(context, origin);
  await open(page, `${origin}/cars/c1/charges?preset=30d`, 'charges');
  await follow(page, charge);
  await ready(page, 'charge');
  await page.locator('.set-price').click();
  await page.locator('dialog.pp-dialog[open]').waitFor({ timeout: 15000 });
  await back(page);
  await ready(page, 'charges');
  await usable(page);

  // nothing being saved; then a save on its way as the page is left, refused or done after that
  for (const save of [null, 'refused', 'saved']) {
    await open(page, `${origin}/places`, 'places');
    await follow(page, '/places?place=p11');
    await page.locator('.pl-dated button').waitFor({ timeout: 30000 });
    await ready(page, 'places');
    let release = null;
    if (save) {
      release = await holdSave(page, 'p11', (route) => (save === 'saved' ? route.continue() : problem(route, 500)));
      const dlg = await typePrice(page, '0.78');
      const sent = page.waitForRequest(isSave('p11'));
      await dlg.getByRole('button', { name: 'Save prices' }).click();
      await sent;
    } else {
      await page.locator('.pl-dated button').click();
      await page.locator('dialog.pp-dialog[open]').waitFor({ timeout: 15000 });
    }
    await back(page);
    await page.waitForFunction(() => !location.search && document.documentElement.dataset.ready === 'places', null, { timeout: 30000 });
    await usable(page);
    if (!save) continue;
    // the save went on without its page
    release();
    if (save === 'refused') await page.locator('.flash-note', { hasText: /Your change on “Places” was not saved/ }).waitFor({ timeout: 15000 });
    else {
      const prices = async () => JSON.stringify((await getJson(context, `${origin}/api/v1/places/p11`)).prices);
      for (let i = 0; i < 150 && !/0\.78/.test(await prices()); i++) await page.waitForTimeout(100);
      assert.match(await prices(), /0\.78/);
      assert.equal(await page.locator('.flash-note[data-kind="error"]').count(), 0);
    }
    assert.equal(await page.locator('dialog[open]').count(), 0);
    assert.equal(await address(page), '/', 'the next page stays');
  }
}));

test('a dialog whose button saves goes with its page too: what was refused is told in a note', RUN, () => withPage(async ({ page, origin }) => {
  await open(page, `${origin}/cars/c1/trip?preset=7d`, 'trip');
  const { wait, release } = gate();
  await page.route((u) => u.pathname === '/api/v1/trips', async (route) => {
    if (route.request().method() !== 'POST') { await route.fallback(); return; }
    await wait;
    await problem(route, 500).catch(() => {});
  });
  await page.getByRole('button', { name: 'Save as a trip' }).click();
  const dlg = page.locator('dialog.dialog[open]');
  await dlg.locator('#trip-name').fill('Made-up trip');
  const sent = page.waitForRequest((r) => r.method() === 'POST' && new URL(r.url()).pathname === '/api/v1/trips');
  await dlg.getByRole('button', { name: 'Save', exact: true }).click();
  await sent;
  // (on its own page it stays until the answer is in)
  await page.keyboard.press('Escape');
  assert.equal(await dlg.count(), 1);
  await follow(page, '/cars/c1/drives?preset=30d');
  await ready(page, 'drives');
  await usable(page);
  release();
  await page.locator('.flash-note', { hasText: /What you did on “Trip” did not work/ }).waitFor({ timeout: 15000 });
  assert.equal(await page.locator('dialog[open]').count(), 0);
}));

test('a session that ends takes the price editor away: the sign-in page can be used', RUN, () => withPage(async ({ page, context, origin }) => {
  const signIn = async () => {
    await ready(page, 'sign-in');
    await page.fill('input[name="name"]', 'admin');
    await page.fill('input[name="password"]', 'sentry-mate-dev');
    await page.keyboard.press('Enter');
  };
  await page.goto(`${origin}/cars/c1/charges?preset=30d`);
  await signIn();
  await ready(page, 'charges');
  const [charge] = await chargeAtPlace(context, origin);
  for (const [url, id, opener, saves] of [[charge, 'charge', '.set-price'], ['/places?place=p11', 'places', '.pl-dated button'], ['/places?place=p11', 'places', '.pl-dated button', true]]) {
    await open(page, origin + url, id);
    let release = null;
    if (saves) {
      release = await holdSave(page, 'p11', (route) => route.abort());
      const dlg = await typePrice(page, '0.79');
      const sent = page.waitForRequest(isSave('p11'));
      await dlg.getByRole('button', { name: 'Save prices' }).click();
      await sent;
    } else {
      await page.locator(opener).click();
      await page.locator('dialog.pp-dialog[open]').waitFor({ timeout: 15000 });
    }
    await page.evaluate(async () => {
      await fetch('/api/v1/session', { method: 'DELETE', headers: { 'X-Sentry-Mate': '1' } });
      const api = await import('/shared/api.js');
      await api.get('me', null, { maxAgeMs: 0 }).catch(() => {});
    }).catch(() => {});
    await ready(page, 'sign-in');
    await noDialog(page);
    await page.locator('input[name="name"]').click({ timeout: 10000 });
    if (saves) await page.locator('.flash-note', { hasText: /You were signed out before your last change on “Places” was done/ }).waitFor({ timeout: 15000 });
    release?.();
    await signIn();
    await ready(page, id);
  }
}, ['--signed-out']));

/* ------------------------------------------------------------------ 4, 5: Efficiency */

const csvCells = (line) => [...line.matchAll(/("(?:[^"]|"")*"|[^,]*)(?:,|$)/g)].map((m) => m[1].replace(/^"|"$/g, '').replace(/""/g, '"'));

for (const [units, distance] of [[{ distance: 'km', temperature: 'c' }, 'km'], [{ distance: 'mi', temperature: 'f' }, 'mi']]) {
  test(`Efficiency: the CSV of a temperature group's drives has the figures on screen (${distance})`, RUN, () => withPage(async ({ page, context, origin }) => {
    await patchJson(context, `${origin}/api/v1/me/preferences`, { units });
    await open(page, `${origin}/cars/c1/efficiency?preset=30d`, 'efficiency');
    await page.locator('.ef-bytemp-tbl tbody button[aria-pressed]').first().click();
    const row = page.locator('.ef-group tbody tr').first();
    await row.waitFor({ timeout: 30000 });
    const [dl] = await Promise.all([page.waitForEvent('download', { timeout: 15000 }), page.locator('.ef-group .csv-btn').click()]);
    const lines = fs.readFileSync(await dl.path(), 'utf8').replace('\ufeff', '').split('\r\n').filter(Boolean);
    const head = csvCells(lines[0]), first = csvCells(lines[1]);
    const shown = await row.evaluate((e) => [...e.cells].map((c) => c.innerText));
    ['Outside', 'Distance', 'Consumption', 'Average speed'].forEach((label, i) => {
      const at = head.findIndex((l) => l.startsWith(`${label} (`));
      assert.ok(at >= 0, `${label} with its unit in ${lines[0]}`);
      const m = /[-\u2212]?[\d,]+(?:\.(\d+))?/.exec(shown[2 + i]);
      assert.ok(m, `${label} on screen: ${shown[2 + i]}`);
      assert.notEqual(first[at], '', `${label} is filled in`);
      const want = Number(m[0].replace('\u2212', '-').replace(/,/g, ''));
      assert.ok(Math.abs(Number(first[at]) - want) <= 0.5 * 10 ** -(m[1] || '').length + 1e-3, `${label}: ${first[at]} in the file, ${shown[2 + i]} on screen`);
    });
    assert.match(head.find((l) => l.startsWith('Distance (')), new RegExp(`\\(${distance}\\)`));
  }));
}

test('Efficiency: the answer of a shortest drive picked before does not replace the newer one', RUN, () => withPage(async ({ page, origin }) => {
  await open(page, `${origin}/cars/c1/efficiency?preset=30d`, 'efficiency');
  const { wait, release } = gate();
  let done = 0;
  await page.route((u) => u.pathname === '/api/v1/cars/c1/efficiency', async (route) => {
    const min = Math.round(Number(new URL(route.request().url()).searchParams.get('min_distance_km')));
    const got = await whole(route);
    got.json.drives = min === 5 ? 5005 : 2525;
    if (min === 5) await wait;
    await route.fulfill(got);
    if (min === 5) done++;
  });
  const pick = (n) => page.getByRole('group', { name: 'Minimum drive distance' }).getByRole('button', { name: new RegExp(`^${n}\\s`) }).click();
  const asked = page.waitForRequest((r) => /\/cars\/c1\/efficiency\?/.test(r.url()));
  await pick(5);
  await asked;
  await pick(25);
  const figures = page.locator('.ef-cons-figs');
  await figures.getByText(/2,525 drives/).waitFor({ timeout: 15000 });
  release();
  while (!done) await page.waitForTimeout(50);
  await page.waitForTimeout(500);
  assert.match(await figures.innerText(), /2,525 drives/);
}));

test('Efficiency: a car unticked before its comparison came does not come back', RUN, () => withPage(async ({ page, origin }) => {
  await open(page, `${origin}/cars/c1/efficiency?preset=30d`, 'efficiency');
  const { wait, release } = gate();
  let done = 0;
  await page.route((u) => u.pathname === '/api/v1/compare', async (route) => { await wait; await route.continue(); done++; });
  // (the menu closes by Escape and by a press beside it)
  const menu = page.locator('.ef-cars-menu'), opener = page.locator('.ef-cars-pop > summary');
  await opener.click();
  await page.keyboard.press('Escape');
  assert.equal(await menu.isVisible(), false);
  await opener.click();
  await page.locator('.efficiency-page h1').first().click();
  assert.equal(await menu.isVisible(), false);
  await opener.click();
  const box = page.locator('.ef-cars-list input[type="checkbox"]').first();
  const asked = page.waitForRequest((r) => new URL(r.url()).pathname === '/api/v1/compare');
  await box.check();
  await asked;
  await box.uncheck();
  assert.equal(await page.locator('.ef-compare').count(), 0);
  release();
  while (!done) await page.waitForTimeout(50);
  await page.waitForTimeout(1000);
  assert.equal(await page.locator('.ef-compare').count(), 0);
}));

/* ------------------------------------------------------------------ 6, 8: the place editor */

test('a place priced in a currency outside the list shows it, and sends a price only when it was changed', RUN, () => withPage(async ({ page, context, origin }) => {
  const url = `${origin}/api/v1/places/p5`;
  const place = await getJson(context, url);
  await patchJson(context, url, { version: place.version, price: { currency: 'PLN', per_kwh: 1.1, per_minute: null, rates: [], session_fee: null } });
  /** Opens the place, makes the change, saves, and gives what was sent. */
  const change = async (edit) => {
    await open(page, `${origin}/places?place=p5`, 'places');
    const currency = page.locator('main select[name="currency"]');
    assert.equal(await currency.inputValue(), 'PLN');
    await edit(currency);
    const sent = page.waitForRequest(isSave('p5'));
    const saved = page.waitForResponse((r) => isSave('p5')(r.request()));
    await page.locator('main button[type="submit"]').first().click();
    const body = (await sent).postDataJSON();
    assert.equal((await saved).status(), 200);
    return body;
  };
  const named = await change(() => page.fill('main input[name="name"]', 'Warehouse'));
  assert.equal(named.name, 'Warehouse');
  assert.equal('price' in named, false, 'a change of name sends no price');
  const priced = await change((currency) => currency.selectOption('USD'));
  assert.equal(priced.price.currency, 'USD');
}));

test('unsaved place edits are asked about before a move to another page', RUN, () => withPage(async ({ page, origin }) => {
  await open(page, `${origin}/places`, 'places');
  const editor = async () => {
    await follow(page, '/places?place=p5');
    await page.locator('main input[name="name"]').waitFor({ timeout: 30000 });
    await ready(page, 'places');
  };
  await editor();
  await page.fill('main input[name="name"]', 'Warehouse');
  const dlg = page.locator('dialog[open]', { hasText: 'Leave without saving?' });
  for (const [what, move] of [
    ['the menu', () => page.locator('.nav-link[data-page="fleet"]').click()],
    ['the breadcrumb', () => page.locator('.crumbs a[href^="/places"]').click()],
    ['Back', () => back(page)],
  ]) {
    await move();
    await dlg.waitFor({ timeout: 10000 }).catch(async (e) => { throw new Error(`${what}: not asked, at ${await address(page)}`, { cause: e }); });
    await dlg.getByRole('button', { name: 'Cancel' }).click();
    // (gone from the page, not only closed: the answer counts from the close event on, a frame later)
    await page.waitForFunction(() => !document.querySelector('dialog.dialog'), null, { timeout: 10000 });
    assert.equal(await address(page), '/places?place=p5', `${what}: the address stays`);
    assert.equal(await page.inputValue('main input[name="name"]'), 'Warehouse', `${what}: the edit stays`);
  }
  await back(page);
  await dlg.waitFor({ timeout: 10000 });
  await dlg.getByRole('button', { name: 'Leave', exact: true }).click();
  await page.waitForFunction(() => location.pathname === '/places' && !location.search && document.documentElement.dataset.ready === 'places', null, { timeout: 30000 });
  await noDialog(page);

  // nothing changed: nothing is asked
  await editor();
  await page.locator('.nav-link[data-page="fleet"]').click();
  await ready(page, 'fleet');
  await back(page);
  await ready(page, 'places');
  await back(page);
  await page.waitForFunction(() => !location.search && document.documentElement.dataset.ready === 'places', null, { timeout: 30000 });
  assert.equal(await page.locator('dialog[open]').count(), 0);
}));

/* ------------------------------------------------------------------ 7: words */

test('Logbook: only the first drive of the car is called the first', RUN, () => withPage(async ({ page, origin }) => {
  await edited(page, '/api/v1/cars/c1/logbook', (d) => { for (const r of d.items || []) { r.continuity_gap_km = null; if (r.seq === 1) r.prev_end_ms = null; } });
  await open(page, `${origin}/cars/c1/logbook?preset=7d`, 'logbook');
  const rows = await page.locator('main tbody tr', { has: page.locator('.lb-seq') }).evaluateAll((list) => list.map((e) => [
    e.querySelector('.lb-seq').textContent, [...e.querySelectorAll('.faint')].map((x) => x.textContent).filter((t) => t === 'first' || t === 'not known')]));
  assert.ok(rows.length > 1);
  for (const [seq, words] of rows) assert.deepEqual(words, [seq === '1' ? 'first' : 'not known'], `drive ${seq}`);
}));

test('Timeline: a row with only a battery % at its end shows no change', RUN, () => withPage(async ({ page, origin }) => {
  await edited(page, '/api/v1/cars/c1/timeline', (d) => { for (const r of d.items || []) if ('soc_delta_pct' in r) r.soc_delta_pct = null; });
  await open(page, `${origin}/cars/c1/timeline?preset=7d`, 'timeline');
  const drives = await page.locator('.tl-rows .tl-item[data-kind="drive"]').allInnerTexts();
  assert.ok(drives.some((t) => /%\s+at the end/.test(t)), 'a drive says its % at the end');
  for (const t of drives) assert.doesNotMatch(t, /%\s*→/);
}));

test('a period picked by hand keeps its capitals in a sentence', RUN, () => withPage(async ({ page, origin }) => {
  const from = Date.UTC(2026, 10, 1, 8), to = Date.UTC(2026, 10, 10, 8);
  await open(page, `${origin}/cars/c1/charges?from=${from}&to=${to}&q=zzzz`, 'charges');
  assert.match(await page.locator('main').innerText(), /No charge in Nov\b/);
  await open(page, `${origin}/cars/c1/charges?preset=30d&q=zzzz`, 'charges');
  assert.match(await page.locator('main').innerText(), /No charge in last 30 days\b/);
}));

test('Battery: Compare cars promises what its page shows', RUN, () => withPage(async ({ page, origin }) => {
  await open(page, `${origin}/cars/c1/battery`, 'battery');
  const link = page.getByRole('link', { name: 'Compare cars' });
  assert.doesNotMatch(await link.getAttribute('href'), /metric/);
  assert.match(await link.getAttribute('href'), /[?&]cars=current\b/, 'the cars still owned: a sold one is compared when asked for');
  assert.doesNotMatch(await link.getAttribute('title'), /capacity|range/i);
}));

/* ------------------------------------------------------------------ 9: pins in two tabs */

test('Fleet: a car pinned in one tab stays pinned when another tab pins one too', RUN, () => withPage(async ({ page, context, origin }) => {
  const had = (await getJson(context, `${origin}/api/v1/me/preferences`)).pinned_cars;
  await open(page, `${origin}/`, 'fleet');
  const other = await context.newPage();
  await open(other, `${origin}/`, 'fleet');
  const free = page.locator('.fleet-table .pin-btn[aria-pressed="false"]');
  const names = (await free.evaluateAll((list) => list.map((b) => b.getAttribute('aria-label').replace(/^Pin /, '')))).slice(0, 2);
  assert.equal(names.length, 2, 'two cars to pin');
  const pin = (p, name) => p.getByRole('button', { name: `Pin ${name}`, exact: true });
  const pinned = (p, name) => p.getByRole('button', { name: `Unpin ${name}`, exact: true });
  await pin(page, names[0]).click();
  await pinned(other, names[0]).waitFor({ timeout: 15000 });
  await pin(other, names[1]).click();
  await pinned(other, names[1]).waitFor({ timeout: 15000 });
  await pinned(page, names[1]).waitFor({ timeout: 15000 });
  assert.equal(await pinned(other, names[0]).count(), 1);
  const now = (await getJson(context, `${origin}/api/v1/me/preferences`)).pinned_cars;
  assert.equal(now.length, had.length + 2, `${had} and two more: ${now}`);
}));

/* ------------------------------------------------------------------ 10: two purposes, one after the other */

test('Logbook: a purpose saved while the list is read again shows', RUN, () => withPage(async ({ page, context, origin }) => {
  await open(page, `${origin}/cars/c1/logbook?preset=30d`, 'logbook');
  const { wait, release } = gate();
  let url = null;
  const first = new Promise((resolve) => {
    page.route((u) => u.pathname === '/api/v1/cars/c1/logbook', async (route) => {
      if (url) { await route.continue(); return; }
      url = route.request().url();
      const got = await whole(route); // read before the second purpose is saved
      resolve();
      await wait;
      await route.fulfill(got);
    });
  });
  const row = (n) => page.locator('main tbody tr', { has: page.locator('.lb-edit') }).nth(n);
  const save = async (n, note) => {
    await row(n).locator('.lb-edit').click();
    const dlg = page.locator('dialog[open]');
    const purpose = dlg.locator('select[name="purpose"]');
    await purpose.selectOption(await purpose.inputValue() === 'private' ? 'business' : 'private');
    await dlg.locator('textarea[name="note"]').fill(note);
    await dlg.locator('button[type="submit"]').click();
    await noDialog(page);
  };
  await save(0, 'Garden centre');
  await first;
  await save(1, 'Paint shop');
  release();
  await row(1).locator('.lb-note', { hasText: 'Paint shop' }).waitFor({ timeout: 15000 });
  assert.equal(await row(0).locator('.lb-note').innerText(), 'Garden centre');
  const totals = (await getJson(context, url)).totals_by_purpose;
  for (const k of ['private', 'business']) {
    assert.match(await page.locator(`.lb-total.lb-p--${k} .explain`).innerText(), new RegExp(`^${totals[k].drives} drives? `), k);
  }
}));

/* ------------------------------------------------------------------ the frame: finder, switcher, settings, words */

test('Back closes the page finder and the car switcher with the page they were opened over', RUN, () => withPage(async ({ page, origin }) => {
  await open(page, `${origin}/cars/c1/drives`, 'drives');
  for (const [keys, dialog] of [['/', 'dialog.menu-panel[open]'], ['Control+k', 'dialog.switcher[open]']]) {
    await follow(page, '/cars/c1/charges');
    await ready(page, 'charges');
    await page.keyboard.press(keys);
    await page.locator(dialog).waitFor({ timeout: 10000 });
    await back(page);
    await ready(page, 'drives');
    assert.equal(await page.locator('dialog[open]').count(), 0, dialog);
  }
}));

test('the car switcher: Enter right after typing waits for the cars that match', RUN, () => withPage(async ({ page, context, origin }) => {
  await open(page, `${origin}/cars/c1/drives`, 'drives');
  // a car whose name finds it first, and which is not the first of the list
  const { items } = await getJson(context, `${origin}/api/v1/cars?sort=custom&limit=8`);
  let want = null;
  for (const c of items.slice(1)) {
    const found = await getJson(context, `${origin}/api/v1/cars?sort=custom&limit=8&search=${encodeURIComponent(c.name)}`);
    if (c.id !== 'c1' && found.items[0]?.id === c.id) { want = c; break; }
  }
  assert.ok(want, 'a car to look for');
  const { wait, release } = gate();
  await page.route((u) => u.pathname === '/api/v1/cars' && u.searchParams.has('search'), async (route) => { await wait; await route.continue().catch(() => {}); });
  await page.keyboard.press('Control+k');
  const dlg = page.locator('dialog.switcher[open]');
  await dlg.locator('.sw-opt').first().waitFor({ timeout: 15000 });
  await page.keyboard.type(want.name);
  await page.keyboard.press('Enter');
  await page.waitForTimeout(500);
  assert.equal(await dlg.count(), 1, 'no car of the list before is opened');
  assert.equal(await address(page), '/cars/c1/drives');
  release();
  await page.waitForFunction((id) => location.pathname === `/cars/${id}/drives`, want.id, { timeout: 15000 });
  await noDialog(page);
}));

test('two settings changed right after each other: neither puts the other back, whichever answer comes last or fails', RUN, () => withPage(async ({ page, context, origin }) => {
  await open(page, `${origin}/cars/c1/drives`, 'drives');
  const base = await getJson(context, `${origin}/api/v1/me/preferences`);
  const other = { distance: base.units.distance === 'km' ? 'mi' : 'km', pressure: base.units.pressure === 'bar' ? 'psi' : 'bar' };
  const theme = base.theme === 'light' ? 'dark' : 'light', size = base.interface_size === 125 ? 110 : 125;
  const held = { theme: gate(), size: gate() };
  await page.route((u) => u.pathname === '/api/v1/me/preferences', async (route) => {
    const patch = route.request().method() === 'PATCH' ? route.request().postDataJSON() : null;
    if (patch?.theme) { // asked first, answered last: without the units, as it was saved before them
      await held.theme.wait;
      await route.fulfill({ json: { ...base, theme } });
    } else if (patch?.units?.distance) await route.fulfill({ json: { ...base, units: { ...base.units, distance: other.distance } } });
    else if (patch?.interface_size) { await held.size.wait; await problem(route, 500); }
    else if (patch?.units?.pressure) await route.fulfill({ json: { ...base, theme, units: { ...base.units, ...other } } });
    else if (patch) await route.fulfill({ json: base }); // (the car opened last: not this test's)
    else await route.fallback();
  });
  const now = () => page.evaluate(async () => { const p = (await import('/core/prefs.js')).getPrefs(); return { theme: p.theme, distance: p.units.distance, pressure: p.units.pressure, size: p.interface_size }; });
  const later = () => page.evaluate(async () => { await window.__first; });
  await page.evaluate(async ([t, d]) => {
    const { savePrefs } = await import('/core/prefs.js');
    window.__first = savePrefs({ theme: t });
    await savePrefs({ units: { distance: d } });
  }, [theme, other.distance]);
  const both = { theme, distance: other.distance, pressure: base.units.pressure, size: base.interface_size };
  assert.deepEqual(await now(), both, 'the one still being saved stays');
  held.theme.release();
  await later();
  assert.deepEqual(await now(), both, 'the older answer comes last');

  await page.evaluate(async ([s, p]) => {
    window.__first = (await import('/core/account.js')).setSize(s);
    await (await import('/core/prefs.js')).savePrefs({ units: { pressure: p } });
  }, [size, other.pressure]);
  assert.equal((await now()).size, size);
  held.size.release();
  await later();
  assert.deepEqual(await now(), { ...both, pressure: other.pressure }, 'only the size that could not be saved goes back');
  await page.locator('.flash-note', { hasText: 'Could not save the Interface size, so it is back to what it was' }).waitFor({ timeout: 10000 });
}));

test('a server fault is told in the server\'s own words when it has some', RUN, () => withPage(async ({ page, origin }) => {
  await open(page, `${origin}/cars/c1/drives`, 'drives');
  const words = async (answer) => {
    await page.route((u) => u.pathname === '/api/v1/made-up', (route) => route.fulfill(answer));
    return page.evaluate(async () => {
      const [api, { errorWords }] = await Promise.all([import('/shared/api.js'), import('/core/states.js')]);
      try { await api.get('made-up'); } catch (e) { return errorWords(e).text; }
      return null;
    });
  };
  assert.equal(await words({ status: 507, json: { error: { code: 'no_space', message: 'The made-up disk is full.' } } }), 'The made-up disk is full.');
  assert.match(await words({ status: 500, json: { error: { code: 'server_error', message: 'The server had a problem with this request.' } } }), /look at Data health/);
  assert.match(await words({ status: 502, contentType: 'text/html', body: '<h1>Bad gateway</h1>' }), /look at Data health/);
}));

test('a map without tiles offers what the person signed in now may do, not the one before', RUN, () => withPage(async ({ page, origin }) => {
  await open(page, `${origin}/cars/c1/drives`, 'drives');
  let role = 'admin';
  await edited(page, '/api/v1/me', (me) => { me.role = role; });
  const note = (want) => page.evaluate(async (re) => {
    const [api, { noTilesNote }] = await Promise.all([import('/shared/api.js'), import('/shared/maptiles.js')]);
    api.invalidate(); // (as signing out does)
    const box = noTilesNote({ kind: 'none', why: 'No made-up map.' });
    for (let i = 0; i < 100 && !new RegExp(re).test(box.textContent); i++) await new Promise((r) => { setTimeout(r, 50); });
    return box.textContent;
  }, want);
  assert.match(await note('Use the online map'), /Use the online map/);
  role = 'watch';
  assert.match(await note('Ask an admin'), /Ask an admin/);
  role = 'admin';
  assert.match(await note('Use the online map'), /Use the online map/);
}));

test('too many requests take no page out of the menu', RUN, () => withPage(async ({ page, origin }) => {
  await open(page, `${origin}/cars/c1/drives`, 'drives');
  let status = 200;
  await page.route((u) => u.pathname === '/api/v1/account/car-control', (route) => (status === 200
    ? route.fulfill({ json: { cars: [{ car: 'c1', role: 'admin', sched: 'edit', paired: true }] } }) : problem(route, status)));
  const level = () => page.evaluate(async () => { const m = await import('/core/control-access.js'); await m.refreshAccess({ fresh: true }); return m.schedLevel('c1'); });
  assert.equal(await level(), 'edit');
  for (status of [429, 408, 503]) assert.equal(await level(), 'edit', String(status));
  status = 403;
  assert.equal(await level(), 'none');
}));

test('Copy in a browser that does not allow it selects the text, or says it', RUN, () => withPage(async ({ page, origin }) => {
  await open(page, `${origin}/cars/c1/drives`, 'drives');
  await page.evaluate(async () => {
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: undefined });
    const { copyBtn, pasteRow } = await import('/core/copy.js');
    const field = document.createElement('input');
    field.value = 'made/up/prefix';
    const box = (id, ...kids) => { const d = document.createElement('div'); d.id = id; d.append(...kids); return d; };
    document.querySelector('main').prepend(box('copy-made-up', box('cp-row', pasteRow('Address', '192.0.2.1')), box('cp-field', field, copyBtn('made/up/prefix', 'Copy prefix')),
      box('cp-none', copyBtn('nowhere/shown', 'Copy prefix'))));
  });
  const press = (id) => page.locator(`#${id} button`).evaluate((b) => b.click());
  const note = (text) => page.locator('.flash-note', { hasText: text }).waitFor({ timeout: 10000 });
  await press('cp-row');
  await note('press Ctrl+C');
  assert.equal(await page.evaluate(() => String(getSelection())), '192.0.2.1');
  await press('cp-field');
  await page.waitForFunction(() => { const i = document.querySelector('#cp-field input'); return document.activeElement === i && i.selectionEnd - i.selectionStart === i.value.length; }, null, { timeout: 10000 });
  await press('cp-none');
  await note('nowhere/shown');
}));

/* ------------------------------------------------------------------ 8: drives, trips and statistics */

const bare = (name) => ({ lat: 10.5, lon: -30.5, place: null, label: name, address: { short: name, locality: null, region: null, country_code: null } });
const times = (text, word) => text.split(word).length - 1;
const metricOf = (page, box, label) => page.locator(`${box} .metric`, { has: page.locator('.metric-label', { hasText: new RegExp(`^${label}$`) }) });

test('Drives: an end with no saved place shows its address once, lost frames are said, an old basis link shows figures', RUN, () => withPage(async ({ page, origin }) => {
  let asked = null;
  await edited(page, '/api/v1/cars/c1/drives', (d, url) => {
    if (!url.searchParams.has('flags')) asked = url.searchParams.get('efficiency');
    for (const x of d.items || []) {
      x.start = bare('Testville, XA');
      if (x.end_ms) x.end = bare('Sampletown, XA');
      x.sources = [{ kind: 'smo', label: 'Data from SMO' }];
      x.flags = { ...x.flags, in_progress: false, provisional: false, gap_ms: 0, lost_frames: null };
    }
  });
  await open(page, `${origin}/cars/c1/drives?preset=30d&efficiency=hill_corrected`, 'drives');
  assert.notEqual(asked, 'hill_corrected');
  assert.doesNotMatch(await page.locator('main').innerText(), /hill corrected/i);
  const routes = await page.locator('.drives-table td.col-route').allTextContents();
  assert.ok(routes.length > 0);
  for (const t of routes) assert.equal(times(t, 'Testville, XA'), 1, t);
  // (a drive that ended: the newest one is still under way and has no end to name)
  const ends = page.locator('.drives-table td.col-route .cell-text', { hasText: 'Sampletown, XA' }).first();
  assert.equal(await ends.evaluate((e) => e.children.length), 2, 'the destination has a line of its own');
  assert.match(await ends.getAttribute('title'), /From Testville, XA\nTo Sampletown, XA/);
  assert.ok(await page.locator('.drives-table .flag-ico[title*="frames were lost"]').count() > 0, 'the list warns');
  const missing = await page.locator('.missing-table tbody').innerText();
  assert.match(missing, /frames were lost/);
  assert.doesNotMatch(missing, /No data for 0/);
}));

test('Drive: addresses once, no blame on the car, and Try again unless the drive is not there', RUN, () => withPage(async ({ page, context, origin }) => {
  const id = (await getJson(context, `${origin}/api/v1/cars/c1/drives?limit=5&summary=0`)).items.find((d) => d.end_ms).id;
  const one = `/api/v1/cars/c1/drives/${id}`;
  await edited(page, one, (d) => {
    d.start = bare('Testville, XA'); d.end = bare('Sampletown, XA'); d.hvac_kwh = null;
    d.sources = [{ kind: 'smo', label: 'Data from SMO' }];
    d.flags = { ...d.flags, gap_ms: 0, lost_frames: null };
  });
  await edited(page, '/api/v1/cars/c1/series', (d) => {
    for (const k of ['setpoint_left_c', 'setpoint_right_c', 'climate', 'fan_level', 'battery_heat_kw']) if (d.values?.[k]) d.values[k] = d.t_ms.map(() => null);
  });
  await open(page, `${origin}/cars/c1/drives/${id}`, 'drive');
  const [a, b] = await page.locator('.route-end').allTextContents();
  assert.deepEqual([times(a, 'Testville, XA'), times(b, 'Sampletown, XA')], [1, 1]);
  assert.doesNotMatch(await page.locator('.drive-figures').innerText(), /Not sent by this car/);
  assert.equal(await page.locator('.drive-figures .metric-label', { hasText: 'Climate' }).count(), 0, 'no climate energy: no figure for it');
  assert.match(await page.locator('.drive-odo').innerText(), /frames were lost/);
  assert.deepEqual((await page.locator('.drive-charts .chart-note').allTextContents()).filter((t) => /does not send (its set points|the climate|battery heating)/.test(t)), []);
  assert.equal(await page.locator('.drive-charts .chart-block:is([data-series="hvac"], [data-series="heat"])').count(), 0, 'no chart without a value');
  for (const [status, tries] of [[500, 1], [404, 0]]) {
    await page.route((u) => u.pathname === one, (route) => problem(route, status));
    await page.goto(`${origin}/cars/c1/drives/${id}`);
    const alert = page.locator('main [role="alert"]').first();
    await alert.waitFor({ timeout: 30000 });
    assert.equal(await alert.getByRole('button', { name: 'Try again' }).count(), tries, `${status}`);
  }
}));

test('Drives: a rebuild that takes long is said to go on, followed, and the lists load again', RUN, () => withPage(async ({ page, origin }) => {
  let pending = true, reads = 0;
  await page.route((u) => u.pathname === '/api/v1/cars/c1/rebuild', (route) => route.fulfill({ status: 200, json: { car: 'c1', job: 7, status: 'running', logs_read: 3, logs_total: 90 } }));
  await edited(page, '/api/v1/cars/c1/health', (d) => { d.rebuild_pending = pending; });
  page.on('request', (r) => { if (new URL(r.url()).pathname === '/api/v1/cars/c1/drives') reads += 1; });
  await open(page, `${origin}/cars/c1/drives?preset=30d`, 'drives');
  const btn = page.locator('.rebuild-btn');
  await btn.click();
  await page.getByText(/goes on by itself/).first().waitFor({ timeout: 15000 });
  assert.equal(await btn.isDisabled(), true);
  assert.equal(await page.getByText(/Rebuilt from/).count(), 0);
  const before = reads;
  pending = false;
  await page.getByText(/The rebuild is over/).first().waitFor({ timeout: 20000 });
  await page.waitForFunction(() => document.querySelector('.rebuild-btn')?.disabled === false, null, { timeout: 20000 });
  assert.ok(reads > before, 'the lists were read again');
}));

test('Drives: the patterns without a place that was ticked and unticked do not replace the newer ones', RUN, () => withPage(async ({ page, origin }) => {
  await open(page, `${origin}/cars/c1/drives?preset=30d`, 'drives');
  const { wait, release } = gate();
  let asked = null;
  const seen = new Promise((r) => { asked = r; });
  await page.route((u) => u.pathname === '/api/v1/cars/c1/drive-stats' && u.searchParams.has('exclude_places'), async (route) => {
    const got = await whole(route);
    got.json.count = 12345;
    asked();
    await wait;
    await route.fulfill(got);
  });
  await page.locator('.excl-btn').click();
  const box = page.locator('.excl-list input').first();
  await box.check();
  await seen;
  await box.uncheck();
  const late = page.waitForResponse((r) => new URL(r.url()).searchParams.has('exclude_places'), { timeout: 15000 });
  release();
  await late;
  await page.waitForTimeout(500);
  assert.doesNotMatch(await page.locator('.patterns').innerText(), /12,345/);
}));

test('Drives: energy no drive knows is a dash, not 0', RUN, () => withPage(async ({ page, origin }) => {
  await edited(page, '/api/v1/cars/c1/drives', (d) => { if (d.summary) Object.assign(d.summary, { count: 4, without_energy: 4, energy_kwh: 0, energy_measured_kwh: 0, energy_estimated_kwh: 0, wh_per_km: null }); });
  await edited(page, '/api/v1/cars/c1/drive-stats', (d) => { Object.assign(d, { count: 4, without_energy: 4, energy_kwh: 0 }); });
  await open(page, `${origin}/cars/c1/drives?preset=30d`, 'drives');
  for (const [box, label] of [['.drives-metrics', 'Energy'], ['.drives-metrics', 'Consumption'], ['.pattern-grid', 'Energy'], ['.pattern-grid', 'Energy per day']]) {
    assert.match(await metricOf(page, box, label).locator('.metric-value').innerText(), /^\s*—/, `${box} ${label}`);
  }
}));

test('Drives: a number below 0 is no filter', RUN, () => withPage(async ({ page, origin }) => {
  await open(page, `${origin}/cars/c1/drives?preset=30d`, 'drives');
  const asked = [];
  page.on('request', (r) => { const u = new URL(r.url()); if (u.pathname === '/api/v1/cars/c1/drives') asked.push(u.searchParams.get('min_distance_km')); });
  await page.locator('main input[aria-label^="Shortest drive"]').fill('-3');
  await page.waitForTimeout(900);
  assert.deepEqual(asked.filter((v) => v != null), []);
  assert.equal(await page.locator('main tbody [role="alert"]').count(), 0);
}));

test('Trip: drives that know no energy say so, and an invoice is named in words', RUN, () => withPage(async ({ page, origin }) => {
  await edited(page, '/api/v1/cars/c1/trip', (d) => {
    d.energy_kwh = { ...d.energy_kwh, drive_net: null, gross: null };
    d.wh_per_km = { net: null, gross: null };
  });
  await edited(page, '/api/v1/cars/c1/charges', (d) => { for (const c of d.items || []) c.cost = { amount: 5, currency: 'USD', source: 'tesla_invoice' }; });
  await open(page, `${origin}/cars/c1/trip?preset=30d`, 'trip');
  for (const label of ['Net consumption', 'Gross consumption']) {
    assert.match(await metricOf(page, '.trip-fig-grid', label).innerText(), /No drive here recorded its energy/, label);
  }
  await page.locator('.trip-table--charges [title="Cost: Tesla invoice"]').first().waitFor({ timeout: 15000 });
}));

test('Statistics: unknown energy is a dash, the gaps are the server\'s, one period is no record', RUN, () => withPage(async ({ page, origin }) => {
  let row = { drives: 3, drives_with_energy: 0, distance_odometer_km: 100, distance_logged_km: 104, distance_not_logged_km: 7, distance_with_energy_km: 0,
    energy_used_kwh: null, net_wh_per_km: null, gross_wh_per_km: null, overhead_pct: null, charges: 5, charges_with_grid: 2, energy_added_kwh: 60, energy_grid_kwh: 20 };
  await edited(page, '/api/v1/cars/c1/statistics', (d) => { d.items = (d.items || []).slice(0, 1).map((r) => ({ ...r, ...row })); d.next = null; });
  await open(page, `${origin}/cars/c1/statistics?preset=30d`, 'statistics');
  assert.match(await metricOf(page, '.st-totals', 'Energy used').innerText(), /—[\s\S]*No drive recorded its energy/);
  assert.match(await page.locator('.st-table tbody td[data-label="Energy driving"]').first().innerText(), /^\s*—/);
  assert.match(await metricOf(page, '.st-totals', 'Distance').locator('.explain').innerText(), /not logged/);
  assert.match(await metricOf(page, '.st-totals', 'Energy added').locator('.explain').innerText(), /over 2 of 5 charges/);

  row = { drives: 10, drives_with_energy: 9, distance_logged_km: 1000, distance_with_energy_km: 900, energy_used_kwh: 180, net_wh_per_km: 200, gross_wh_per_km: 220 };
  await open(page, `${origin}/cars/c1/statistics?preset=30d`, 'statistics');
  assert.match(await metricOf(page, '.st-totals', 'Energy used').locator('.explain').innerText(), /energy of 9 of 10 drives/);
  assert.doesNotMatch(await page.locator('main').innerText(), /Most efficient/);
}));
