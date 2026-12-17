// The SMO app's own log of a car (/settings/cars/{car}/app-log), in Chromium on the dev API server (its made-up lines of
// c1: three runs of the app, a freeze of 13 hours, a crash with a stack trace, a message that holds HTML): newest first
// with the app's starts and the silence between the lines; the filters and the search; a long message opened by click
// and by keyboard; HTML in a message is text; new lines come in at the top of the list by themselves, and further down
// wait behind a button while the place and the opened line stay; Download; Delete all, after a dialog, down to the empty
// state. A car that sent nothing has the empty state, a watch account is refused, a phone scrolls only up and down.
// Run: node --test ui/tools/app-log.test.js. Skipped when Playwright is not installed.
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
const H = { 'X-Sentry-Mate': '1' };
const DESKTOP = { viewport: { width: 1440, height: 900 }, locale: 'en-US', timezoneId: 'America/Los_Angeles', serviceWorkers: 'block' };
const PHONE = { viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, locale: 'en-US', timezoneId: 'America/Los_Angeles', serviceWorkers: 'block' };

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

/** f({ page, context, origin }) with a page that must log no error and open no dialog of the browser's own. */
async function withPage(args, options, f) {
  const browser = await playwright.chromium.launch();
  const server = await devServer(args);
  try {
    const context = await browser.newContext(options), page = await context.newPage(), errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    page.on('dialog', (d) => { errors.push(`a dialog: ${d.message()}`); d.dismiss(); });
    await f({ page, context, origin: server.origin });
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
    await server.stop();
  }
}
const ready = (page, id) => page.waitForFunction((x) => document.documentElement.dataset.ready === x, id, { timeout: 30000 });
const open = async (page, origin, car = 'c1') => { await page.goto(`${origin}/settings/cars/${car}/app-log`); await ready(page, 'settings-app-log'); };
/** The list as it stands: 'line: <message>' or 'mark: <words>', with plain spaces. */
const listed = (page) => page.evaluate(() => [...document.querySelectorAll('.al-list > li')].map((li) => (li.classList.contains('al-mark') ? `mark: ${li.textContent}` : `line: ${li.querySelector('.al-msg').textContent}`).replace(/\s+/g, ' ').trim()));
const count = (page, n) => page.waitForFunction((x) => document.querySelectorAll('.al-list > .al-row').length === x && !document.querySelector('.al-list[aria-busy]'), n);
const row = (page, text) => page.locator('.al-list > .al-row', { hasText: text });
const sends = async (context, origin, msg) => assert.equal((await context.request.post(`${origin}/__dev/app-log`, { data: { car: 'c1', msg } })).status(), 200);

test('the lines, newest first, with the starts, the silence, the filters and a stack trace that opens', OPTS, async () => {
  await withPage([], DESKTOP, async ({ page, context, origin }) => {
    // from the car's settings
    await page.goto(`${origin}/settings/cars/c1`);
    await ready(page, 'settings-cars');
    await page.click('a:has-text("SMO app log")');
    await ready(page, 'settings-app-log');
    assert.equal(new URL(page.url()).pathname, '/settings/cars/c1/app-log');

    const api = `${origin}/api/v1/cars/c1/app-logs`;
    const all = (await (await context.request.get(`${api}?limit=500`, { headers: H })).json()).items;
    assert.match(await page.textContent('.al-app'), /415/, 'the build');
    assert.match((await page.textContent('.al-app')).replace(/\s/g, ' '), new RegExp(`${all.length} lines`));
    await count(page, 50);
    const first = await listed(page);
    assert.deepEqual(first.filter((x) => x.startsWith('line')), all.slice(0, 50).map((r) => `line: ${r.msg}`));
    // the app's start stands under its first line
    const at = first.findIndex((x) => x.startsWith('mark'));
    assert.deepEqual([first[at - 1], first[at]], ['line: SMO started', 'mark: App started (build 415)']);

    // older lines, down to the freeze
    await page.click('button:has-text("Load more")');
    await count(page, 100);
    const more = await listed(page);
    const gap = more.findIndex((x) => /^mark: No lines for 13 h 04 min$/.test(x));
    assert.ok(gap > 0, JSON.stringify(more.slice(-20)));
    assert.equal(more[gap - 1], 'line: The main thread did not answer for 13 h 4 min', 'under the line that came after it');
    await page.click('button:has-text("Load more")');
    await count(page, all.length);
    assert.equal(await page.locator('.al-foot button').isVisible(), false, 'no more to load');

    // HTML in a message is text
    assert.equal(await row(page, '<img src=x onerror=alert(1)><b>bold</b>').count(), 1);
    assert.equal(await page.locator('.al-list :is(img, b, a, script)').count(), 0);
    assert.match(await row(page, 'A tag this page was never told of').textContent(), /zorblax/);

    // a stack trace: cut until it is opened, by click and by keyboard
    const crash = row(page, 'IllegalStateException'), head = crash.locator('.al-head');
    assert.equal(await head.getAttribute('aria-expanded'), 'false');
    assert.ok(await crash.locator('.al-msg').evaluate((e) => e.scrollHeight > e.clientHeight + 4), 'cut');
    await head.click();
    assert.equal(await head.getAttribute('aria-expanded'), 'true');
    const full = crash.locator('.al-full').first();
    assert.equal(await full.textContent(), all.find((r) => r.tag === 'crash').msg);
    assert.equal(await full.evaluate((e) => getComputedStyle(e).whiteSpace), 'pre-wrap');
    assert.match(await crash.locator('.al-body').textContent(), /Received by the server/, 'it came minutes after the app wrote it');
    assert.match(await crash.locator('.al-data').textContent(), /"thread": "capture"/);
    await head.focus();
    await page.keyboard.press('Enter');
    assert.equal(await head.getAttribute('aria-expanded'), 'false');
    assert.equal(await full.isVisible(), false);
    await page.keyboard.press('Space');
    assert.equal(await full.isVisible(), true);

    // the filters and the search
    await page.selectOption('select[aria-label="Level"]', { label: 'Errors only' });
    await count(page, 2);
    assert.ok((await listed(page)).some((x) => /^mark: No lines for 13 h/.test(x)), 'a filter hides no freeze');
    const newer = page.locator('.al-newer');
    assert.equal((await newer.textContent()).trim(), 'App started', 'nor a start after the newest line it shows');
    // a read that fails leaves no old list that later lines join: it is read again as a whole
    await page.route('**/app-logs?level=warn**', (r) => r.abort());
    await page.selectOption('select[aria-label="Level"]', { label: 'Warnings and errors' });
    await page.waitForSelector('.al-err:not([hidden])');
    await page.unroute('**/app-logs?level=warn**');
    await sends(context, origin, 'One more line');
    const some = all.filter((r) => r.level === 'warn' || r.level === 'error').length;
    await count(page, some);
    await page.waitForSelector('.al-err', { state: 'hidden' });
    all.unshift(...(await (await context.request.get(`${api}?limit=1`, { headers: H })).json()).items);
    await page.selectOption('select[aria-label="Level"]', { label: 'Every level' });
    await page.selectOption('select[aria-label="Tag"]', { label: 'zorblax' });
    await count(page, 1);
    assert.equal(await newer.isVisible(), false);
    await page.selectOption('select[aria-label="Tag"]', { label: 'Every tag' });
    const runs = await page.locator('select[aria-label="App run"] option').allTextContents();
    assert.equal(runs.length, 4);
    assert.match(runs[1], /build 415$/);
    await page.selectOption('select[aria-label="App run"]', { index: 1 });
    await count(page, all.filter((r) => r.run === all[0].run).length);
    await page.selectOption('select[aria-label="App run"]', { index: 0 });
    await page.fill('.al-search', 'enodev');
    await count(page, 1);
    await page.fill('.al-search', 'nothing says this');
    await page.waitForSelector('text=Nothing matches');
    await page.click('button:has-text("Clear the filters")');
    await count(page, 50);
  });
});

test('new lines come in at the top, and wait behind a button further down', OPTS, async () => {
  await withPage(['--sse-interval-ms', '300'], DESKTOP, async ({ page, context, origin }) => {
    await open(page, origin);
    await page.waitForTimeout(1500); // (the live stream is up)
    const html = row(page, '<img src=x').locator('.al-head');
    await html.click();
    await sends(context, origin, 'First new line');
    await page.waitForFunction(() => document.querySelector('.al-list .al-msg').textContent === 'First new line');
    assert.equal(await html.getAttribute('aria-expanded'), 'true', 'an opened line stays open');

    // further down: nothing moves
    await page.locator('.al-list > .al-row').nth(40).scrollIntoViewIfNeeded();
    await page.evaluate(() => window.scrollTo(0, document.documentElement.scrollHeight));
    await page.waitForFunction(() => document.querySelector('.al-list').getBoundingClientRect().top < -200);
    await page.waitForTimeout(500);
    const place = () => page.evaluate(() => Math.round(document.querySelectorAll('.al-list > .al-row')[40].getBoundingClientRect().top));
    const before = await place();
    await sends(context, origin, 'Second new line');
    await page.waitForSelector('button:has-text("1 new")');
    assert.equal(await place(), before);
    assert.equal(await row(page, 'Second new line').count(), 0, 'it waits');
    await page.click('button:has-text("1 new")');
    await page.waitForFunction(() => document.querySelector('.al-list .al-msg').textContent === 'Second new line');
    await page.waitForFunction(() => { const r = document.querySelector('.al-list').getBoundingClientRect(); return r.top >= 0 && r.top < innerHeight; });
    assert.equal(await page.locator('.al-newbar button').isVisible(), false);
    assert.equal(await html.getAttribute('aria-expanded'), 'true');
  });
});

test('Download, and Delete all down to the empty state', OPTS, async () => {
  await withPage([], DESKTOP, async ({ page, context, origin }) => {
    await open(page, origin);
    const n = (await (await context.request.get(`${origin}/api/v1/cars/c1/app-logs/summary`, { headers: H })).json()).lines;
    const link = page.locator('.page-actions a:has-text("Download")');
    assert.equal(await link.getAttribute('href'), '/api/v1/cars/c1/app-logs/file');
    const file = await context.request.get(`${origin}/api/v1/cars/c1/app-logs/file`);
    assert.match(file.headers()['content-disposition'], /^attachment; filename="smo-app-log-c1-\d{4}-\d\d-\d\d\.ndjson"$/);
    assert.equal((await file.text()).trim().split('\n').length, n);

    await page.click('button:has-text("Delete all")');
    await page.waitForSelector('dialog[open]');
    await page.click('dialog[open] button:has-text("Cancel")');
    await page.waitForFunction(() => !document.querySelector('dialog[open]'));
    assert.equal(await page.locator('.al-list > .al-row').count(), 50, 'nothing deleted');
    await page.click('.page-actions button:has-text("Delete all")');
    await page.waitForSelector('dialog[open]');
    await page.click('dialog[open] button:has-text("Delete all")');
    await page.waitForSelector('text=Nothing has come yet');
    await page.waitForSelector(`.flash-note:has-text("Deleted ${n} lines")`);
    assert.equal(await page.locator('.al-list').isVisible(), false);
    assert.equal(await page.locator('.page-actions button:has-text("Delete all")').isDisabled(), true);
    assert.equal(await link.getAttribute('href'), null);
    // the first line after that: the list again
    await sends(context, origin, 'Back again');
    await count(page, 1);
    assert.equal(await page.locator('text=Nothing has come yet').isVisible(), false);
  });
});

test('a car that sent nothing, and a watch account', OPTS, async () => {
  await withPage([], DESKTOP, async ({ page, origin }) => {
    await open(page, origin, 'c2');
    assert.ok(await page.locator('text=SMO sends its own log from a newer build on.').isVisible());
    assert.equal(await page.locator('.al-filters').isVisible(), false);
  });
  await withPage(['--role', 'watch'], DESKTOP, async ({ page, origin }) => {
    const asked = [];
    page.on('request', (r) => { if (/\/app-logs/.test(r.url())) asked.push(r.url()); });
    await open(page, origin);
    assert.ok(await page.locator('text=For admins').first().isVisible());
    assert.equal(await page.locator('.al-list').count(), 0);
    assert.deepEqual(asked, [], 'nothing asked for');
    await page.goto(`${origin}/settings/cars/c1`);
    await ready(page, 'settings-cars');
    assert.equal(await page.locator('a:has-text("SMO app log")').count(), 0);
  });
});

test('a phone: no sideways scroll, with every line open', OPTS, async () => {
  await withPage([], PHONE, async ({ page, origin }) => {
    await open(page, origin);
    await page.selectOption('select[aria-label="Level"]', { label: 'Warnings and errors' });
    await count(page, 4);
    const wide = () => page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
    assert.ok(await wide() <= 0);
    for (const h of await page.locator('.al-head').all()) await h.click();
    assert.equal(await page.locator('.al-head[aria-expanded="true"]').count(), 4);
    assert.ok(await wide() <= 0, 'opened too');
    const out = await page.evaluate(() => [...document.querySelectorAll('.al-lines *')].filter((e) => e.getClientRects().length && e.getBoundingClientRect().right > innerWidth + 0.5).map((e) => e.className));
    assert.deepEqual(out, []);
  });
});
