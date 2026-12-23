// A charge no input logged (`flags.not_logged`: worked out from how far the battery rose while the car stood still), in
// Chromium on the dev server's --not-logged: car c1 has two, one at home with the kind and cost of its other charges
// there, one with its energy alone. The list, its page, the Timeline, Trip, Statistics and the parked spells mark it as
// an estimate, show the window it happened in and no charging time, power or curve; the charging places and Places say
// how many of their charges are estimates, and their CSVs too; its cost can be typed (not per minute) and taken away;
// on a phone no text is cut or stands over another.
// Run: node --test ui/tools/charge-not-logged.test.js. Skipped when Playwright is not installed.
'use strict';

const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const OPTS = { skip: !playwright && 'Playwright is not installed', timeout: 180000 };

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

const HOUR = 3600000, DAY = 24 * HOUR;
const DESK = { viewport: { width: 1440, height: 900 } };
const PHONE = { viewport: { width: 390, height: 844 }, deviceScaleFactor: 3, isMobile: true, hasTouch: true };

let browser = null, server = null, home = null, bare = null; // (the one with a cost, and the one with its energy alone)
before(async () => {
  if (!playwright) return;
  browser = await playwright.chromium.launch();
  server = await devServer(['--freeze-clock', '--not-logged']);
  const context = await browser.newContext();
  const { items } = await (await context.request.get(`${server.origin}/api/v1/cars/c1/charges?not_logged=yes&limit=50`)).json();
  await context.close();
  home = items.find((c) => c.cost);
  bare = items.find((c) => !c.cost);
});
after(async () => {
  await browser?.close();
  await server?.stop();
});

/** Opens `at` on a page of its own and runs body(page); no script error may happen meanwhile. */
async function withPage(at, id, body, view = DESK) {
  const context = await browser.newContext({ ...view, locale: 'en-US', timezoneId: 'America/Chicago', serviceWorkers: 'block' });
  await context.route(/^https?:\/\/(?!127\.0\.0\.1)/, (r) => r.abort()); // nothing leaves the machine
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  try {
    await page.goto(server.origin + at);
    await ready(page, id);
    await body(page);
    assert.deepEqual(errors, []);
  } finally { await context.close(); }
}
const ready = (page, id) => page.waitForFunction((x) => document.documentElement.dataset.ready === x, id, { timeout: 30000 });
const around = (c, days = 1) => `from=${c.start_ms - days * DAY}&to=${c.end_ms + DAY}`; // (never both: they are over 30 days apart)
const plain = (s) => s.replace(/[\s\u00a0\u202f]+/g, ' ').trim();
const text = async (loc) => plain(await loc.innerText());
const metric = (page, box, label) => page.locator(`${box} .metric`).filter({ has: page.locator('.metric-label', { hasText: new RegExp(`^${label}$`) }) }).first();
const listRow = (page, table, c) => page.locator(`${table} tbody tr`).filter({ has: page.locator(`td a.main[href*="/charges/${c.id}"]`) });

/** What is wrong with the texts of `el`: cut off, out of the window, or one over another. */
const untidy = (el) => {
  const found = [], boxes = [];
  const words = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
  for (let n = words.nextNode(); n; n = words.nextNode()) {
    const p = n.parentElement, st = getComputedStyle(p);
    if (!n.data.trim() || st.visibility === 'hidden' || !p.getClientRects().length || p.closest('.sr-only, option, svg')) continue;
    const r = document.createRange();
    r.selectNodeContents(n);
    for (const b of r.getClientRects()) {
      if (b.width < 1) continue;
      const t = n.data.trim().slice(0, 40);
      if (b.left < -0.5 || b.right > innerWidth + 0.5) found.push(`out of the window: ${t}`);
      for (let a = p; a && el.contains(a); a = a.parentElement) {
        const c = getComputedStyle(a), box = a.getBoundingClientRect();
        if (c.overflowX !== 'visible' && (b.right > box.right + 1 || b.left < box.left - 1)) found.push(`cut: ${t}`);
      }
      boxes.push([t, b]);
    }
  }
  // (the boxes of tight lines touch: over another is by more than a third of the lower one)
  boxes.forEach(([t, a], i) => boxes.slice(i + 1).forEach(([u, b]) => {
    const down = Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top), across = Math.min(a.right, b.right) - Math.max(a.left, b.left);
    if (across > 1 && down > Math.min(a.height, b.height) / 3) found.push(`${t} over ${u}`);
  }));
  return found;
};
const noSideways = (page) => page.evaluate(() => document.documentElement.scrollWidth <= innerWidth);

test('the dev server has one estimate with a cost and one without', OPTS, () => {
  assert.ok(home && bare);
  for (const c of [home, bare]) assert.deepEqual([c.flags.not_logged, c.charging_ms, c.power_avg_kw, c.efficiency_pct], [true, null, null, null]);
  assert.equal(home.cost.source, 'estimated');
});

test('Charges: the row is marked, shows its window and no time, power or efficiency; the totals say how many', OPTS, () => withPage(`/cars/c1/charges?${around(home, 14)}`, 'charges', async (page) => {
  const row = listRow(page, '.charges-table', home);
  await row.waitFor();
  assert.match(await text(row.locator('td.col-start')), /Estimated some time from \d+:\d\d [AP]M to .*\d+:\d\d [AP]M$/);
  assert.match(await row.locator('td.col-start .tag').getAttribute('title'), /No input logged this charge/);
  assert.match(await text(row.locator('td[data-label="Charging"] .main')), /^—$/);
  assert.equal(plain(await row.locator('td.col-power').textContent()), '—');
  assert.match(plain(await row.locator('td.col-eff').textContent()), /^—$/);
  assert.match(await row.locator('td.col-cost .cell-text').getAttribute('title'), /^Estimated, as your other charges here cost/);
  assert.doesNotMatch(await row.innerHTML(), /reported each minute|Tesla API's power/);
  assert.equal(await row.locator('a.charger-tag').count(), 0, 'its kind of charger cannot be set');
  assert.match(await text(metric(page, '.charges-summary', 'Sessions')), /1 of them estimated/);
  assert.match(await text(metric(page, '.charges-summary', 'Cost')), /\d of it for estimated charges/);
  // (the statistics below the list come after it)
  await metric(page, '.totals-grid', 'Sessions').filter({ hasText: /1 of them estimated; \d+ of the logged ones with a price/ }).waitFor({ timeout: 15000 });
  await page.locator('.habits').filter({ hasText: 'Estimated charges are left out of the habits' }).waitFor({ timeout: 15000 });
}));

/** The header and the rows of a server CSV a link leads to, a row as { column: value } (no quoted line breaks in them). */
async function csvRows(page, href) {
  const body = (await (await page.request.get(new URL(href, server.origin).href)).text()).replace(/^\ufeff/, '');
  const cells = (line) => [...`,${line}`.matchAll(/,(?:"((?:[^"]|"")*)"|([^,]*))/g)].map((m) => (m[1] ?? m[2]).replace(/""/g, '"'));
  const [head, ...lines] = body.split('\r\n').filter(Boolean).map(cells);
  return lines.map((l) => Object.fromEntries(head.map((k, i) => [k, l[i]])));
}

test('Charging places: By energy and By cost say how many sessions and what part of the cost are estimated; the CSVs too', OPTS, () => withPage(`/cars/c1/charges?${around(home, 14)}`, 'charges', async (page) => {
  for (const [label, name] of [['By energy', 'energy'], ['By cost', 'cost']]) {
    const table = page.locator(`.places-table[aria-label="${label}"]`);
    const row = table.locator('tbody tr').filter({ has: page.locator('a.place-link', { hasText: new RegExp(`^${home.place.name}$`) }) }).first();
    await row.waitFor({ timeout: 15000 });
    assert.match(await text(row.locator('td[data-label="Sessions"]')), /^\d+ 1 of them estimated$/, label);
    assert.equal(await table.locator('.places-est').count(), 1, `${label}: the other places have none`);
    if (name === 'cost') assert.match(await text(row.locator('td[data-label="Cost"]')), /\d estimated$/);
    const rows = await csvRows(page, await table.locator('a.csv-btn').getAttribute('href'));
    const its = rows.find((r) => r.place === home.place.id);
    assert.equal(its.charges_not_logged, '1', label);
    assert.ok(its.cost_not_logged_by_currency, label);
    assert.ok(rows.filter((r) => r !== its).every((r) => r.charges_not_logged === '0'), label);
  }
}));

test('Places: the charge count of a place says how many are estimated, in the list, its CSV and the editor', OPTS, () => withPage('/places', 'places', async (page) => {
  const { counts } = await (await page.request.get(`${server.origin}/api/v1/places/${home.place.id}`)).json();
  assert.ok(counts.charges_not_logged >= 1);
  const words = `${counts.charges.toLocaleString('en-US')} charges (${counts.charges_not_logged} of them estimated)`;
  const row = page.locator('.pl-saved tbody tr').filter({ has: page.locator('a.pl-name', { hasText: new RegExp(`^${home.place.name}$`) }) });
  const link = row.locator('.pl-hist a.link').first();
  await link.waitFor();
  assert.equal(await text(link), words);
  assert.match(await link.getAttribute('title'), /No input logged this charge/);
  const rows = await csvRows(page, await page.locator('.pl-saved a.csv-btn').getAttribute('href'));
  assert.equal(rows.find((r) => r.id === home.place.id)['counts.charges_not_logged'], String(counts.charges_not_logged));

  await page.goto(`${server.origin}/places?place=${home.place.id}`);
  await ready(page, 'places');
  await page.locator('.pl-head').filter({ hasText: words }).waitFor({ timeout: 15000 });
}));

test('its page: a window, the energy, no curve, and no field for what was not logged', OPTS, () => withPage(`/cars/c1/charges/${home.id}`, 'charge', async (page) => {
  assert.match(await text(page.locator('.page-title')), /Estimated charge$/);
  assert.match(await text(page.locator('.page-sub')), /^Some time between .+ and .+ about [\d.]+ kWh/);
  assert.match(await text(metric(page, '.charge-figures', 'Energy added')), /from the range or % the battery gained/);
  assert.equal(await page.locator('.charge-figures .metric').count(), 2);
  assert.match(await text(page.locator('.charge-page')), /This charge was not logged, so it has no curve\./);
  assert.equal(await page.locator('.charge-page .chart-block, .charge-page .curve-chart, .charger-pick, .wc-charge').count(), 0);
  assert.match(await text(page.locator('.cost-now')), /as your other charges here cost/);
  assert.deepEqual(await page.locator('.cost-edit select[name="mode"] option').evaluateAll((o) => o.map((x) => x.value)), ['total', 'per_kwh', 'free']);
  const billed = plain(await page.locator('.cost-edit').textContent());
  assert.match(billed, /A price per kWh is then over it/);
  assert.doesNotMatch(billed, /shows its efficiency/);
}));

test('without charges like it: its energy, no cost, and the words say so', OPTS, () => withPage(`/cars/c1/charges/${bare.id}`, 'charge', async (page) => {
  assert.match(await text(page.locator('.cost-now')), /No cost yet None could be worked out from your other charges here/);
  assert.match(await text(metric(page, '.charge-figures', 'Energy added')), /[\d.]+ kWh/);
}));

test('its cost can be typed, stays, and goes back to the estimate when it is removed', OPTS, () => withPage(`/cars/c1/charges/${home.id}?edit=cost`, 'charge', async (page) => {
  await page.locator('.cost-edit select[name="mode"]').selectOption('total');
  await page.locator('.cost-edit input[name="amount"]').fill('7.25');
  const put = page.waitForResponse((r) => r.request().method() === 'PUT' && r.url().endsWith('/cost'));
  await page.locator('.cost-edit button[type="submit"]').click();
  assert.equal((await put).status(), 200);
  await page.locator('.cost-now').filter({ hasText: 'Entered by hand' }).waitFor({ timeout: 15000 });
  assert.match(await text(page.locator('.cost-amount')), /7\.25/);
  const del = page.waitForResponse((r) => r.request().method() === 'DELETE' && r.url().endsWith('/cost'));
  await page.getByRole('button', { name: 'Remove the entered cost' }).click();
  assert.ok((await del).ok());
  await page.locator('.cost-now').filter({ hasText: 'as your other charges here cost' }).waitFor({ timeout: 15000 });
}));

test('Timeline: a marked row beside the parked one, with no length', OPTS, () => withPage(`/cars/c1/timeline?${around(home)}`, 'timeline', async (page) => {
  const row = page.locator('.tl-list .tl-item[data-kind="charge"]').filter({ has: page.locator(`a[href*="/charges/${home.id}"]`) });
  await row.waitFor();
  assert.match(await text(row.locator('.title')), /Estimated charge at .+/);
  assert.match(await text(row.locator('.detail').first()), /^about [\d.]+ kWh added · some time in this window/);
  assert.equal(await text(row.locator('.tl-dur')), '');
  assert.ok(await page.locator('.tl-list .tl-item[data-kind="parked"]').count(), 'the stay keeps its own row');
}));

test('Trip and Statistics count it, and say that it is estimated', OPTS, () => withPage(`/cars/c1/trip?${around(home)}`, 'trip', async (page) => {
  assert.match(await text(metric(page, '.trip-figures', 'Charging cost')), /1 of them estimated; .*\d of it for estimated charges/);
  const row = listRow(page, '.trip-table--charges', home);
  await row.waitFor();
  assert.match(await text(row.locator('td').first()), /Estimated some time from/);
  assert.equal(plain(await row.locator('td[data-label="Charging"]').textContent()), '—');

  await page.goto(`${server.origin}/cars/c1/statistics?${around(home)}&group=all`);
  await ready(page, 'statistics');
  assert.match(await text(metric(page, '.st-totals', 'Energy added')), /charges? \(1 of them estimated\)/);
  assert.match(await text(page.locator('.st-table tbody td[data-label="Charges"]').first()), /^\d+ 1 estimated$/);

  // its window alone: it has a cost on Charges, so nothing leads to a list of charges without a price
  await page.goto(`${server.origin}/cars/c1/statistics?from=${home.start_ms}&to=${home.end_ms}&group=all`);
  await ready(page, 'statistics');
  assert.match(await text(metric(page, '.st-totals', 'Total cost')), /priced 0 of 1 charge, 1 estimated/);
  assert.equal(await page.locator('.st-totals a[title="List the charges without a price"]').count(), 0);
}));

test('Battery: the parked spell it was in shows no loss, and leads to it', OPTS, () => withPage(`/cars/c1/battery?${around(home)}`, 'battery', async (page) => {
  const link = page.locator(`.vd-table a[href*="/charges/${home.id}"]`).first();
  await link.scrollIntoViewIfNeeded();
  assert.equal(await text(link), 'estimated charge');
}));

test('on a phone nothing of it is cut or stands over another', OPTS, async () => {
  await withPage('/places', 'places', async (page) => {
    const cell = page.locator('.pl-saved .pl-hist').filter({ hasText: 'of them estimated' }).first();
    await cell.waitFor();
    assert.deepEqual(await cell.evaluate(untidy), [], 'the history of a place');
    assert.ok(await noSideways(page), 'Places');
  }, PHONE);
  for (const c of [home, bare]) {
    await withPage(`/cars/c1/charges?${around(c)}`, 'charges', async (page) => {
      const row = listRow(page, '.charges-table', c);
      await row.waitFor();
      assert.deepEqual(await row.evaluate(untidy), [], 'the card of the list');
      assert.deepEqual(await page.locator('.charges-summary').evaluate(untidy), [], 'the totals');
      if (c === home) {
        // (in By energy and in By cost)
        const est = page.locator('.places-table .places-est');
        await est.nth(1).waitFor({ timeout: 15000 });
        for (const i of [0, 1]) assert.deepEqual(await est.nth(i).evaluate(untidy), [], 'the sessions of its place');
        const costs = page.locator('.places-table[aria-label="By cost"] td[data-label="Cost"]').filter({ hasText: 'estimated' });
        assert.deepEqual(await costs.first().evaluate(untidy), [], 'the cost of its place');
      }
      assert.ok(await noSideways(page), 'Charges');
    }, PHONE);
    await withPage(`/cars/c1/charges/${c.id}`, 'charge', async (page) => {
      for (const part of ['.page-head', '.charge-figures-panel', '.cost-left']) assert.deepEqual(await page.locator(part).evaluate(untidy), [], part);
      assert.ok(await noSideways(page), 'the page');
    }, PHONE);
    await withPage(`/cars/c1/timeline?${around(c)}`, 'timeline', async (page) => {
      const row = page.locator('.tl-list .tl-item').filter({ has: page.locator(`a[href*="/charges/${c.id}"]`) });
      await row.waitFor();
      assert.deepEqual(await row.evaluate(untidy), [], 'the Timeline row');
      assert.ok(await noSideways(page), 'Timeline');
    }, PHONE);
    await withPage(`/cars/c1/trip?${around(c)}`, 'trip', async (page) => {
      const row = listRow(page, '.trip-table--charges', c);
      await row.waitFor();
      assert.deepEqual(await row.evaluate(untidy), [], 'the card of the trip');
      assert.ok(await noSideways(page), 'Trip');
    }, PHONE);
  }
});
