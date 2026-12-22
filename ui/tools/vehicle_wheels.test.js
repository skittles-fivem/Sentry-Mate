// The Vehicle info card's Wheels in Chromium on the dev API server (admin), at desktop and phone size:
//   - Change on Wheels opens a select of the common factory wheels of the car's model and year, each with its size,
//     the car's own chosen to start with, and Other… last (choosing it shows a name and a size);
//   - the Wheel size row has no Change of its own; a wheel picked saves the wheel and its size in ONE request and the
//     size row says "19 in (from the wheel)";
//   - a wheel saved before under a name of its own (c3's "21 in Arachnid") opens as Other, and Other saves its own size.
// SHOTS=<folder> also saves screenshots of the card and the picker there.
// Run: node --test ui/tools/vehicle_wheels.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const SHOTS = process.env.SHOTS || null;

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

const SIZES = [['desktop', { viewport: { width: 1440, height: 900 }, deviceScaleFactor: SHOTS ? 2 : 1 }], ['phone', null]];

async function openCar(browser, server, car, size) {
  const opts = size || { ...playwright.devices['iPhone 13'] };
  const context = await browser.newContext(opts);
  const page = await context.newPage();
  const errors = [], writes = [];
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('request', (r) => { if (r.url().includes('/api/') && r.method() !== 'GET') writes.push({ method: r.method(), path: new URL(r.url()).pathname, body: r.postDataJSON() }); });
  await page.goto(`${server.origin}/cars/${car}`);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 });
  await page.waitForSelector('#vehicle-info .vi-row', { timeout: 30000 });
  return { page, context, errors, writes };
}

const row = (page, label) => page.locator('#vehicle-info .vi-row', { has: page.locator('dt', { hasText: new RegExp(`^${label}$`) }) });
const shot = async (target, name) => { if (SHOTS) await target.screenshot({ path: path.join(SHOTS, `${name}.png`), animations: 'disabled', caret: 'hide' }); };

for (const [sizeName, size] of SIZES) {
  test(`${sizeName}: Wheels is picked from the model's factory wheels and the size follows it`, { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer();
    try {
      // c2, a Model 3 of 2022, whose CAN names Aero 18
      const { page, context, errors, writes } = await openCar(browser, server, 'c2', size);
      const look = page.locator('#vehicle-info .vi-group[aria-label="Look"]');
      await look.scrollIntoViewIfNeeded();
      assert.equal(await row(page, 'Wheel size').locator('.vi-edit').count(), 0, 'the size has no Change of its own');
      await shot(look, `wheels-card-before-${sizeName}`);
      await row(page, 'Wheels').locator('.vi-edit').click();
      const dlg = page.locator('dialog[open]');
      await dlg.waitFor();
      const pick = dlg.getByLabel('Wheels', { exact: true });
      const labels = await pick.locator('option').allTextContents();
      assert.deepEqual(labels, ['Choose…', 'Aero 18 in (this car’s)', 'Sport 19 in', 'Zero-G 20 in (Performance, name not checked)', 'Other…']);
      assert.equal(await pick.inputValue(), 'Aero 18', 'the car\'s own to start with');
      assert.ok(await dlg.locator('.vi-wheel-other').isHidden(), 'Other\'s name and size wait for Other');
      await shot(dlg, `wheels-picker-${sizeName}`);

      // a wheel picked: ONE request with the wheel and its size
      await pick.selectOption('Sport 19');
      await dlg.locator('button[type="submit"]').click();
      await dlg.waitFor({ state: 'detached' }).catch(() => {});
      await page.waitForFunction(() => !document.querySelector('dialog[open]'), null, { timeout: 10000 });
      const patches = writes.filter((w) => w.method === 'PATCH' && w.path === '/api/v1/cars/c2');
      assert.equal(patches.length, 1, JSON.stringify(writes));
      assert.deepEqual(patches[0].body.config, { wheel: 'Sport 19', wheel_in: 19 });
      await page.waitForFunction(() => /Sport 19/.test(document.querySelector('#vehicle-info').textContent), null, { timeout: 10000 });
      assert.equal((await row(page, 'Wheels').locator('.vi-value').textContent()).trim(), 'Sport 19');
      assert.equal((await row(page, 'Wheel size').locator('.vi-value').textContent()).trim(), '19 in (from the wheel)');
      await shot(look, `wheels-card-after-${sizeName}`);

      // Other: its own name and size, in one request; the size row has no "(from the wheel)"
      await row(page, 'Wheels').locator('.vi-edit').click();
      await dlg.waitFor();
      assert.equal(await pick.inputValue(), 'Sport 19', 'the picked wheel to start with');
      await pick.selectOption({ label: 'Other…' });
      assert.ok(await dlg.locator('.vi-wheel-other').isVisible());
      await dlg.getByLabel('Wheel name').fill('Aftermarket 18');
      await dlg.getByLabel('Wheel size (in)').fill('18');
      await shot(dlg, `wheels-picker-other-${sizeName}`);
      writes.length = 0;
      await dlg.locator('button[type="submit"]').click();
      await page.waitForFunction(() => !document.querySelector('dialog[open]'), null, { timeout: 10000 });
      // the car's own PATCH only: the page also remembers the last car in the preferences, when it likes
      assert.deepEqual(writes.filter((w) => w.method === 'PATCH' && w.path === '/api/v1/cars/c2').map((w) => w.body.config), [{ wheel: 'Aftermarket 18', wheel_in: 18 }]);
      assert.equal((await row(page, 'Wheel size').locator('.vi-value').textContent()).trim(), '18 in');
      assert.deepEqual(errors, []);
      await context.close();

      // c3: a wheel saved before the picker under a name of its own opens as Other, with that name
      const c3 = await openCar(browser, server, 'c3', size);
      await row(c3.page, 'Wheels').locator('.vi-edit').click();
      const d3 = c3.page.locator('dialog[open]');
      await d3.waitFor();
      assert.equal(await d3.getByLabel('Wheels', { exact: true }).inputValue(), '__other__');
      assert.ok(await d3.locator('.vi-wheel-other').isVisible());
      assert.equal(await d3.getByLabel('Wheel name').inputValue(), '21 in Arachnid');
      assert.deepEqual(c3.errors, []);
      await c3.context.close();
    } finally {
      await browser.close();
      await server.stop();
    }
  });
}

test('a year typed here shows in the line under the car\'s name at once', { skip: !playwright && 'Playwright is not installed', timeout: 120000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  try {
    const { page, errors } = await openCar(browser, server, 'c2', SIZES[0][1]);
    // the server's answer to the change: the car with the year typed
    await page.route((u) => u.pathname === '/api/v1/cars/c2', async (route) => {
      if (route.request().method() !== 'PATCH') { await route.fallback(); return; }
      const car = await (await page.request.get(`${server.origin}/api/v1/cars/c2`)).json();
      await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ ...car, year: 2031, version: car.version + 1 }) });
    });
    const head = page.locator('.now-head .page-sub');
    assert.doesNotMatch(await head.innerText(), /2031/);
    await row(page, 'Year').locator('.vi-edit').click();
    const dlg = page.locator('dialog[open]');
    await dlg.locator('input[name="v"]').fill('2031');
    await dlg.locator('button[type="submit"]').click();
    await page.waitForFunction(() => /2031/.test(document.querySelector('.now-head .page-sub')?.textContent || ''), null, { timeout: 10000 });
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
    await server.stop();
  }
});

test('the facts inputs disagree on show every input\'s value in its row\'s own words', { skip: !playwright && 'Playwright is not installed', timeout: 120000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  try {
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const page = await context.newPage();
    // as the server says them: every value as text
    await page.route(/\/api\/v1\/cars\/c2(\?.*)?$/, async (route) => {
      const res = await route.fetch();
      const body = await res.json();
      const car = body.vehicle ? body : body.car || body.data;
      car.vehicle.disagreements = [
        { field: 'wheel_in', values: [{ value: '19', source: 'owner' }, { value: '21', source: 'can' }] },
        { field: 'performance', values: [{ value: 'true', source: 'can' }, { value: 'false', source: 'vin' }] },
        { field: 'nominal_kwh', values: [{ value: '82 kWh', source: 'vin' }, { value: '60-62 kWh', source: 'owner' }] },
        { field: 'steering', values: [{ value: 'left', source: 'vin' }, { value: 'right', source: 'owner' }] },
      ];
      await route.fulfill({ response: res, json: body });
    });
    await page.goto(`${server.origin}/cars/c2`);
    await page.waitForSelector('#vehicle-info .vi-dis-list li', { timeout: 30000 });
    assert.deepEqual((await page.locator('#vehicle-info .vi-dis-list li').allTextContents()).map((s) => s.trim()), [
      'Wheel size: 19 in (Owner, shown), 21 in (CAN)',
      'Performance: Yes (CAN, shown), No (VIN)',
      'Pack when new (full): 82 kWh (VIN, shown), 60-62 kWh (Owner)',
      'Steering: Left-hand drive (VIN, shown), Right-hand drive (Owner)',
    ]);
  } finally {
    await server.stop();
    await browser.close();
  }
});
