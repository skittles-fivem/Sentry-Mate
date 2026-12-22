// Pages in use, in Chromium on the dev API server: a filter whose list fails says so, the place price editor waits
// for its answer and leaves with its page, the CSV of a temperature group, answers that come after a newer choice, a
// currency outside the list, a few words, unsaved place edits, pins made in two tabs, and two logbook purposes saved
// one after the other. Made-up data.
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
    await context.close();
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
    await answer(route).catch(() => {}); // (the page was left: the request is gone)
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

  for (const held of [false, true]) {
    await open(page, `${origin}/places`, 'places');
    await follow(page, '/places?place=p11');
    await page.locator('.pl-dated button').waitFor({ timeout: 30000 });
    await ready(page, 'places');
    let release = null;
    if (held) {
      release = await holdSave(page, 'p11', (route) => route.abort());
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
    release?.();
  }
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
  for (const [url, id, opener] of [[charge, 'charge', '.set-price'], ['/places?place=p11', 'places', '.pl-dated button']]) {
    await open(page, origin + url, id);
    await page.locator(opener).click();
    await page.locator('dialog.pp-dialog[open]').waitFor({ timeout: 15000 });
    await page.evaluate(async () => {
      await fetch('/api/v1/session', { method: 'DELETE', headers: { 'X-Sentry-Mate': '1' } });
      const api = await import('/shared/api.js');
      await api.get('me', null, { maxAgeMs: 0 }).catch(() => {});
    }).catch(() => {});
    await ready(page, 'sign-in');
    await noDialog(page);
    await page.locator('input[name="name"]').click({ timeout: 10000 });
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
  await page.locator('.ef-cars-pop > summary').click();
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

test('Logbook: only the first drive of the period is called the first', RUN, () => withPage(async ({ page, origin }) => {
  await edited(page, '/api/v1/cars/c1/logbook', (d) => { for (const r of d.items || []) r.continuity_gap_km = null; });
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
