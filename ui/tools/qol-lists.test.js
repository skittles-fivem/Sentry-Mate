// The lists and past pages of a car in Chromium on the dev server with made-up data, the small things done on them:
// - filters: "Clear filters" on Drives, Charges and Timeline, one kind at a time on the Timeline, the folded filters of
//   Charges on a phone, charges with and without a price;
// - going back: a drive's "Drives" to the list as it was left, a place's editor to the page that opened it;
// - a finger: the first tap on a reading or a day shows it, the second one opens it; the ticked drives' bar stays in view;
// - the period picker's months; the words of Battery, Places and the costs.
// Run: node --test ui/tools/qol-lists.test.js. Skipped when Playwright is not installed.
'use strict';

const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const RUN = { skip: !playwright && 'Playwright is not installed', timeout: 120000 };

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
const DESKTOP = { viewport: { width: 1440, height: 900 } };
const PHONE = { viewport: { width: 375, height: 667 }, isMobile: true, hasTouch: true };

/** A page of its own; body(page) runs on it, and no script error may happen meanwhile. */
async function withPage(view, body) {
  const context = await browser.newContext({ ...view, locale: 'en-US', timezoneId: 'America/Los_Angeles', serviceWorkers: 'block' });
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  try {
    await body(page);
    assert.deepEqual(errors, []);
  } finally { for (const p of context.pages()) await p.unrouteAll({ behavior: 'ignoreErrors' }); await context.close(); }
}
const ready = (page, id) => page.waitForFunction((x) => document.documentElement.dataset.ready === x, id, { timeout: 30000 });
const open = async (page, address, id) => { await page.goto(server.origin + address); await ready(page, id); };
const getJson = async (page, address) => (await page.request.get(`${server.origin}/api/v1/${address}`)).json();
const param = (page, name) => new URL(page.url()).searchParams.get(name);
const urlHas = (page, name, value) => page.waitForFunction(([n, v]) => new URL(location.href).searchParams.get(n) === v, [name, value], { timeout: 15000 });
const plain = (t) => t.replace(/\s+/g, ' ').trim();
const clear = (page) => page.locator('main :is(.filter-bar, .tl-filters) button', { hasText: 'Clear filters' });
/** The JSON answers of one path, each changed by change(body). */
const edited = (page, pathname, change) => page.route((u) => u.pathname === pathname, async (route) => {
  // (the whole answer, never "not changed")
  const { 'if-none-match': _, ...headers } = route.request().headers();
  const res = await route.fetch({ headers }), body = await res.json();
  await route.fulfill({ response: res, json: change(body) ?? body });
});
/** The middle of an element that is brought into view. */
async function middle(loc) {
  await loc.waitFor({ timeout: 20000 });
  await loc.evaluate((e) => e.scrollIntoView({ block: 'center' })); // (clear of the bars over the page)
  const b = await loc.boundingBox();
  return [b.x + b.width / 2, b.y + b.height / 2];
}

/* ------------------------------------------------------------------ filters */

test('Drives: two filters, and Clear filters brings every row back', RUN, () => withPage(DESKTOP, async (page) => {
  await open(page, '/cars/c1/drives?preset=30d', 'drives');
  const rows = page.locator('.drives-table tbody tr:not(.tbl-empty, .tbl-skel)');
  await rows.first().waitFor();
  const all = await rows.count();
  assert.equal(await clear(page).isVisible(), false, 'no filter is on');
  await page.locator('main input[aria-label^="Shortest drive"]').fill('100000');
  await page.locator('main input[aria-label^="Text in the start"]').fill('a');
  await page.locator('.drives-table .tbl-empty').waitFor({ timeout: 15000 });
  await urlHas(page, 'q', 'a');
  await clear(page).click();
  await rows.first().waitFor({ timeout: 15000 });
  await page.waitForFunction((n) => document.querySelectorAll('.drives-table tbody tr:not(.tbl-empty, .tbl-skel)').length === n, all, { timeout: 15000 });
  assert.deepEqual([param(page, 'q'), param(page, 'min_distance')], [null, null]);
  assert.equal(await page.locator('main input[aria-label^="Shortest drive"]').inputValue(), '');
  assert.equal(await clear(page).isVisible(), false);
}));

test('Charges: an empty list names every filter that is on, and Clear filters brings every row back', RUN, () => withPage(DESKTOP, async (page) => {
  await open(page, '/cars/c1/charges?preset=30d', 'charges');
  const rows = page.locator('.charges-table tbody tr:not(.tbl-empty, .tbl-skel)');
  await rows.first().waitFor();
  const all = await rows.count();
  assert.equal(await clear(page).isVisible(), false);
  await page.getByRole('group', { name: 'AC or DC' }).getByRole('button', { name: 'AC', exact: true }).click();
  await page.getByLabel('Lowest cost').fill('100000');
  await page.getByLabel('Shortest charging time (minutes)').fill('2');
  const empty = page.locator('.charges-table .tbl-empty');
  await empty.filter({ hasText: /charging at least 2 min/ }).waitFor({ timeout: 15000 });
  assert.match(plain(await empty.innerText()), /passes every filter that is on: type AC; cost at least 100,000; charging at least 2 min\./);
  await clear(page).click();
  await page.waitForFunction((n) => document.querySelectorAll('.charges-table tbody tr:not(.tbl-empty, .tbl-skel)').length === n, all, { timeout: 15000 });
  assert.deepEqual(['kind', 'min_cost', 'min_dur'].map((k) => param(page, k)), [null, null, null]);
  assert.equal(await page.getByLabel('Lowest cost').inputValue(), '');
  assert.equal(await page.getByRole('group', { name: 'AC or DC' }).getByRole('button', { name: 'AC and DC' }).getAttribute('aria-pressed'), 'true');
}));

test('Timeline: one tap on a kind shows it alone, All and Clear filters bring every kind back', RUN, () => withPage(DESKTOP, async (page) => {
  await open(page, '/cars/c1/timeline?preset=30d', 'timeline');
  const items = page.locator('.tl-rows .tl-item:not(.tl-skel)');
  await items.first().waitFor({ timeout: 20000 });
  const kinds = () => items.evaluateAll((l) => [...new Set(l.map((e) => e.dataset.kind))]);
  const button = (k) => page.locator(`.tl-filters .seg-btn[data-kind="${k}"]`);
  const all = page.locator('.tl-filters .seg-btn', { hasText: /^All$/ });
  assert.ok((await kinds()).length > 1);
  assert.equal(await all.getAttribute('aria-pressed'), 'true');
  const only = (want) => page.waitForFunction((w) => {
    const have = [...new Set([...document.querySelectorAll('.tl-rows .tl-item:not(.tl-skel)')].map((e) => e.dataset.kind))].sort();
    return have.length > 0 && (w ? have.join() === w : have.length > 1);
  }, want, { timeout: 20000 });
  await button('charge').click();
  await only('charge');
  assert.equal(await all.getAttribute('aria-pressed'), 'false');
  await button('drive').click(); // (another one takes its place: they never pile up)
  await only('drive');
  assert.equal(await button('charge').getAttribute('aria-pressed'), 'false');
  await button('drive').click(); // (a second press on it: everything again)
  await urlHas(page, 'kinds', null);
  await only(null);
  assert.equal(await all.getAttribute('aria-pressed'), 'true');
  await button('update').click(); // (installed, offered and gone are one choice)
  await urlHas(page, 'kinds', 'update,update_offered,update_gone');
  assert.equal(await page.locator('.tl-filters .seg-btn[aria-pressed="true"]').count(), 1);
  await all.click();
  await urlHas(page, 'kinds', null);
  await only(null);

  await button('charge').click();
  await page.getByLabel('Text filter').fill('zzzz');
  await urlHas(page, 'q', 'zzzz').catch(() => {}); // (whatever its name in the address)
  await clear(page).click();
  await only(null);
  assert.equal(await page.getByLabel('Text filter').inputValue(), '');
  assert.equal(await all.getAttribute('aria-pressed'), 'true');
  assert.equal(await clear(page).isVisible(), false);
}));

test('Timeline says partly awake and the car has gone quiet, never the names of its buses', RUN, () => withPage(DESKTOP, async (page) => {
  await open(page, '/cars/c1/timeline?preset=7d', 'timeline');
  const text = await page.locator('main').innerText();
  assert.match(text, /the car has gone quiet/);
  assert.match(text, /Partly awake/i);
  assert.doesNotMatch(text, /vehicle bus only|both buses quiet/i);
}));

test('Charges on a phone: the filters used less often are folded, with how many are on', RUN, () => withPage(PHONE, async (page) => {
  await open(page, '/cars/c1/charges?preset=30d', 'charges');
  const more = page.locator('details.chg-more');
  assert.equal(await more.evaluate((e) => e.open), false);
  assert.equal(plain(await more.locator('summary').innerText()), 'More filters');
  assert.equal(await page.getByLabel('Lowest cost').isVisible(), false);
  assert.equal(await page.getByLabel('Text in the place or address').isVisible(), true);
  assert.equal(await page.getByRole('group', { name: 'AC or DC' }).isVisible(), true);

  await open(page, '/cars/c1/charges?preset=30d&kind=ac&min_dur=2&priced=yes', 'charges');
  assert.equal(await more.evaluate((e) => e.open), false);
  assert.match(plain(await more.locator('summary').innerText()), /^More filters ?· 2 on$/);
  await more.locator('summary').click();
  assert.equal(await page.getByLabel('Lowest cost').isVisible(), true);
  assert.equal(await page.getByLabel('Price', { exact: true }).inputValue(), 'yes');
  const wide = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
  assert.ok(wide <= 0, `${wide} px wider than the window`);
}));

/** A car with charges both with and without a price in all its time: { id, unpriced }. */
async function mixedCar(page) {
  for (const c of (await getJson(page, 'cars?limit=200')).items) {
    const t = (await getJson(page, `cars/${c.id}/charges?limit=1`)).totals;
    if (t && t.unpriced > 0 && t.unpriced < t.count) return { id: c.id, unpriced: t.unpriced };
  }
  throw new Error('the made-up data has no car with charges with and without a price (else this checks nothing)');
}

test('Charges with and without a price: the filter, the links to it, and an old address', RUN, () => withPage(DESKTOP, async (page) => {
  const { id, unpriced } = await mixedCar(page);
  const asked = [];
  page.on('request', (r) => { const u = new URL(r.url()); if (u.pathname === `/api/v1/cars/${id}/charges`) asked.push(u.searchParams); });
  await open(page, `/cars/${id}/charges?preset=all`, 'charges');
  const link = page.locator('.charges-summary a', { hasText: 'without a price' });
  assert.equal(plain(await link.innerText()), `${unpriced} without a price`);
  await link.click();
  await urlHas(page, 'priced', 'no');
  await ready(page, 'charges');
  const price = page.getByLabel('Price', { exact: true });
  await page.waitForFunction(() => document.querySelector('main select[aria-label="Price"]')?.value === 'no', null, { timeout: 15000 });
  assert.equal(await page.getByLabel('Lowest cost').isDisabled(), true, 'a charge without a price has no lowest cost');
  await page.waitForFunction((n) => document.querySelector('.charges-summary .metric-value')?.textContent.replace(/\D/g, '') === String(n), unpriced, { timeout: 15000 });
  assert.ok(asked.some((q) => q.get('priced') === 'no'));
  assert.equal(await page.locator('.charges-summary a', { hasText: 'without a price' }).count(), 0, 'the list is already those');
  await price.selectOption('yes');
  await urlHas(page, 'priced', 'yes');
  assert.equal(await page.getByLabel('Lowest cost').isDisabled(), false);
  await page.locator('.charges-summary', { hasText: /priced, 0 without a price/ }).waitFor({ timeout: 15000 });

  // Statistics leads to the same list
  await open(page, `/cars/${id}/statistics?preset=all`, 'statistics');
  const from = page.locator('main a', { hasText: /^[\d,]+ of [\d,]+ charges without a cost$/ });
  assert.equal(plain(await from.innerText()).replace(/,/g, '').split(' ')[0], String(unpriced), 'the page says how many have no cost');
  assert.doesNotMatch(await page.locator('main').innerText(), /\best\. |\$[\d.,]+ (USD )?estimated/, 'and works none out');
  await from.click();
  await ready(page, 'charges');
  assert.equal(param(page, 'priced'), 'no');

  // an address of before: the ones without a price beside a lowest cost
  asked.length = 0;
  await open(page, `/cars/${id}/charges?preset=all&min_cost=1&unpriced=1`, 'charges');
  assert.equal(await price.inputValue(), 'or-none');
  assert.ok(asked.some((q) => q.get('min_cost') === '1' && q.get('include_unpriced') === 'true'));
  await open(page, `/cars/${id}/charges?preset=all`, 'charges');
  assert.equal(await price.locator('option').count(), 3);
}));

test('costs say "per currency" only where there is more than one', RUN, () => withPage(DESKTOP, async (page) => {
  let codes = ['USD'];
  const costs = () => codes.map((currency) => ({ currency, amount: 12.5 }));
  await edited(page, '/api/v1/cars/c1/charges', (d) => { if (d.totals) d.totals.cost_by_currency = costs(); });
  await edited(page, '/api/v1/cars/c1/charging-stats', (d) => {
    d.cost_by_currency = costs();
    if (d.by_kind) d.by_kind.unknown = codes.length > 1 ? { count: 1, kwh: 3, ms: HOUR } : { count: 0, kwh: 0, ms: 0 };
  });
  await edited(page, '/api/v1/visits/summary', (d) => { d.cost_by_currency = costs(); });
  for (const list of [['USD'], ['EUR', 'USD']]) {
    codes = list;
    const several = list.length > 1;
    await open(page, '/cars/c1/charges?preset=30d', 'charges');
    await page.locator('.split-legend').first().waitFor({ timeout: 20000 });
    assert.equal(/per currency/i.test(await page.locator('.charges-summary').innerText()), several);
    assert.equal(/per currency/i.test(await page.locator('.totals-grid').innerText()), several);
    assert.equal(/Unknown/.test(await page.locator('.split-legend').first().innerText()), several, 'no key for a kind no charge has');
    await open(page, '/travel?cars=c1&preset=30d', 'travel');
    assert.equal(/per currency/i.test(await page.locator('[data-cover~="visited.stat.charging_cost"]').innerText()), several);
  }
}));

/* ------------------------------------------------------------------ going back */

test('a drive opened from a filtered list goes back to it as it was left', RUN, () => withPage(DESKTOP, async (page) => {
  await open(page, '/cars/c1/drives?preset=all&min_distance=3', 'drives');
  const start = page.locator('.drives-table tbody tr a[href*="/drives/"]');
  await start.nth(2).waitFor();
  const shown = await start.count();
  await start.nth(2).click();
  await ready(page, 'drive');
  await page.locator('.page-head .back').click();
  await ready(page, 'drives');
  assert.equal(param(page, 'min_distance'), '3');
  assert.equal(await page.locator('main input[aria-label^="Shortest drive"]').inputValue(), '3');
  await page.waitForFunction((n) => document.querySelectorAll('.drives-table tbody tr a[href*="/drives/"]').length === n, shown, { timeout: 15000 });

  // the trail in the top bar too
  await start.nth(2).click();
  await ready(page, 'drive');
  await page.locator('.crumbs a', { hasText: 'Drives' }).click();
  await ready(page, 'drives');
  assert.equal(param(page, 'min_distance'), '3');

  // on to another drive from there, or a drive opened directly: the plain list
  await start.nth(2).click();
  await ready(page, 'drive');
  const at = page.url();
  await page.locator('a[aria-label="Previous drive"], a[aria-label="Next drive"]').first().click();
  await page.waitForFunction((u) => location.href !== u && document.documentElement.dataset.ready === 'drive', at, { timeout: 30000 });
  await page.locator('.page-head .back').click();
  await ready(page, 'drives');
  assert.equal(param(page, 'min_distance'), null);
  await page.goto(at);
  await ready(page, 'drive');
  await page.locator('.page-head .back').click();
  await ready(page, 'drives');
  assert.equal(param(page, 'min_distance'), null);

  // after "Skip to content" one step back is the drive itself: the link still leads to the list
  await open(page, '/cars/c1/drives?preset=all&min_distance=3', 'drives');
  await start.nth(2).click();
  await ready(page, 'drive');
  await page.evaluate(() => { location.hash = '#view'; });
  await page.locator('.page-head .back').click();
  await page.waitForFunction(() => location.pathname.endsWith('/drives') && document.documentElement.dataset.ready === 'drives', null, { timeout: 30000 });
}));

test('a place saved from a drive goes back to the drive, which shows its new name', RUN, () => withPage(DESKTOP, async (page) => {
  const drive = (await getJson(page, 'cars/c1/drives?limit=200')).items.find((d) => d.start?.place?.id && d.end_ms);
  assert.ok(drive, 'a drive from a saved place');
  await open(page, `/cars/c1/drives/${drive.id}`, 'drive');
  await page.locator(`main a[href*="place=${drive.start.place.id}"]`).first().click();
  await ready(page, 'places');
  const name = page.locator('main input[name="name"]').first();
  await name.fill('Made-up corner');
  await page.getByRole('button', { name: 'Save changes' }).click();
  await ready(page, 'drive');
  assert.ok(new URL(page.url()).pathname.endsWith(`/drives/${drive.id}`), page.url());
  await page.locator('main', { hasText: 'Made-up corner' }).waitFor({ timeout: 15000 });

  // opened from the list of places, a save goes to that list
  await open(page, '/places', 'places');
  await page.locator('a.pl-name', { hasText: 'Made-up corner' }).click();
  await page.waitForFunction(() => new URL(location.href).searchParams.has('place') && document.documentElement.dataset.ready === 'places', null, { timeout: 30000 });
  await name.fill(drive.start.place.name);
  await page.getByRole('button', { name: 'Save changes' }).click();
  await page.waitForFunction(() => location.pathname === '/places' && !new URL(location.href).searchParams.has('place'), null, { timeout: 30000 });
}));

/* ------------------------------------------------------------------ a finger, and the picker */

test('Battery on a phone: the first tap on a reading shows it, the second one opens its charge', RUN, () => withPage(PHONE, async (page) => {
  await open(page, '/cars/c1/battery', 'battery');
  await page.locator('.chart--cap').scrollIntoViewIfNeeded(); // (drawn once it is near)
  const plot = page.locator('.chart--cap .u-over');
  assert.match(await page.locator('.cap-chart-slot .chart-label .val').innerText(), /Tap or point at a reading/);
  const [x, y] = await middle(plot);
  await page.touchscreen.tap(x, y);
  await page.locator('.cap-chart-slot .chart-label .val', { hasText: 'tap again to open the charge' }).waitFor({ timeout: 10000 });
  assert.match(page.url(), /\/battery/);
  // (the figures may have moved the chart)
  await page.touchscreen.tap(...await middle(plot));
  await ready(page, 'charge');
  assert.match(page.url(), /\/charges\//);
}));

test('Drives: a chart is drawn all the same when its library did not come at first', RUN, () => withPage(DESKTOP, async (page) => {
  let asked = 0;
  await page.route(/uPlot\.iife\.min\.js/, (r) => (++asked <= 2 ? r.abort() : r.continue()));
  await open(page, '/cars/c1/drives?preset=30d', 'drives');
  await page.locator('.daily-chart-plot .u-over').waitFor({ timeout: 15000 });
  assert.equal(asked, 3);
}));

test('Drives: a bar of Distance per day opens that day, on a phone with the second tap', RUN, async () => {
  const oneDay = (page) => {
    const span = Number(param(page, 'to')) - Number(param(page, 'from'));
    assert.ok(param(page, 'from') && Math.abs(span - DAY) <= HOUR, page.url());
  };
  const moved = (page, was) => page.waitForFunction((u) => location.href !== u, was, { timeout: 15000 });
  await withPage(DESKTOP, async (page) => {
    await open(page, '/cars/c1/drives?preset=30d', 'drives');
    const was = page.url();
    await page.mouse.click(...await middle(page.locator('.daily-chart-plot .u-over')));
    await moved(page, was);
    oneDay(page);
  });
  await withPage(PHONE, async (page) => {
    await open(page, '/cars/c1/drives?preset=30d', 'drives');
    const was = page.url(), plot = page.locator('.daily-chart-plot .u-over');
    await page.touchscreen.tap(...await middle(plot));
    await page.waitForTimeout(400);
    assert.equal(page.url(), was, 'the first tap shows the day');
    await page.touchscreen.tap(...await middle(plot));
    await moved(page, was);
    oneDay(page);
  });
});

test('Drives on a phone: the bar of the ticked drives stays in view above the tabs and covers no row', RUN, () => withPage(PHONE, async (page) => {
  await open(page, '/cars/c1/drives?preset=all', 'drives');
  const picks = page.locator('.drives-table td.col-pick label');
  await picks.nth(19).waitFor();
  assert.equal(await page.locator('.pick-bar').isVisible(), false);
  await picks.nth(19).click();
  const bar = page.locator('.pick-bar');
  await bar.waitFor({ timeout: 10000 });
  const box = await bar.boundingBox();
  assert.ok(box.y >= 0 && box.y + box.height <= PHONE.viewport.height, JSON.stringify(box));
  assert.match(await bar.innerText(), /Open as a trip/);
  const end = await page.evaluate(() => {
    const last = document.querySelector('.drives-page').lastElementChild;
    for (let e = last; e; e = e.parentElement) e.scrollTop = e.scrollHeight;
    return [last.getBoundingClientRect().bottom, document.querySelector('.pick-bar').getBoundingClientRect().top];
  });
  assert.ok(end[0] <= end[1] + 1, `the page's end is over the bar: ${end}`);
  await bar.getByRole('button', { name: 'Clear' }).click();
  assert.equal(await bar.isVisible(), false);
  // it goes with its page
  await picks.nth(0).click();
  await bar.waitFor({ timeout: 10000 });
  await page.locator('.drives-table tbody tr a[href*="/drives/"]').first().click();
  await ready(page, 'drive');
  assert.equal(await page.locator('.pick-bar').count(), 0);
}));

test('the period picker: this month, last month and last year, on a small phone', RUN, () => withPage(PHONE, async (page) => {
  await open(page, '/cars/c1/drives?preset=30d', 'drives');
  const zone = (await getJson(page, 'cars/c1')).time_zone;
  const day = (ms) => new Intl.DateTimeFormat('en-CA', { timeZone: zone, year: 'numeric', month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', hourCycle: 'h23' }).format(Number(ms));
  const btn = page.locator('.period-btn').filter({ visible: true }).first();
  for (const [label, from, to] of [['This month', '2026-11-01', null], ['Last month', '2026-10-01', '2026-11-01'], ['Last year', '2025-01-01', '2026-01-01']]) {
    await btn.click();
    const pop = page.locator('.period-pop');
    await pop.waitFor({ timeout: 10000 });
    const b = await pop.boundingBox();
    assert.ok(b.x >= 0 && b.y >= 0 && b.x + b.width <= 375 && b.y + b.height <= 667, JSON.stringify(b));
    const was = page.url();
    await pop.getByRole('button', { name: label, exact: true }).click();
    await page.waitForFunction((u) => location.href !== u, was, { timeout: 15000 });
    assert.equal(day(param(page, 'from')), `${from}, 00:00`, label);
    assert.equal(param(page, 'to') == null ? null : day(param(page, 'to')), to && `${to}, 00:00`, label);
    await ready(page, 'drives');
  }
}));

/* ------------------------------------------------------------------ Battery and Places: words */

test('Battery: how long a stay still going was measured, the way to the home price, no line of a % never sent', RUN, () => withPage(DESKTOP, async (page) => {
  let known = true;
  await edited(page, '/api/v1/cars/c1/parked', (d) => {
    const x = d.items?.[0];
    if (x) Object.assign(x, { end_ms: null, duration_ms: 10 * HOUR, unknown_ms: 10 * HOUR - 660000, awake_ms: 660000, asleep_ms: 0, awake_vehicle_bus_only_ms: 0, avg_power_w: 200, awake_avg_power_w: null, range_lost_per_hour_km: 1, ...(known ? { measured_ms: 660000 } : {}) });
    // (the page's now is a moment before the server's: the same stay, cut at the period's end)
    if (x && !known) Object.assign(x, { end_ms: Date.UTC(2099, 0, 1), clipped: true, awake_avg_power_w: 210 });
    if (d.summary) Object.assign(d.summary, { cost: null, cost_missing: 'no_home_price' });
  });
  await edited(page, '/api/v1/cars/c1/projected-range', (d) => { if (!known && d.values) d.values.soc_bms_pct = d.values.soc_bms_pct.map(() => null); });
  const table = (words) => page.locator('.vd-table', { hasText: words }), level = page.locator('.pr-label', { hasText: 'Against battery level' });
  await open(page, '/cars/c1/battery?preset=30d', 'battery');
  await table('over the 11 min with data').waitFor({ timeout: 20000 });
  const link = page.locator('.vd-summary').getByRole('link', { name: 'Places' });
  assert.equal(await link.getAttribute('href'), '/places');
  assert.match(plain(await page.locator('.vd-summary').innerText()), /Set a home price in Places to see this\./);
  await level.waitFor({ timeout: 20000 });
  assert.match(await level.innerText(), /Pack % \(BMS\)/);

  // a server that does not say how long, and a car that never sends the pack's own %
  known = false;
  await page.reload();
  await ready(page, 'battery');
  await table('until the last data').waitFor({ timeout: 20000 });
  assert.match(await page.locator('.vd-table tbody tr').first().innerText(), /Still parked/);
  await level.waitFor({ timeout: 20000 });
  assert.doesNotMatch(await level.innerText(), /Pack % \(BMS\)/);
}));

test('Places: one trail on every screen, and a position on one line on a phone', RUN, async () => {
  const trail = (page) => page.locator('.pl-trail');
  await withPage(DESKTOP, async (page) => {
    await open(page, '/places', 'places');
    assert.equal(await trail(page).isVisible(), false, 'the top bar has it');
    assert.equal(await page.locator('.crumbs').isVisible(), true);
  });
  await withPage(PHONE, async (page) => {
    await open(page, '/places', 'places');
    assert.equal(await trail(page).isVisible(), true);
    const lines = await page.locator('.col-circle .mono').evaluateAll((l) => l.map((e) => {
      const r = document.createRange(); r.selectNodeContents(e);
      return new Set([...r.getClientRects()].map((b) => Math.round(b.top))).size;
    }));
    assert.ok(lines.length && lines.every((n) => n === 1), lines.join());
    await page.locator('a.pl-name').first().click();
    await page.waitForFunction(() => new URL(location.href).searchParams.has('place') && document.documentElement.dataset.ready === 'places', null, { timeout: 30000 });
    const text = plain(await trail(page).innerText());
    assert.match(text, /^Places ?\S/i);
    assert.doesNotMatch(text, /All cars/i);
  });
});
