// Settings: Integrations, a connection's own view (?conn=), in Chromium on the dev API server, every built-in pack
// (Instrument; the others are archived): a feed that is empty when it opens still goes live once items come; items
// that came while the list was paused wait behind "N new · show" and go on top, once each, when it goes on; and a link
// to one CAN key's logs (Data health) reads that key's logs from the first read on, its CSV too; a key the car does
// not have reads as every key; an admin of some cars has no connection's live view, only their car's CAN Bridge view.
// A new log of a CAN Bridge is on its list at the first word of it, also one that came while the list was loading.
// Run: node --test ui/tools/conn-detail.test.js. `PACKS=a,b` runs only those. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const { BUILTIN_PACKS } = require('./builtin-packs');
const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

const PACKS = (process.env.PACKS || BUILTIN_PACKS.join(',')).split(',').filter(Boolean);

// the clock runs: the made-up feeds grow by themselves (a local TeslaMate message every 2 s)
function devServer(pack) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', pack),
      '--port', '0'], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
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

async function open(context, url) {
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.goto(url);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-integrations', null, { timeout: 30000 });
  return { page, errors };
}

/** The `#seq` of each row the list shows, top first. */
const seqs = (page) => page.$$eval('.cd-table tr[data-vl-row]', (rows) => rows.map((r) => {
  const m = /#([\d,]+)/.exec(r.textContent || '');
  return m ? Number(m[1].replace(/,/g, '')) : null;
}).filter((x) => x != null));

for (const pack of PACKS) {
  test(`${pack}: a connection's view goes live from empty, holds items while paused, and opens on one CAN key`, { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });

      // 1. empty when it opens: the first reads find nothing, then items come and the list shows them
      {
        let empty = true;
        const feed = '/api/v1/integrations/connections/tiles/feed';
        await context.route((u) => u.pathname === feed, async (route) => {
          const res = await route.fetch();
          const body = await res.json();
          if (empty) Object.assign(body, { items: [], next: null, seq: 0, kept: 0, matching: 0 });
          await route.fulfill({ response: res, json: body });
        });
        const { page, errors } = await open(context, `${server.origin}/settings/integrations?conn=tiles`);
        await page.waitForSelector('.cd-table', { timeout: 30000 });
        await page.waitForTimeout(1500);
        assert.equal((await seqs(page)).length, 0, `${pack}: empty at first`);
        empty = false;
        await page.waitForFunction(() => document.querySelectorAll('.cd-table tr[data-vl-row]').length > 0, null, { timeout: 20000 });
        assert.deepEqual(errors, []);
        await page.close();
        await context.unroute((u) => u.pathname === feed);
      }

      // 2. paused: new items wait behind the button, the rows on screen stay; going on puts them on top, once each
      {
        const asked = [];
        {
          const { page } = await open(context, `${server.origin}/settings/integrations?conn=teslamate_mqtt`);
          // a connection with settings of its own: they come first, its Activity starts closed and reads no feed until opened
          page.on('request', (r) => { if (r.url().includes('/feed')) asked.push(r.url()); });
          await page.waitForSelector('#si-conn .cd-config', { timeout: 30000 });
          await page.waitForTimeout(800);
          assert.equal(await page.$eval('.cd-activity', (d) => d.open), false, `${pack}: Activity starts closed`);
          assert.equal(await page.$('.cd-activity .cd-table'), null, `${pack}: nothing of the feed drawn while it is closed`);
          await page.close();
        }
        const { page, errors } = await open(context, `${server.origin}/settings/integrations?conn=teslamate_mqtt`);
        await page.locator('.cd-activity > summary').click();
        await page.waitForSelector('.cd-table tr[data-vl-row]', { timeout: 30000 });
        assert.deepEqual(asked, [], `${pack}: no feed read while Activity was closed`);
        await page.locator('.seg-btn', { hasText: 'Pause' }).click();
        const before = await seqs(page);
        await page.waitForFunction(() => !document.querySelector('.cd-new')?.hidden, null, { timeout: 20000 });
        assert.deepEqual(await seqs(page), before, `${pack}: the list holds still while paused`);
        const waitingText = await page.locator('.cd-new').innerText();
        const n = Number(/([\d,]+) new/.exec(waitingText)[1].replace(/,/g, ''));
        assert.ok(n > 0, waitingText);
        await page.locator('.seg-btn', { hasText: 'Pause' }).click();
        await page.waitForFunction((top) => {
          const m = /#([\d,]+)/.exec(document.querySelector('.cd-table tr[data-vl-row="0"]')?.textContent || '');
          return m && Number(m[1].replace(/,/g, '')) > top;
        }, before[0], { timeout: 20000 });
        const after = await seqs(page);
        assert.equal(new Set(after).size, after.length, `${pack}: no row twice: ${after}`);
        for (let i = 1; i < after.length; i++) assert.ok(after[i] < after[i - 1], `${pack}: newest first, none skipped: ${after}`);
        assert.ok(after.includes(before[0]), `${pack}: the rows held are still there`);
        assert.ok(await page.locator('.cd-new').isHidden());
        assert.deepEqual(errors, []);
        await page.close();
      }

      // 3. a link to one key's logs: the first read is of that key, the select says it, the CSV is of it
      {
        const probe = await context.newPage();
        await probe.goto(`${server.origin}/`);
        // a key with logs, the car's last such (not the one a list of every key starts with, when there are two)
        const counts = await probe.evaluate(async () => {
          const get = (q) => fetch(`/api/v1/cars/c1/logs/totals${q}`, { headers: { 'X-Sentry-Mate': '1' } }).then((r) => r.json());
          const all = await get('');
          return Promise.all(all.keys.map(async (k) => [k, (await get(`?key=${encodeURIComponent(k)}`)).count]));
        });
        await probe.close();
        const key = counts.filter(([, n]) => n > 0).pop()[0];
        const asked = [];
        await context.route((u) => u.pathname === '/api/v1/cars/c1/logs', async (route) => {
          asked.push(new URL(route.request().url()).searchParams.get('key'));
          await route.continue();
        });
        const { page, errors } = await open(context, `${server.origin}/settings/integrations?conn=smo:c1&key=${encodeURIComponent(key)}`);
        await page.waitForSelector('.cd-logs tr[data-vl-row]', { timeout: 30000 });
        assert.ok(asked.length > 0 && asked.every((k) => k === key), `${pack}: every read is of ${key}: ${asked}`);
        assert.equal(await page.locator('.cd-key').inputValue(), key);
        const keysShown = await page.locator('.cd-logs tr[data-vl-row] .cd-mono-sub .sub').allInnerTexts();
        assert.ok(keysShown.length && keysShown.every((k) => k.trim() === key), `${pack}: rows of that key only`);
        const csv = await page.locator('.cd-logs a[href*="format=csv"]').first().getAttribute('href');
        assert.match(csv, new RegExp(`key=${encodeURIComponent(key)}`), `${pack}: the CSV is of the key: ${csv}`);
        assert.deepEqual(errors, []);
        await page.close();
        await context.unroute((u) => u.pathname === '/api/v1/cars/c1/logs');
      }

      // 4. a link to a key the car does not have: the logs read as every key, with no error line
      {
        const { page, errors } = await open(context, `${server.origin}/settings/integrations?conn=smo:c1&key=cbk_00000000`);
        await page.waitForSelector('.cd-logs tr[data-vl-row]', { timeout: 30000 });
        await page.waitForTimeout(500);
        assert.equal(await page.locator('.cd-key').inputValue(), '', `${pack}: every key`);
        const shownErrors = await page.$$eval('.cd-err', (els) => els.filter((e) => !e.hidden).map((e) => e.textContent));
        assert.ok(await page.locator('.cd-err').count() > 0, `${pack}: the logs view has an error line`);
        assert.deepEqual(shownErrors, [], `${pack}: no error line shown`);
        assert.deepEqual(errors, []);
        await page.close();
      }

      // 5. an admin of some cars: no connection's live view (a ring is about any car); their car's CAN Bridge view stays
      {
        const H = { 'X-Sentry-Mate': '1' };
        const made = await context.request.post(`${server.origin}/api/v1/accounts`, { headers: H,
          data: { name: 'fleet', password: 'made-up-pass-9', role: 'admin', cars: ['c1'], confirm_password: 'sentry-mate-dev' } });
        assert.equal(made.status(), 201, await made.text());
        const some = await browser.newContext({ viewport: { width: 1440, height: 900 } });
        const signed = await some.request.post(`${server.origin}/api/v1/session`, { headers: H, data: { name: 'fleet', password: 'made-up-pass-9' } });
        assert.equal(signed.status(), 200, await signed.text());
        assert.equal((await some.request.get(`${server.origin}/api/v1/me`, { headers: H }).then((r) => r.json())).name, 'fleet');
        const asked = [];
        some.on('request', (r) => { if (r.url().includes('/feed')) asked.push(r.url()); });
        const { page, errors } = await open(some, `${server.origin}/settings/integrations?conn=teslamate_mqtt`);
        await page.waitForTimeout(1000);
        assert.equal(await page.locator('.cd-wrap').count(), 0, `${pack}: no live view of a connection for them`);
        assert.deepEqual(asked, [], `${pack}: no feed read`);
        await page.waitForSelector('a.co-row', { state: 'attached', timeout: 20000 });
        const hrefs = await page.$$eval('a.co-row', (els) => els.map((e) => e.getAttribute('href')));
        assert.ok(hrefs.length > 1, `${pack}: the Overview's rows`);
        assert.ok(hrefs.every((h) => !/[?&]conn=(?!smo%3A|smo:)/.test(h || '')), `${pack}: no row opens a live view: ${hrefs}`);
        await page.close();
        const own = await open(some, `${server.origin}/settings/integrations?conn=smo:c1`);
        await own.page.waitForSelector('.cd-logs tr[data-vl-row]', { timeout: 30000 });
        assert.deepEqual([...errors, ...own.errors], []);
        await own.page.close();
        await some.close();
      }
    } finally {
      await server.stop();
      await browser.close();
    }
  });
}

// Before the page's own scripts: a stream that opens at once and sends what window.__send is given.
function fakeStream() {
  const open = new Set();
  window.EventSource = class extends EventTarget {
    constructor(url) {
      super();
      this.url = String(url);
      this.readyState = 0;
      setTimeout(() => {
        if (this.readyState === 2) return;
        this.readyState = 1;
        open.add(this);
        this.dispatchEvent(new Event('open'));
      }, 0);
    }
    close() { this.readyState = 2; open.delete(this); }
  };
  window.__send = (type, data) => {
    for (const es of open) es.dispatchEvent(new MessageEvent(type, { data: JSON.stringify(data) }));
    return open.size;
  };
}

const NEW_LOG = 987654; // its number: the top row says #987,654 or #987654
for (const pack of PACKS) {
  test(`${pack}: a new log is listed at the first word of it, also while the list loads`, { skip: !playwright && 'Playwright is not installed', timeout: 120000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const overview = await (await browser.newContext()).request.get(`${server.origin}/api/v1/integrations/overview`).then((r) => r.json());
      for (const when of ['listed', 'loading', 'nothing new']) {
        const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: 'block' });
        await context.addInitScript(fakeStream);
        const page = await context.newPage();
        const errors = [];
        page.on('pageerror', (e) => errors.push(e.message));
        let more = false, release, listAsked;
        const held = when === 'loading' ? new Promise((r) => { release = r; }) : null;
        const asked = new Promise((r) => { listAsked = r; });
        const change = async (route, f) => {
          const { 'if-none-match': _, ...headers } = route.request().headers(); // (whole each time, never a 304)
          const res = await route.fetch({ headers });
          const body = await res.json();
          if (more) f(body);
          const { etag: __, ...out } = res.headers();
          return () => route.fulfill({ status: 200, headers: out, json: body }).catch(() => {}); // (the page may have left it)
        };
        await page.route((u) => u.pathname === '/api/v1/cars/c1/logs' && !u.searchParams.has('after'), async (route) => {
          const go = await change(route, (b) => b.items.unshift({ ...b.items[0], name: b.items[0].name.replace(/_\d+\.log\.xz$/, `_${NEW_LOG}.log.xz`) }));
          listAsked();
          await held;
          await go();
        });
        await page.route((u) => u.pathname === '/api/v1/cars/c1/logs/totals', async (route) => (await change(route, (b) => { b.count += 1; }))());
        await page.goto(`${server.origin}/settings/integrations?conn=smo:c1`);
        await asked;
        if (!held) await page.waitForSelector('.cd-logs tr[data-vl-row]', { timeout: 30000 });
        const before = held ? null : await seqs(page);
        // the stream's first word of the connection
        const word = structuredClone(overview);
        const row = word.connections.find((c) => c.id === 'smo:c1');
        if (when !== 'nothing new') { more = true; row.newest_log_ms += 60000; row.day.count += 1; }
        // (the totals are read again after the list: the last thing the page does when no row is new)
        const again = when !== 'nothing new' ? null : page.waitForResponse((r) => new URL(r.url()).pathname === '/api/v1/cars/c1/logs/totals', { timeout: 20000 });
        assert.equal(await page.evaluate((d) => window.__send('connections', d), word), 1, 'the one stream');
        release?.();
        if (when === 'nothing new') {
          await (await again).finished();
          await page.evaluate(() => new Promise((r) => { requestAnimationFrame(() => requestAnimationFrame(r)); }));
          assert.deepEqual(await seqs(page), before, `${pack}: no row twice`);
        } else {
          await page.waitForFunction((n) => document.querySelector('.cd-table tr[data-vl-row="0"]')?.textContent.replace(/,/g, '').includes(`#${n}`), NEW_LOG, { timeout: 20000 });
          const now = await seqs(page);
          assert.equal(now.filter((n) => n === NEW_LOG).length, 1, `${pack}: once: ${now}`);
          assert.equal(new Set(now).size, now.length, `${pack}: no row twice: ${now}`);
          const count = await page.evaluate(() => fetch('/api/v1/cars/c1/logs/totals', { headers: { 'X-Sentry-Mate': '1' } }).then((r) => r.json()).then((t) => t.count));
          const shown = await page.locator('.cd-lede-n').innerText();
          assert.equal(Number(/^([\d,]+) logs/.exec(shown)[1].replace(/,/g, '')), count, `${pack}: the count goes along: ${shown}`);
        }
        assert.deepEqual(errors, []);
        await context.close();
      }
    } finally {
      await server.stop();
      await browser.close();
    }
  });
}
