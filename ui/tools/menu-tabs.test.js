// The shorter menu, in Chromium on the dev API server: Car control, Maps and addresses and Import are tabs of Controls,
// Display and units and Data health; Help is out of it and the footer leads there; the finder finds a tab by its words,
// and a watch account has none of the admins' tabs. Run: node --test ui/tools/menu-tabs.test.js. Skipped without Playwright.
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

const menu = (page) => page.evaluate(() => [...document.querySelectorAll('a.nav-link')].filter((a) => !a.hidden).map((a) => a.dataset.page));
const current = (page) => page.evaluate(() => document.querySelector('.nav a.nav-link[aria-current="page"]')?.dataset.page ?? null);

test('the tabs lead from each page to the other, and the menu marks the page they are in', OPTS, async () => {
  await withPage([], DESKTOP, async ({ page, origin }) => {
    await page.goto(`${origin}/cars/c1`);
    await ready(page, 'car');
    const list = await menu(page);
    for (const id of ['help', 'import', 'settings-maps', 'settings-car-control']) assert.ok(!list.includes(id), `${id} is not in the menu`);
    for (const [entry, first, tab, second] of [['controls', 'Commands', 'Car control', 'settings-car-control'],
      ['settings-display', 'Display and units', 'Maps and addresses', 'settings-maps'], ['health', 'Data health', 'Import', 'import']]) {
      await page.locator(`a.nav-link[data-page="${entry}"]`).evaluate((a) => a.click()); // (the Set-up group may be folded)
      await ready(page, entry);
      await page.locator('.page-tabs a', { hasText: tab }).click();
      await ready(page, second);
      assert.equal(await current(page), entry);
      assert.equal(await page.locator('.page-tabs a[aria-current="page"]').innerText(), tab);
      await page.locator('.page-tabs a', { hasText: first }).click();
      await ready(page, entry);
      assert.equal(await page.locator('.page-tabs a[aria-current="page"]').innerText(), first);
    }
    await page.locator('#footer a', { hasText: 'Licences' }).click();
    await ready(page, 'help');
  });
});

/** An account that never opened a car, whose cars are the first `n` of the made-up ones and a sold one. */
async function neverOpened(page, n) {
  await page.route((u) => u.pathname === '/api/v1/me/preferences', async (route) => {
    if (route.request().method() !== 'GET') { await route.fallback(); return; }
    const res = await route.fetch();
    await route.fulfill({ response: res, json: { ...await res.json(), main_car: null, last_car: null } });
  });
  await page.route((u) => u.pathname === '/api/v1/cars', async (route) => {
    const { 'if-none-match': _, ...headers } = route.request().headers();
    const res = await route.fetch({ headers });
    const d = await res.json();
    const items = [...d.items.filter((c) => !c.sold).slice(0, n), ...d.items.filter((c) => c.sold).slice(0, 1)];
    await route.fulfill({ response: res, json: { ...d, items, next: null, total: items.length } });
  });
}

test('an account with one car: a page of the menu opens for it at once, also with no car ever opened', OPTS, async () => {
  await withPage([], DESKTOP, async ({ page, origin }) => {
    await neverOpened(page, 1);
    await page.goto(`${origin}/`);
    await ready(page, 'fleet');
    const drives = page.locator('a.nav-link[data-page="drives"]');
    await page.waitForFunction(() => /^\/cars\/c\d+\/drives/.test(document.querySelector('a.nav-link[data-page="drives"]').getAttribute('href')), null, { timeout: 10000 });
    assert.equal(await drives.getAttribute('aria-haspopup'), null);
    await drives.evaluate((a) => a.click());
    await ready(page, 'drives');
    assert.equal(await page.locator('dialog.switcher[open]').count(), 0, 'nothing is asked');
  });
});

test('an account with two cars and none opened: the menu asks which one', OPTS, async () => {
  await withPage([], DESKTOP, async ({ page, origin }) => {
    await neverOpened(page, 2);
    await page.goto(`${origin}/`);
    await ready(page, 'fleet');
    await page.waitForLoadState('networkidle', { timeout: 20000 }).catch(() => {});
    const drives = page.locator('a.nav-link[data-page="drives"]');
    assert.equal(await drives.getAttribute('aria-haspopup'), 'dialog');
    await drives.evaluate((a) => a.click());
    await page.locator('dialog.switcher[open]').waitFor({ timeout: 5000 });
  });
});

test('the finder finds a page that is a tab', OPTS, async () => {
  await withPage([], DESKTOP, async ({ page, origin }) => {
    await page.goto(`${origin}/cars/c1`);
    await ready(page, 'car');
    await page.locator('.menu-btn').click();
    assert.equal(await page.locator('#menu-settings-maps').count(), 0, 'not listed');
    for (const [word, id] of [['geocoding', 'settings-maps'], ['teslamate', 'import'], ['fingerprint', 'settings-car-control']]) {
      await page.locator('dialog[open] input').fill(word);
      await page.locator(`#menu-${id}`).waitFor();
    }
  });
});

test('a watch account has no tab of the admins', OPTS, async () => {
  await withPage(['--role', 'watch'], DESKTOP, async ({ page, origin }) => {
    await page.goto(`${origin}/cars/c1/health`);
    await ready(page, 'health');
    assert.equal(await page.locator('.page-tabs').count(), 0);
    await page.goto(`${origin}/settings/display`);
    await ready(page, 'settings-display');
    assert.equal(await page.locator('.page-tabs a').count(), 2, 'where maps come from is for everyone to read');
  });
});
