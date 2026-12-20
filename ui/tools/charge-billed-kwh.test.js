// The kWh a charger billed, entered with a charge's cost, on the charge's page: a fast charge with no efficiency gets
// one, a price per kWh is over the kWh entered, an emptied box takes them off again, and an AC charge the car measured
// has no such box. Browser test in Chromium on the dev server with made-up data.
// Run: node --test ui/tools/charge-billed-kwh.test.js. Skipped when Playwright is not installed.
'use strict';

const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const SKIP = !playwright && 'Playwright is not installed';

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

let browser = null, server = null;
before(async () => {
  if (!playwright) return;
  browser = await playwright.chromium.launch();
  server = await devServer();
});
after(async () => {
  await browser?.close();
  await server?.stop();
});

const charges = async (page, kind) => (await (await page.request.get(`${server.origin}/api/v1/cars/c1/charges?kind=${kind}&limit=500`)).json()).items.filter((c) => c.end_ms);
async function open(page, id) {
  await page.goto(`${server.origin}/cars/c1/charges/${id}?edit=cost`);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'charge', null, { timeout: 30000 });
}
const figure = (page, label) => page.locator('.charge-figures .metric').filter({ has: page.locator('.metric-label', { hasText: label }) });
const box = (page) => page.locator('.cost-edit input[name="kwh_billed"]');
const save = async (page) => {
  const done = page.waitForResponse((r) => r.request().method() === 'PUT' && r.url().endsWith('/cost'));
  await page.locator('.cost-edit button[type="submit"]').click();
  const r = await done;
  assert.equal(r.status(), 200, await r.text());
};

for (const width of [1440, 390]) {
  test(`the kWh billed, entered with the cost, give a fast charge its efficiency (${width} px)`, { skip: SKIP, timeout: 120000 }, async () => {
    const context = await browser.newContext({ viewport: { width, height: 900 }, locale: 'en-US', timezoneId: 'America/Chicago' });
    const page = await context.newPage();
    const errors = [];
    page.on('pageerror', (e) => errors.push(String(e)));
    try {
      const c = (await charges(page, 'dc')).find((x) => x.energy_added_kwh > 5);
      assert.ok(c, 'a fast charge');
      const kwh = (c.energy_added_kwh / 0.9).toFixed(1);
      await open(page, c.id);
      await box(page).fill(kwh);
      // a price per kWh is over them: no other energy to choose, and the sum under the form says so
      await page.locator('.cost-edit select[name="mode"]').selectOption('per_kwh');
      assert.equal(await page.locator('.cost-edit select[name="energy_basis"]').isVisible(), false);
      await page.locator('.cost-edit input[name="amount"]').fill('0.5');
      const sum = await page.locator('.cost-preview').textContent();
      assert.ok(sum.includes((Math.round(Number(kwh) * 50) / 100).toFixed(2)), sum);
      await save(page);
      const eff = figure(page, 'Efficiency');
      await eff.filter({ hasText: 'as entered' }).waitFor({ timeout: 15000 });
      assert.match(await eff.textContent(), /(89\.\d|90(\.\d)?)\s*%/);
      assert.match(await figure(page, 'From the grid').textContent(), /as entered with the cost/);
      assert.doesNotMatch(await page.locator('#cost').textContent(), /billed by the Supercharger invoice/);
      assert.equal(Number(await box(page).inputValue()), Number(kwh), 'the box keeps what was entered');
      assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), 'the page scrolls sideways');
      // emptied: the typed figure is gone (an invoice's or an import's is back, where there is one)
      await box(page).fill('');
      await save(page);
      await eff.filter({ hasNotText: 'as entered' }).waitFor({ timeout: 15000 });
      assert.equal(await box(page).inputValue(), '');
      assert.deepEqual(errors, []);
      await page.request.delete(`${server.origin}/api/v1/cars/c1/charges/${c.id}/cost`, { headers: { 'X-Sentry-Mate': '1' } });
    } finally { await context.close(); }
  });
}

test('an AC charge the car measured has no box for the kWh billed', { skip: SKIP, timeout: 60000 }, async () => {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: 'en-US', timezoneId: 'America/Chicago' });
  const page = await context.newPage();
  try {
    const c = (await charges(page, 'ac')).find((x) => x.energy_grid_source === 'measured');
    assert.ok(c, 'an AC charge with its grid energy measured');
    await open(page, c.id);
    assert.equal(await page.locator('.cost-edit input[name="amount"]').isVisible(), true);
    assert.equal(await box(page).isVisible(), false);
  } finally { await context.close(); }
});

test('a charge entered as free says Free on its page and in the list, and opens as free again', { skip: SKIP, timeout: 90000 }, async () => {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: 'en-US', timezoneId: 'America/Chicago' });
  const page = await context.newPage();
  try {
    const c = (await charges(page, 'dc'))[0];
    await open(page, c.id);
    await page.locator('.cost-edit select[name="mode"]').selectOption('free');
    assert.equal(await page.locator('.cost-edit input[name="amount"]').isVisible(), false);
    assert.match(await page.locator('.cost-preview').textContent(), /cost nothing/);
    await save(page);
    await page.locator('.cost-amount').filter({ hasText: 'Free' }).waitFor({ timeout: 15000 });
    assert.equal(await page.locator('.cost-edit select[name="mode"]').inputValue(), 'free');
    const kept = await (await page.request.get(`${server.origin}/api/v1/cars/c1/charges/${c.id}`)).json();
    assert.deepEqual([kept.cost.amount, kept.cost.source], [0, 'manual']);
    await page.goto(`${server.origin}/cars/c1/charges?preset=all&kind=dc`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'charges', null, { timeout: 30000 });
    await page.locator(`.charges-table a.cost-link[href*="${c.id}"]`).filter({ hasText: 'Free' }).first().waitFor({ timeout: 15000 });
    await page.request.delete(`${server.origin}/api/v1/cars/c1/charges/${c.id}/cost`, { headers: { 'X-Sentry-Mate': '1' } });
  } finally { await context.close(); }
});

test('a saved place can be set to Free: kept as a price of nothing', { skip: SKIP, timeout: 90000 }, async () => {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: 'en-US', timezoneId: 'America/Chicago' });
  const page = await context.newPage();
  try {
    const place = (await (await page.request.get(`${server.origin}/api/v1/places?limit=1`)).json()).items[0];
    await page.goto(`${server.origin}/places?place=${encodeURIComponent(place.id)}`);
    const seg = page.getByRole('group', { name: 'Does charging here cost money' });
    await seg.getByRole('button', { name: 'Free', exact: true }).click();
    const sent = page.waitForRequest((r) => r.method() === 'PATCH' && r.url().includes(`/places/${place.id}`));
    await page.getByRole('button', { name: 'Save changes' }).click();
    const { price } = (await sent).postDataJSON();
    assert.deepEqual([price.per_kwh, price.per_minute, price.session_fee, price.tiers, price.rates], [0, null, null, null, []]);
  } finally { await context.close(); }
});

test('the Charges list says the kind of charger in a column of its own, the place without it, and it can be changed', { skip: SKIP, timeout: 90000 }, async () => {
  const context = await browser.newContext({ viewport: { width: 1920, height: 1000 }, locale: 'en-US', timezoneId: 'America/Chicago' });
  const page = await context.newPage();
  try {
    const list = async () => {
      await page.goto(`${server.origin}/cars/c1/charges?preset=all&kind=dc`);
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'charges', null, { timeout: 30000 });
    };
    await list();
    // the place's name without the words for its charger
    const names = [['Tesla Supercharger, Testville, XA', 'Testville, XA'], ['Otherton Supercharger, Otherton, XA', 'Otherton, XA'],
      ['Otherton Supercharger', 'Otherton'], ['Testville Supercharger North', 'Testville North'],
      ['Otherton Supercharger, XA', 'Otherton, XA'], ['Otherton Supercharger - North lot', 'Otherton, North lot'], ['Otherton (Supercharger)', 'Otherton'], ['Otherton Tesla Supercharger', 'Otherton'], ['Tesla Supercharger', 'Tesla Supercharger'], ['Home', 'Home'], [null, null]];
    assert.deepEqual(await page.evaluate(async (all) => { const { chargerLocation } = await import('/core/fmt.js'); return all.map(([n]) => chargerLocation(n)); }, names), names.map((x) => x[1]));
    const heads = await page.locator('.charges-table thead th').allTextContents();
    const at = (w) => heads.findIndex((t) => t.trim().startsWith(w));
    assert.ok(at('Start') < at('Charger') && at('Charger') < at('Place'), heads.join(' | '));
    const tag = page.locator('.charges-table td.col-charger a.charger-tag--supercharger').first();
    await tag.waitFor({ timeout: 15000 });
    assert.ok(!(await page.locator('.charges-table td.col-place .main').allTextContents()).some((t) => /^tesla supercharger,/i.test(t)));
    const id = /\/charges\/([^?]+)/.exec(await tag.getAttribute('href'))[1];
    await tag.click();
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'charge', null, { timeout: 30000 });
    const saved = page.waitForResponse((r) => r.url().endsWith('/charger-type'));
    await page.locator('.charger-pick').selectOption('service_center');
    assert.equal((await saved).status(), 200);
    await list();
    await page.locator(`.charges-table td.col-charger a[href*="${id}"]`).filter({ hasText: 'Service center' }).waitFor({ timeout: 15000 });
    await page.request.put(`${server.origin}/api/v1/cars/c1/charges/${id}/charger-type`, { headers: { 'X-Sentry-Mate': '1' }, data: { type: null } });
  } finally { await context.close(); }
});
