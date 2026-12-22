// What the owner chose for easier use, in Chromium on the dev server with made-up data:
//   - on a phone the warnings and the information notices are one line, "3 notices · Show", that opens and closes them;
//     errors stay open, a warning cannot be put away, and on a computer each notice has its own line;
//   - Battery names the lines around the usual levels "Usual low" and "Usual high";
//   - Settings: Server and access has a row of buttons, one for each section the account sees, that lead to it;
//   - a saved place at a Supercharger has that word beside its own name on Charges, Charge and Trip; other places do not.
// Run: node --test ui/tools/qol-chosen.test.js. Skipped when Playwright is not installed.
'use strict';

const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const RUN = { skip: !playwright && 'Playwright is not installed', timeout: 180000 };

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

const PHONE = { viewport: { width: 375, height: 812 }, isMobile: true, hasTouch: true };
const DESKTOP = { viewport: { width: 1440, height: 900 } };

/** Runs `body({ page, context })` in a new window of `size`; no error of the page is let through. */
async function withPage(size, body) {
  const context = await browser.newContext({ ...size, locale: 'en-US', timezoneId: 'America/Los_Angeles', serviceWorkers: 'block' });
  try {
    await context.route(/^https?:\/\/(?!127\.0\.0\.1)/, (r) => r.abort());
    const page = await context.newPage();
    const errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    await body({ page, context });
    assert.deepEqual(errors, []);
  } finally { for (const p of context.pages()) await p.unrouteAll({ behavior: 'ignoreErrors' }); await context.close(); }
}
const ready = (page, id) => page.waitForFunction((x) => document.documentElement.dataset.ready === x, id, { timeout: 30000 });
async function open(page, at, id, origin = server.origin) {
  await page.goto(`${origin}${at}`);
  await ready(page, id);
}
/** The answers to GETs of an API path, changed on their way to the page. */
async function answered(page, pathname, change) {
  await page.route((u) => u.pathname === pathname, async (route) => {
    if (route.request().method() !== 'GET') { await route.fallback(); return; }
    const { 'if-none-match': _, ...headers } = route.request().headers();
    const res = await route.fetch({ headers });
    const body = await res.json();
    change(body);
    const { etag: __, ...out } = res.headers();
    await route.fulfill({ status: 200, headers: out, json: body }).catch(() => {}); // (the page may have left it)
  });
}
/** Waits until `sel` begins in the upper half of the window, under the bar at the top. */
const landed = (page, sel) => page.waitForFunction((s) => {
  const e = document.querySelector(s);
  if (!e) return false;
  const top = e.getBoundingClientRect().top;
  const bar = document.querySelector('.topbar')?.getBoundingClientRect().bottom || 0;
  // (the last part of a page cannot come up further than the page's end lets it)
  const end = window.scrollY + window.innerHeight >= document.documentElement.scrollHeight - 2;
  return top >= bar - 2 && (top < window.innerHeight / 2 || (end && top < window.innerHeight));
}, sel, { timeout: 15000 });

/* ------------------------------------------------------------------ the notices */

const notice = (code, level) => ({ code, level, message: `Made up: ${code}.`, since_ms: null, fix_link: '/settings/server' });
const NOTICES = [notice('made_warning', 'warning'), notice('made_error', 'error'), notice('made_other', 'warning'), notice('made_info', 'info')];
const withNotices = (page, items) => page.route((u) => u.pathname === '/api/v1/notices', (r) => r.fulfill({ json: { items } }));
const shownNotices = (page) => page.locator('#notices .notice[data-code]').evaluateAll((els) => els.filter((e) => e.offsetParent).map((e) => e.dataset.code));
const foldText = (page) => page.locator('#notices .notice-fold').evaluate((e) => e.textContent.replace(/\s+/g, ''));

test('A phone: warnings and notices are one line that opens them, errors stay open', RUN, () => withPage(PHONE, async ({ page }) => {
  await withNotices(page, NOTICES);
  await open(page, '/places', 'places');
  const line = page.locator('.notice-fold'), button = line.locator('button');
  await line.waitFor({ timeout: 15000 });
  assert.deepEqual(await shownNotices(page), ['made_error']);
  assert.equal(await foldText(page), '3notices·Show');
  assert.equal(await line.getAttribute('data-level'), 'warning');
  assert.equal(await button.getAttribute('aria-expanded'), 'false');
  assert.ok((await line.boundingBox()).height >= 44, 'as tall as a finger needs');
  // the whole line can be pressed, not only the word
  await line.click({ position: { x: 40, y: 20 } });
  assert.deepEqual(await shownNotices(page), ['made_error', 'made_warning', 'made_other', 'made_info']);
  assert.equal(await foldText(page), '3notices·Hide');
  assert.equal(await button.getAttribute('aria-expanded'), 'true');
  assert.equal(await page.locator('.notice[data-level="warning"] button[aria-label^="Hide this"]').count(), 0, 'a warning cannot be put away');
  // an information notice can, and the line counts what is left
  await page.locator('.notice[data-code="made_info"] button').click();
  assert.equal(await foldText(page), '2notices·Hide');
  await line.click();
  assert.deepEqual(await shownNotices(page), ['made_error']);
}));

test('A phone: only errors make no line; a computer has each notice open', RUN, async () => {
  await withPage(PHONE, async ({ page }) => {
    await withNotices(page, [NOTICES[1]]);
    await open(page, '/places', 'places');
    await page.locator('.notice[data-code="made_error"]').waitFor({ timeout: 15000 });
    assert.equal(await page.locator('.notice-fold').count(), 0);
  });
  await withPage(DESKTOP, async ({ page }) => {
    await withNotices(page, NOTICES);
    await open(page, '/places', 'places');
    await page.locator('.notice[data-code="made_info"]').waitFor({ timeout: 15000 });
    assert.deepEqual(await shownNotices(page), NOTICES.map((n) => n.code));
    assert.equal(await page.locator('.notice-fold').count(), 0);
    // the window made as narrow as a phone's folds them, and back
    await page.setViewportSize({ width: 390, height: 844 });
    await page.locator('.notice-fold').waitFor({ timeout: 5000 });
    assert.deepEqual(await shownNotices(page), ['made_error']);
    await page.setViewportSize(DESKTOP.viewport);
    await page.locator('.notice-fold').waitFor({ state: 'detached', timeout: 5000 });
    assert.deepEqual(await shownNotices(page), NOTICES.map((n) => n.code));
  });
});

/* ------------------------------------------------------------------ Battery */

test('Battery says "Usual low" and "Usual high"', RUN, () => withPage(DESKTOP, async ({ page }) => {
  await open(page, '/cars/c1/battery', 'battery');
  const low = page.locator('.legend-chip', { hasText: 'Usual low' });
  await low.waitFor({ timeout: 20000 });
  assert.match(await low.getAttribute('title'), /7\.5th percentile/);
  assert.match(await page.locator('.legend-chip', { hasText: 'Usual high' }).getAttribute('title'), /92\.5th percentile/);
  const rows = await page.locator('.cl-stats tbody th').allTextContents();
  assert.ok(rows.includes('Usual low') && rows.includes('Usual high'), rows.join(' | '));
  // (a finger has no hover: the note under the chart says it too)
  assert.match(await page.locator('main').innerText(), /Usual low and Usual high: 7\.5% of those days were lower/);
  assert.doesNotMatch(await page.locator('main').innerText(), /percentile/i);
}));

/* ------------------------------------------------------------------ Settings: Server and access */

const SECTIONS = { Updates: '#updates', 'How it is reached': '.ss-host', 'Two-step sign-in': '#two-step', 'Certificate and keys': '#certificate', 'Car commands': '#car-commands',
  Accounts: '[aria-label="Accounts that can sign in"]', Sessions: '#sessions', 'Audit log': '.ss-audit', Storage: '#storage', 'Full rebuild': '#full-rebuild', Move: '#move' };
const jumpWords = (page) => page.locator('.ss-jump button').allTextContents();

test('Server and access: a button for each section leads to it', RUN, async () => {
  for (const size of [DESKTOP, PHONE]) {
    await withPage(size, async ({ page }) => {
      await open(page, '/settings/server', 'settings-server');
      const words = await jumpWords(page);
      // (Car commands is there only for an account that can send some)
      assert.deepEqual(words, Object.keys(SECTIONS).filter((w) => w !== 'Car commands' || words.includes(w)));
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > document.documentElement.clientWidth), false, 'nothing wider than the screen');
      for (const word of words) {
        await page.evaluate(() => window.scrollTo(0, 0));
        await page.locator('.ss-jump').getByRole('button', { name: word, exact: true }).click();
        await landed(page, SECTIONS[word]);
      }
    });
  }
});

test('Server and access: an account that only watches has buttons for its own sections alone', RUN, async () => {
  const watch = await devServer(['--role', 'watch']);
  try {
    await withPage(DESKTOP, async ({ page }) => {
      await open(page, '/settings/server', 'settings-server', watch.origin);
      const words = await jumpWords(page);
      assert.ok(words.includes('Updates') && words.includes('Sessions'), words.join(' | '));
      for (const w of ['Certificate and keys', 'Accounts', 'Audit log', 'Storage', 'Full rebuild', 'Move']) assert.ok(!words.includes(w), w);
    });
  } finally { await watch.stop(); }
});

/* ------------------------------------------------------------------ the word Supercharger */

test('A saved place at a Supercharger has the word beside its own name on Charges, Charge and Trip', RUN, async () => {
  for (const size of [DESKTOP, PHONE]) {
    await withPage(size, async ({ page }) => {
      const { id: pid } = (await (await page.request.get(`${server.origin}/api/v1/places?limit=1`)).json()).items[0];
      const as = (c, name, type) => Object.assign(c, { charger_type: type, charger_type_set: false, place: { id: pid, name, kind: 'other' } });
      await answered(page, '/api/v1/cars/c1/charges', ({ items }) => items.forEach((c, i) => {
        if (i % 5 === 0) as(c, 'Lunch stop', 'supercharger');
        else if (i % 5 === 1) as(c, 'Otherton Supercharger', 'supercharger');
        else if (i % 5 === 2) as(c, 'Made-up Yard', 'home');
        // (a name that says the word itself keeps its own order, as Drives and Timeline show it)
        else if (i % 5 === 3) as(c, 'Supercharger Middleton', 'supercharger');
        // (no saved place: its own name is not the owner's)
        else Object.assign(c, { charger_type: 'supercharger', place: null, address: { ...c.address, short: 'Tesla Supercharger, Testville, XA' } });
      }));
      const names = async (sel) => {
        await page.locator(sel).first().waitFor({ timeout: 20000 });
        return new Set((await page.locator(sel).allTextContents()).map((t) => t.trim()));
      };
      await open(page, '/cars/c1/charges?preset=all', 'charges');
      const list = await names('.charges-table td.col-place .main');
      for (const t of ['Lunch stop Supercharger', 'Otherton Supercharger', 'Supercharger Middleton', 'Made-up Yard', 'Testville, XA']) assert.ok(list.has(t), `${t}: ${[...list].join(' | ')}`);
      assert.equal(list.size, 5, [...list].join(' | '));

      await open(page, '/cars/c1/trip?preset=30d', 'trip');
      const trip = await names('.trip-table--charges td.col-place .main');
      assert.ok(trip.has('Lunch stop Supercharger'), [...trip].join(' | '));
      assert.ok(!trip.has('Made-up Yard Supercharger') && !trip.has('Testville, XA Supercharger'));

      const charge = (await (await page.request.get(`${server.origin}/api/v1/cars/c1/charges?limit=1`)).json()).items[0].id;
      let type = 'supercharger';
      await answered(page, `/api/v1/cars/c1/charges/${charge}`, (c) => as(c, 'Lunch stop', type));
      await open(page, `/cars/c1/charges/${charge}`, 'charge');
      assert.equal((await page.locator('.charge-place b').textContent()).trim(), 'Lunch stop Supercharger');
      assert.match(await page.locator('main h1').textContent(), /^Lunch stop Supercharger/);
      type = 'other';
      await page.reload();
      await ready(page, 'charge');
      assert.equal((await page.locator('.charge-place b').textContent()).trim(), 'Lunch stop');
    });
  }
});
