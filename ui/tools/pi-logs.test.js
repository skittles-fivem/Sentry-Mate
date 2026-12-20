// The logs of a car's Sentry USB (/cars/{car}/logs/sentry-usb), in Chromium on the dev API server (its made-up files of
// c1): the files with their words, the chosen one in the address; a log newest first with a restart, a new file, missing
// lines and a clock that was not set between the lines; the search and the time range; HTML in a line is text; a long
// line opened by keyboard; a small file with its older versions; new lines come in at the top of the list by themselves,
// and further down wait behind a button while the place stays; the downloads; "Get the logs now" and why it can't; Delete
// all, after a dialog, down to the empty state. A car without a Sentry USB, a watch account, and a phone that scrolls
// only up and down. Run: node --test ui/tools/pi-logs.test.js. Skipped when Playwright is not installed.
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
const open = async (page, origin, query = '', car = 'c1') => { await page.goto(`${origin}/cars/${car}/logs/sentry-usb${query}`); await ready(page, 'pi-logs'); };
const count = (page, n) => page.waitForFunction((x) => document.querySelectorAll('.pl-lines > .pl-row').length === x && !document.querySelector('.pl-view[aria-busy]'), n);
/** What can be seen of the list: 'line: <text>' or 'mark: <words>'. */
const listed = (page) => page.evaluate(() => [...document.querySelectorAll('.pl-lines > li')].filter((li) => li.getClientRects().length)
  .map((li) => (li.classList.contains('pl-mark') ? `mark: ${li.textContent}` : `line: ${li.querySelector('.pl-msg').textContent}`)));
const row = (page, text) => page.locator('.pl-lines > .pl-row', { hasText: text });
const sends = async (context, origin, data) => assert.equal((await context.request.post(`${origin}/__dev/pi-log`, { data: { car: 'c1', ...data } })).status(), 200);
const read = async (context, origin, rest) => (await context.request.get(`${origin}/api/v1/cars/c1/pi-logs${rest}`, { headers: H })).json();
const wide = (page) => page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);

test('the files, a log newest first with what lies between its lines, the search and the time range', OPTS, async () => {
  await withPage([], DESKTOP, async ({ page, context, origin }) => {
    await page.goto(`${origin}/cars/c1/logs`);
    await ready(page, 'logs');
    await page.click('.lg-log--usb .lg-foot a.btn--primary');
    await ready(page, 'pi-logs');
    assert.equal(new URL(page.url()).pathname, '/cars/c1/logs/sentry-usb');

    // the files: words for the known ones, the bare name for another
    const names = (await read(context, origin, '')).files.map((f) => f.name);
    assert.equal(await page.locator('.pl-file').count(), names.length);
    assert.match(await page.locator('.pl-file', { hasText: 'archiveloop.log' }).textContent(), /^Saving the footage.*some lines missing$/);
    assert.equal(await page.locator('.pl-file', { hasText: 'my-own-script.log' }).locator('.pl-file-raw').count(), 0);

    // the log with the newest lines first, over a restart
    assert.equal(await page.textContent('.pl-raw'), 'journal.log');
    const all = (await read(context, origin, '/lines?name=journal.log&limit=500')).items;
    await count(page, 100);
    assert.deepEqual((await listed(page)).filter((x) => x.startsWith('line')), all.slice(0, 100).map((r) => `line: ${r.text}`));
    await page.click('button:has-text("Load more")');
    await count(page, all.length);
    assert.equal(await page.locator('.pl-foot button').isVisible(), false, 'no more to load');
    const shown = await listed(page), marks = shown.filter((x) => x.startsWith('mark'));
    assert.deepEqual(marks, ['mark: A new file began', 'mark: The Sentry USB restarted', 'mark: The Sentry USB’s clock was not set: the times above may be wrong'], 'the clock once, not under each line');
    assert.match(shown[shown.indexOf(marks[0]) - 1], /Started service 1 of 4$/, 'under the first line after the restart');

    // another file: in the address, and back
    await page.locator('.pl-file', { hasText: 'archiveloop.log' }).click();
    await ready(page, 'pi-logs');
    assert.equal(new URL(page.url()).search, '?file=archiveloop.log');
    const arch = (await read(context, origin, '/lines?name=archiveloop.log')).items;
    await count(page, arch.length);
    assert.equal(await page.locator('.pl-file[aria-current="true"]').count(), 1);
    assert.equal(await page.textContent('.pl-title'), 'Saving the footage');
    assert.ok((await listed(page)).some((x) => /^mark: Some lines are missing here/.test(x)));
    // HTML in a line is text
    assert.equal(await row(page, '<img src=x onerror=alert(1)><b>bold</b>').count(), 1);
    assert.equal(await page.locator('.pl-lines :is(img, b, a, script)').count(), 0);
    // a long line, opened by keyboard
    const long = row(page, 'Checked clips'), all1 = long.locator('button');
    assert.equal(await long.locator('text=clip-059-front.mp4').isVisible(), false);
    await all1.focus();
    await page.keyboard.press('Enter');
    assert.equal(await all1.getAttribute('aria-expanded'), 'true');
    assert.equal(await long.locator('.pl-msg > span').isVisible(), true);
    // lines that name no time say so
    assert.equal(await page.locator('.pl-time--near').count(), 2);
    await page.goBack();
    await ready(page, 'pi-logs');
    await count(page, 100);
    assert.equal(await page.textContent('.pl-raw'), 'journal.log');

    // the search and the time
    await page.fill('.pl-search', 'STARTED service');
    await count(page, 4);
    await page.fill('.pl-search', 'nothing says this');
    await page.waitForSelector('text=Nothing matches');
    await page.click('button:has-text("Clear the filters")');
    await count(page, 100);
    await page.selectOption('.pl-range', { label: 'Last hour' });
    await count(page, 4);
    await page.selectOption('.pl-range', { label: 'From and to…' });
    const zone = (await (await context.request.get(`${origin}/api/v1/cars/c1`, { headers: H })).json()).time_zone;
    const [asked] = await Promise.all([page.waitForRequest((r) => /pi-logs\/lines\?.*from_ms=/.test(r.url())), page.fill('.pl-own label:first-child input', '2026-11-16T03:00')]);
    const from = Number(new URL(asked.url()).searchParams.get('from_ms'));
    assert.equal(new Intl.DateTimeFormat('sv-SE', { timeZone: zone, dateStyle: 'short', timeStyle: 'short' }).format(from), '2026-11-16 03:00', 'in the time zone of the page');
    await count(page, all.filter((r) => r.at_ms >= from).length);
    await page.fill('.pl-own label:last-child input', '2026-11-15T03:00');
    await page.waitForSelector('.pl-err:has-text("“From” must be before “To”")');
  });
});

test('a file after one that never came: a new file and missing lines at the same place', OPTS, async () => {
  await withPage([], DESKTOP, async ({ page, origin }) => {
    await open(page, origin, '?file=sentryusb-ble.log');
    await count(page, 6);
    assert.deepEqual((await listed(page)).map((x) => (x.startsWith('mark') ? x : 'line')), ['line', 'line', 'line',
      'mark: Some lines are missing here: the Sentry USB no longer had them', 'mark: A new file began', 'line', 'line', 'line']);
    assert.match(await page.locator('.pl-file[aria-current="true"]').textContent(), /some lines missing$/);
  });
});

test('a small file as its text, with its older versions', OPTS, async () => {
  await withPage(['--sse-interval-ms', '300'], DESKTOP, async ({ page, context, origin }) => {
    await open(page, origin, '?file=wifi-health-latest.txt');
    const text = page.locator('.pl-text');
    assert.match(await text.textContent(), /-58 dBm\n<b>Drop-outs today:<\/b> 2/);
    assert.equal(await page.locator('.pl-lines').isVisible(), false);
    const pick = page.locator('select[aria-label="Version"]');
    assert.equal(await pick.locator('option').count(), 3);
    await pick.selectOption({ index: 2 });
    await page.waitForFunction(() => /-71 dBm/.test(document.querySelector('.pl-text').textContent));
    // a new version leaves the older one that is being read, and shows by itself when the newest is
    await page.waitForTimeout(1500); // (the live stream is up)
    await sends(context, origin, { name: 'wifi-health-latest.txt', kind: 'state', text: 'Strength: -50 dBm' });
    await page.waitForFunction(() => document.querySelectorAll('select[aria-label="Version"] option').length === 4);
    assert.match(await text.textContent(), /-71 dBm/);
    assert.equal(await pick.inputValue(), '3');
    await pick.selectOption({ index: 0 });
    await page.waitForFunction(() => document.querySelector('.pl-text').textContent === 'Strength: -50 dBm');
  });
});

test('new lines come in at the top, and wait behind a button further down', OPTS, async () => {
  await withPage(['--sse-interval-ms', '300'], DESKTOP, async ({ page, context, origin }) => {
    await open(page, origin);
    await page.waitForTimeout(1500); // (the live stream is up)
    const first = () => page.evaluate(() => document.querySelector('.pl-lines .pl-msg').textContent);
    await sends(context, origin, { name: 'journal.log', text: 'First new line' });
    await page.waitForFunction(() => document.querySelector('.pl-lines .pl-msg').textContent === 'First new line');

    // further down: nothing moves
    await page.evaluate(() => window.scrollTo(0, document.documentElement.scrollHeight));
    await page.waitForFunction(() => document.querySelector('.pl-lines').getBoundingClientRect().top < -200);
    await page.waitForTimeout(500);
    const place = () => page.evaluate(() => Math.round(document.querySelectorAll('.pl-lines > .pl-row')[90].getBoundingClientRect().top));
    const before = await place();
    await sends(context, origin, { name: 'journal.log', text: 'Second new line' });
    await page.waitForSelector('button:has-text("1 new")');
    assert.equal(await place(), before);
    assert.equal(await first(), 'First new line', 'it waits');
    await page.click('button:has-text("1 new")');
    await page.waitForFunction(() => document.querySelector('.pl-lines .pl-msg').textContent === 'Second new line');
    await page.waitForFunction(() => { const r = document.querySelector('.pl-lines').getBoundingClientRect(); return r.top >= 0 && r.top < innerHeight; });
    assert.equal(await page.locator('.pl-newbar button').isVisible(), false);
  });
});

test('back to the address without a file: the one it showed, though another has newer lines by now', OPTS, async () => {
  await withPage(['--sse-interval-ms', '300'], DESKTOP, async ({ page, context, origin }) => {
    await open(page, origin);
    assert.equal(await page.textContent('.pl-raw'), 'journal.log');
    await page.locator('.pl-file', { hasText: 'archiveloop.log' }).click();
    await page.waitForFunction(() => document.querySelector('.pl-raw').textContent === 'archiveloop.log');
    await page.waitForTimeout(1500); // (the live stream is up)
    await sends(context, origin, { text: 'A newer line' });
    await page.waitForFunction(() => document.querySelector('.pl-lines .pl-msg')?.textContent === 'A newer line');
    assert.equal((await read(context, origin, '')).files[0].name, 'archiveloop.log', 'it would be the first now');
    await page.goBack();
    await page.waitForFunction(() => document.querySelector('.pl-raw').textContent === 'journal.log');
    await count(page, 100);
  });
});

test('a pairing that must be made again: said so, and the logs still come in', OPTS, async () => {
  await withPage(['--control', 'needs-repair', '--sse-interval-ms', '300'], DESKTOP, async ({ page, context, origin }) => {
    await open(page, origin);
    assert.match(await page.textContent('.pl-usb'), /Must be paired again.*Its logs come in all the same/s);
    assert.equal(await page.locator('button:has-text("Get the logs now")').isVisible(), false);
    await page.waitForTimeout(1500); // (the live stream is up)
    await sends(context, origin, { name: 'journal.log', text: 'Still coming in' });
    await page.waitForFunction(() => document.querySelector('.pl-lines .pl-msg').textContent === 'Still coming in');
    // with nothing kept, here and on the Logs page
    assert.equal((await context.request.delete(`${origin}/api/v1/cars/c1/pi-logs`, { headers: H })).status(), 200);
    await page.waitForSelector('text=must be paired with this car again');
    assert.equal(await page.locator('text=No Sentry USB is paired').count(), 0);
    await page.goto(`${origin}/cars/c1/logs`);
    await ready(page, 'logs');
    assert.match(await page.locator('.lg-log--usb .lg-sum').textContent(), /^Nothing has come yet\. The Sentry USB must be paired with this car again/);
  });
});

test('Get the logs now, and why it can not be done', OPTS, async () => {
  await withPage(['--control', 'ok', '--sse-interval-ms', '300'], DESKTOP, async ({ page, context, origin }) => {
    await open(page, origin, '?file=diagnostics.txt');
    await page.waitForTimeout(1500); // (the live stream is up)
    assert.match(await page.textContent('.pl-usb'), /Connected/);
    const ask = page.locator('.page-actions button:has-text("Get the logs now")');
    await ask.click();
    await page.waitForSelector('.flash-note:has-text("Asked")');
    // its new report comes in by itself
    await page.waitForFunction(() => document.querySelectorAll('select[aria-label="Version"] option').length === 2);
    for (const [scenario, words] of [['offline', 'not connected right now'], ['older-usb', 'needs an update']]) {
      assert.equal((await context.request.post(`${origin}/__dev/control`, { data: { scenario } })).status(), 200);
      await ask.click();
      await page.waitForSelector(`.flash-note:has-text("${words}")`);
    }
  });
});

test('the downloads, and Delete all down to the empty state', OPTS, async () => {
  await withPage(['--sse-interval-ms', '300'], DESKTOP, async ({ page, context, origin }) => {
    await open(page, origin);
    const zip = page.locator('.page-actions a:has-text("Download everything")');
    assert.equal(await zip.getAttribute('href'), '/api/v1/cars/c1/pi-logs/zip');
    assert.equal(await page.locator('a:has-text("Download this file")').getAttribute('href'), '/api/v1/cars/c1/pi-logs/file?name=journal.log');
    assert.equal(await page.locator('button:has-text("Get the logs now")').isVisible(), false, 'no Sentry USB is paired');

    const rows = await page.locator('.pl-row').count();
    await page.click('.page-actions button:has-text("Delete all")');
    await page.waitForSelector('dialog[open]');
    await page.click('dialog[open] button:has-text("Cancel")');
    await page.waitForFunction(() => !document.querySelector('dialog[open]'));
    assert.equal(await page.locator('.pl-row').count(), rows, 'nothing deleted');
    await page.click('.page-actions button:has-text("Delete all")');
    await page.waitForSelector('dialog[open]');
    await page.click('dialog[open] button:has-text("Delete all")');
    await page.waitForSelector('text=No Sentry USB is paired with this car');
    await page.waitForSelector('.flash-note:has-text("Deleted")');
    assert.equal(await page.locator('.pl-body').isVisible(), false);
    assert.equal(await page.locator('.page-actions button:has-text("Delete all")').isDisabled(), true);
    assert.equal(await zip.getAttribute('href'), null);
    // the first line after that: the list again
    await page.waitForTimeout(1500); // (the live stream is up)
    await sends(context, origin, { text: 'Back again' });
    await count(page, 1);
    assert.equal(await page.locator('.pl-body').isVisible(), true);
  });
});

test('a car without one, and a watch account', OPTS, async () => {
  await withPage([], DESKTOP, async ({ page, origin }) => {
    await open(page, origin, '', 'c2');
    assert.match(await page.locator('.empty a:has-text("Car control")').getAttribute('href'), /^\/settings\/car-control/);
    assert.equal(await page.locator('.pl-filters').first().isVisible(), false);
  });
  await withPage(['--role', 'watch'], DESKTOP, async ({ page, origin }) => {
    const asked = [];
    page.on('request', (r) => { if (/\/pi-logs/.test(new URL(r.url()).pathname) && r.url().includes('/api/')) asked.push(r.url()); });
    await open(page, origin);
    assert.ok(await page.locator('text=For admins').first().isVisible());
    assert.equal(await page.locator('.pl-lines').count(), 0);
    assert.deepEqual(asked, [], 'nothing asked for');
  });
});

test('a phone: no sideways scroll, and the files above the log', OPTS, async () => {
  await withPage([], PHONE, async ({ page, origin }) => {
    await open(page, origin);
    assert.ok(await wide(page) <= 0);
    const seen = () => page.evaluate(() => [...document.querySelectorAll('.pl-files > li')].filter((li) => li.getClientRects().length).length);
    assert.equal(await seen(), 6);
    await page.click('button:has-text("Show all 7 files")');
    assert.equal(await seen(), 7);
    await page.locator('.pl-file', { hasText: 'archiveloop.log' }).click();
    await ready(page, 'pi-logs');
    await page.waitForFunction(() => { const r = document.querySelector('.pl-view').getBoundingClientRect(); return r.top >= 0 && r.top < innerHeight / 2; });
    await page.click('button:has-text("Show all of it")');
    await page.selectOption('.pl-range', { label: 'From and to…' });
    assert.ok(await wide(page) <= 0, 'with a long line open and the times');
    const out = await page.evaluate(() => [...document.querySelectorAll('.pl *')].filter((e) => e.getClientRects().length && e.getBoundingClientRect().right > innerWidth + 0.5).map((e) => e.className));
    assert.deepEqual(out, []);
  });
});
