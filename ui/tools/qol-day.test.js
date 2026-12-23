// Small helps for a day with the car, in Chromium on the dev server with made-up data: the Overview's banner over old
// data, the year of a date that is not this year's, a saved place on a phone (the order of its parts, the bar that
// saves, a time typed without a colon), the days to reprice, a rule made with what was typed on a drive, "Charges" back
// to the list it came from, what a finger is told of a chart, and small words of Trip, Travel and a charge.
// Run: node --test ui/tools/qol-day.test.js. Skipped when Playwright is not installed.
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
const plain = (t) => t.replace(/\s+/g, ' ').trim();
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

/** How many px a page is wider than its window. */
const tooWide = (page) => page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
/** Whether the middle of an element is on screen with nothing over it. */
const uncovered = (loc) => loc.evaluate((e) => {
  const r = e.getBoundingClientRect(), top = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
  return r.top >= 0 && r.bottom <= innerHeight && !!top && (e.contains(top) || top.contains(e));
});

/* ------------------------------------------------------------------ the Overview's banner */

test('the banner over old data: asleep is normal, a day of silence says what to check, none for a sold car', RUN, () => withPage(DESKTOP, async (page) => {
  let state = 'asleep', attention = [], sold = false, stale = true, more = {};
  await edited(page, '/api/v1/cars/c1/now', (d) => Object.assign(d, { state, stale, driving: state === 'driving', live: null, at_ms: d.at_ms - 30 * HOUR, received_ms: d.at_ms - 30 * HOUR, smo_received_ms: d.at_ms - 30 * HOUR }, more));
  await edited(page, '/api/v1/cars/c1', (d) => Object.assign(d, { attention, sold, sold_date: sold ? '2026-11-01' : null }));
  // (a stream that opens and sends nothing: the Now is the one above)
  await page.addInitScript(() => {
    window.EventSource = class extends EventTarget {
      constructor(url) {
        super();
        this.url = String(url);
        this.readyState = 0;
        setTimeout(() => {
          if (this.readyState === 2) return;
          this.readyState = 1;
          this.dispatchEvent(new Event('open'));
          this.dispatchEvent(new MessageEvent('nows', { data: '{}' }));
        }, 0);
      }
      close() { this.readyState = 2; }
    };
  });
  const banner = page.locator('.stale-banner:not(.ht-banner)'), neutral = () => banner.evaluate((e) => e.classList.contains('stale-banner--offline'));
  const says = async () => { await open(page, '/cars/c1', 'car'); return plain(await banner.innerText()); };
  assert.match(await says(), /^The car is asleep\. The newest values are from .+ This is normal: new values come when it wakes\.$/);
  assert.equal(await neutral(), true);
  attention = ['upload_silence'];
  assert.match(await says(), /^Old data\. .+ No log for over a day\. If the car was driven since, check the CAN Bridge’s power and network\. What to check$/);
  assert.equal(await neutral(), false);
  assert.match(await banner.locator('a').getAttribute('href'), /^\/cars\/c1\/health/);
  more = { received_ms: Date.now() + 3650 * DAY }; // (an API's reading that came since is no log)
  assert.match(await says(), /No log for over a day/);
  more = { inputs: [] };
  attention = [];
  assert.match(await says(), /^Old data\. .+ still shows its own age\.$/, 'nothing new comes of a car that no input reads');
  more = {};
  state = 'driving'; attention = ['upload_silence'];
  assert.match(await says(), /^Data stopped during a drive\. .+ The drive is shown up to there/);
  state = 'parked'; attention = [];
  assert.match(await says(), /^Old data\. .+ still shows its own age\.$/);
  state = 'asleep'; sold = true;
  await open(page, '/cars/c1', 'car');
  assert.equal(await banner.isVisible(), false);
}));

/* ------------------------------------------------------------------ dates */

test('a drive, a charge and a stay of another year show it, those of this year do not', RUN, async () => {
  for (const view of [DESKTOP, PHONE]) {
    await withPage(view, async (page) => {
      const older = (d) => { if (d.items?.length > 1) for (const k of ['start_ms', 'end_ms']) if (d.items[1][k]) d.items[1][k] -= 366 * DAY; };
      for (const list of ['drives', 'charges', 'timeline']) await edited(page, `/api/v1/cars/c1/${list}`, older);
      // (a charge's row has more such links, its place and its cost: the date is the start's)
      for (const [id, rows] of [['drives', '.drives-table tbody a.main'], ['charges', '.charges-table td[data-label="Start"] a.main']]) {
        await open(page, `/cars/c1/${id}?preset=30d`, id);
        await page.locator(rows).nth(1).waitFor({ timeout: 20000 });
        const [first, second] = (await page.locator(rows).allInnerTexts()).map(plain);
        assert.doesNotMatch(first, /20\d\d/, id);
        assert.match(second, /2025/, id);
        const cut = await page.locator(rows).nth(1).evaluate((e) => e.scrollWidth - e.clientWidth);
        assert.ok(cut <= 1 && await tooWide(page) <= 0, `${id}: ${cut} px of the date are cut`);
      }
      if (view === PHONE) return; // (there the day's own head has the date, with its year)
      await open(page, '/cars/c1/timeline?preset=30d', 'timeline');
      const days = page.locator('.tl-rows .tl-day');
      await days.nth(1).waitFor({ timeout: 20000 });
      const seen = await days.allInnerTexts();
      assert.ok(seen.some((x) => /2025/.test(x)) && seen.some((x) => !/20\d\d/.test(x)), seen.slice(0, 5).join('; '));
    });
  }
});

/* ------------------------------------------------------------------ places */

test('a saved place on a phone: its name first, the bar that saves stays in view, and nothing is under it', RUN, () => withPage(PHONE, async (page) => {
  await open(page, '/places?place=p11', 'places');
  const name = page.locator('main input[name="name"]').first(), bar = page.locator('.pl-actions-bar');
  assert.equal(await uncovered(name), true, 'the name is on the first screen');
  const order = await page.locator('.pl-col > .panel').evaluateAll((l) => l.map((e) => ['pl-details', 'pl-edit-map', 'pl-price', 'pl-effect', 'pl-match', 'pl-reprice'].find((c) => e.classList.contains(c))));
  assert.deepEqual(order, ['pl-details', 'pl-edit-map', 'pl-price', 'pl-effect', 'pl-match', 'pl-reprice']);
  assert.equal(await bar.evaluate((e) => getComputedStyle(e).position), 'static', 'nothing to save yet');
  await name.fill('Made-up corner');
  await page.evaluate(() => window.scrollTo({ top: 0, behavior: 'instant' }));
  await page.waitForTimeout(200);
  assert.equal(await uncovered(page.getByRole('button', { name: 'Save changes' })), true, 'it can be saved from here');
  assert.equal(await bar.getByRole('button', { name: 'Delete place' }).count(), 0);
  // at the end of the page the bar stands in its own place, under the last field and over the way to delete
  await page.evaluate(() => window.scrollTo({ top: document.documentElement.scrollHeight, behavior: 'instant' }));
  await page.waitForTimeout(200);
  const at = await page.evaluate(() => {
    const box = (e) => { const r = e.getBoundingClientRect(); return [r.top, r.bottom]; };
    return { last: box([...document.querySelectorAll('.pl-col > .panel')].pop()), bar: box(document.querySelector('.pl-actions-bar')), del: box(document.querySelector('.pl-delete')) };
  });
  assert.ok(at.last[1] <= at.bar[0] + 1 && at.bar[1] <= at.del[0] + 1, JSON.stringify(at));
  assert.ok(await tooWide(page) <= 0);
}));

test('a new place on a phone is put on the map first', RUN, () => withPage(PHONE, async (page) => {
  await open(page, '/places?new=1&lat=37.68&lon=-122.47', 'places');
  assert.equal(await page.locator('.pl-col > .panel').first().evaluate((e) => e.classList.contains('pl-edit-map')), true);
  assert.equal(await page.locator('.pl-delete').count(), 0);
}));

test('a rate\'s times typed with digits alone', RUN, () => withPage(PHONE, async (page) => {
  await open(page, '/places?new=1&lat=37.68&lon=-122.47', 'places');
  await page.getByRole('button', { name: 'Charging here has a price' }).click();
  await page.getByRole('button', { name: 'Add a time-of-use rate' }).click();
  const from = page.getByLabel('From, rate 1'), to = page.getByLabel('To, rate 1');
  await from.fill('2300');
  await from.blur();
  assert.equal(await from.inputValue(), '23:00');
  await to.fill('730');
  await to.blur();
  assert.equal(await to.inputValue(), '07:30');
  await to.fill('2570');
  await to.blur();
  await page.locator('main input[name="name"]').first().fill('Made-up corner');
  await page.getByRole('button', { name: 'Save place' }).click();
  await page.locator('.pl-form', { hasText: 'Rate 1: a time such as 23:00 or 2300.' }).waitFor({ timeout: 10000 });
}));

test('the days to reprice: a month or the year with one press, and nothing runs', RUN, () => withPage(DESKTOP, async (page) => {
  const place = (await getJson(page, 'places?limit=200')).items.find((p) => p.price);
  assert.ok(place, 'the made-up data has a place with a price');
  await open(page, `/places?place=${place.id}`, 'places');
  const sent = [];
  page.on('request', (r) => { if (r.url().includes('/reprice')) sent.push(r.url()); });
  const box = page.locator('.pl-reprice'), first = box.getByLabel('First day'), last = box.getByLabel('Last day');
  const today = await last.getAttribute('max'), [y, m] = today.split('-').map(Number);
  const day = (ms) => new Date(ms).toISOString().slice(0, 10);
  for (const [name, a, b] of [['This month', `${today.slice(0, 8)}01`, today], ['Last month', day(Date.UTC(y, m - 2, 1)), day(Date.UTC(y, m - 1, 0))], ['This year', `${y}-01-01`, today]]) {
    await box.getByRole('button', { name }).click();
    assert.deepEqual([await first.inputValue(), await last.inputValue()], [a, b], name);
  }
  assert.deepEqual(sent, []);
}));

/* ------------------------------------------------------------------ the logbook */

test('a rule made from a drive keeps what was typed on the drive; a save that fails keeps the window', RUN, () => withPage(DESKTOP, async (page) => {
  const [a, b] = (await getJson(page, 'places')).items;
  await edited(page, '/api/v1/cars/c1/logbook', (d) => { Object.assign(d.items[0], { start_place: a.name, start_place_id: a.id, end_place: b.name, end_place_id: b.id, relation: null, note: null }); });
  let works = false;
  const saved = [];
  await page.route((u) => /\/drives\/[^/]+\/purpose$/.test(u.pathname), async (route) => {
    saved.push(route.request().postDataJSON());
    if (works) await route.continue();
    else await route.fulfill({ status: 500, contentType: 'application/problem+json', body: JSON.stringify({ status: 500, code: 'internal', title: 'Made-up failure', detail: 'Made-up failure' }) });
  });
  await open(page, '/cars/c1/logbook', 'logbook');
  await page.locator('main tbody .lb-edit').first().click();
  const dlg = page.locator('dialog[open]');
  await dlg.locator('select[name="purpose"]').selectOption('business');
  await dlg.getByRole('button', { name: 'Make a rule for this route', exact: true }).waitFor();
  await dlg.locator('[name="note"]').fill('Made-up visit');
  const both = dlg.getByRole('button', { name: 'Save and make a rule for this route' });
  await both.click();
  await dlg.locator('.form-message:not([hidden])').waitFor({ timeout: 10000 });
  assert.equal(await dlg.locator('[name="note"]').inputValue(), 'Made-up visit');
  assert.equal(await page.locator('dialog[open] select[name="from_place"]').count(), 0);
  works = true;
  await both.click();
  await page.locator('dialog[open] select[name="from_place"]').waitFor({ timeout: 10000 });
  assert.equal(await page.locator('dialog[open] select[name="purpose"]').inputValue(), 'business');
  assert.deepEqual(saved.map((x) => [x.purpose, x.note]), [['business', 'Made-up visit'], ['business', 'Made-up visit']]);
}));

/* ------------------------------------------------------------------ going back */

test('"Charges" on a charge goes back to the list it was opened from, of one car or of all', RUN, () => withPage(DESKTOP, async (page) => {
  const link = page.locator('.charges-table td[data-label="Start"] a.main'); // (the start, not the place or the cost)
  for (const list of ['/cars/c1/charges?preset=all&min_dur=2', '/charges?preset=all&cars=all&min_dur=2']) {
    await open(page, list, 'charges');
    await link.nth(1).waitFor({ timeout: 20000 });
    const at = new URL(page.url()).pathname;
    await link.nth(1).click();
    await ready(page, 'charge');
    await page.locator('.charge-trail a', { hasText: 'Charges' }).click();
    await ready(page, 'charges');
    assert.equal(new URL(page.url()).pathname, at);
    assert.equal(param(page, 'min_dur'), '2');
  }
  // opened directly: the plain list
  const id = (await getJson(page, 'cars/c1/charges?limit=1')).items[0].id;
  await open(page, `/cars/c1/charges/${id}`, 'charge');
  await page.locator('.charge-trail a', { hasText: 'Charges' }).click();
  await ready(page, 'charges');
  assert.equal(new URL(page.url()).pathname, '/cars/c1/charges');
  assert.equal(param(page, 'min_dur'), null);
}));

/* ------------------------------------------------------------------ charts under a finger */

test('Battery\'s range charts on a phone say how to read them, for a finger and for a mouse', RUN, async () => {
  const val = (page) => page.locator('.pr-label .val').first(), hint = 'Slide a finger along the chart for its values.';
  await withPage(PHONE, async (page) => {
    await open(page, '/cars/c1/battery?preset=30d', 'battery');
    await val(page).waitFor({ timeout: 20000 });
    assert.equal(plain(await val(page).innerText()), hint);
    const high = await val(page).evaluate((e) => e.getBoundingClientRect().height);
    // (the chart is drawn once it is near the screen: its box is gone to first)
    await page.locator('.chart--pr').first().evaluate((e) => e.scrollIntoView({ block: 'center' }));
    await page.touchscreen.tap(...await middle(page.locator('.chart--pr .u-over').first()));
    await page.waitForFunction((t) => !document.querySelector('.pr-label .val').textContent.includes(t), hint, { timeout: 10000 });
    assert.equal(await val(page).evaluate((e) => e.getBoundingClientRect().height), high, 'nothing moves');
  });
  await withPage(DESKTOP, async (page) => {
    await open(page, '/cars/c1/battery?preset=30d', 'battery');
    await val(page).waitFor({ state: 'attached', timeout: 20000 });
    assert.equal(await val(page).textContent(), 'Point at the chart for its values.');
  });
});

test('a day\'s bar says that a press opens it: to a mouse at once, to a finger after its first tap', RUN, async () => {
  const read = (page) => page.locator('.daily-chart-side > span').first(), over = (page) => page.locator('.daily-chart-plot .u-over');
  await withPage(DESKTOP, async (page) => {
    await open(page, '/cars/c1/drives?preset=30d', 'drives');
    await page.mouse.move(...await middle(over(page)));
    await read(page).filter({ hasText: /drives? · click to open$/ }).waitFor({ timeout: 10000 });
  });
  await withPage(PHONE, async (page) => {
    await open(page, '/cars/c1/drives?preset=30d', 'drives');
    await page.locator('.daily-chart-plot').evaluate((e) => e.scrollIntoView({ block: 'center' }));
    const [x, y] = await middle(over(page)), before = await read(page).evaluate((e) => e.getBoundingClientRect().height);
    await page.touchscreen.tap(x, y);
    await read(page).filter({ hasText: /drives? · tap again to open$/ }).waitFor({ timeout: 10000 });
    const box = await read(page).evaluate((e) => ({ cut: Math.max(e.scrollWidth - e.clientWidth, e.scrollHeight - e.clientHeight), high: e.getBoundingClientRect().height }));
    assert.ok(box.cut <= 1, `${box.cut} px are cut`);
    assert.equal(box.high, before, 'the chart stays where it was');
  });
});

/* ------------------------------------------------------------------ small words */

test('Trip and Travel: "per currency" only for two or more, and the charges without a price are listed', RUN, () => withPage(DESKTOP, async (page) => {
  let codes = ['USD'];
  const costs = () => codes.map((currency) => ({ currency, amount: 12.5 }));
  await edited(page, '/api/v1/cars/c1/trip', (d) => { d.cost = { ...d.cost, by_currency: costs(), priced: 1, unpriced: 2 }; });
  await edited(page, '/api/v1/visits/summary', (d) => { Object.assign(d, { cost_by_currency: costs(), charges_without_cost: 3 }); });
  const trip = page.locator('[data-cover~="trip.stat.charging_cost"]'), travel = page.locator('[data-cover~="visited.stat.charging_cost"]');
  for (const list of [['USD'], ['EUR', 'USD']]) {
    codes = list;
    await open(page, '/cars/c1/trip?preset=30d', 'trip');
    assert.equal(/per currency/.test(await trip.innerText()), list.length > 1);
    const to = new URL(await trip.getByRole('link', { name: '2 without a price' }).getAttribute('href'), server.origin);
    assert.deepEqual([to.pathname, to.searchParams.get('priced')], ['/cars/c1/charges', 'no']);
    assert.ok(to.searchParams.get('from') && to.searchParams.get('to'), to.search);
    await open(page, '/travel?cars=c1,c2&preset=30d', 'travel');
    assert.equal(/per currency/i.test(await travel.innerText()), list.length > 1);
    const all = new URL(await travel.getByRole('link', { name: '3 charges without a price' }).getAttribute('href'), server.origin);
    assert.deepEqual([all.pathname, all.searchParams.get('priced'), all.searchParams.get('cars'), all.searchParams.get('preset')], ['/charges', 'no', 'c1,c2', '30d']);
  }
}));

test('a charge: the way to its limit while it runs, and why one of next to nothing drew power', RUN, () => withPage(DESKTOP, async (page) => {
  const c = (await getJson(page, 'cars/c1/charges?kind=ac&limit=1')).items[0];
  assert.ok(c, 'an AC charge');
  let change = { energy_added_kwh: 0.02, energy_grid_kwh: 0.32 };
  await edited(page, `/api/v1/cars/c1/charges/${c.id}`, (d) => Object.assign(d, change));
  const why = /nothing measurable reached the battery; the car most likely used the power itself/, way = page.getByRole('link', { name: 'Limit and finish time' });
  await open(page, `/cars/c1/charges/${c.id}`, 'charge');
  assert.match(await page.locator('.charge-figures').innerText(), why);
  assert.equal(await way.count(), 0);
  change = { energy_added_kwh: 5, energy_grid_kwh: 5.6 };
  await open(page, `/cars/c1/charges/${c.id}`, 'charge');
  assert.doesNotMatch(await page.locator('.charge-figures').innerText(), why);
  change = { energy_added_kwh: 0.02, energy_grid_kwh: 0.32, end_ms: null, flags: { ...c.flags, in_progress: true } };
  await open(page, `/cars/c1/charges/${c.id}`, 'charge');
  assert.doesNotMatch(await page.locator('.charge-figures').innerText(), why, 'it still runs');
  assert.equal(await way.getAttribute('href'), '/cars/c1#charging');
  await way.click();
  await ready(page, 'car');
  assert.equal((await page.locator('#charging .panel-title').textContent()).trim(), 'Charging now');
}));
