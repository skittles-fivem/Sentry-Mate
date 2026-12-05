// The Server health panel of Data health (/system) in every built-in pack, in Chromium on the dev API server, for an
// admin of some cars: the server gives them no counts of every car (`db`, `malloc`, `engine`, `ingest.cached_cars`, the
// timings: null), so the panel leaves Cars open, Open stores take, Cars kept in memory, the day cache, the car list's
// saves, the server's memory and the work holding cars out, never "0 of 0" or 0 and never another car's name; the admin
// of every car still has them, on a computer and on a 390 px phone without the page running off the side. On a build
// whose allocator gives no figures (`--allocator other`) the memory says so in one line. A day cache whose limit the
// server could not size from free memory (`cache_limit_from: "unknown"`, rewritten in the browser) says its fixed size,
// then why, and no cap (the server says unknown only when the cap does not bound the size).
// Run: node --test ui/tools/health-some-cars.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const { BUILTIN_PACKS } = require('./builtin-packs');
const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
const H = { 'X-Sentry-Mate': '1' };
const ROWS = ['Cars open', 'Open stores take', 'Cars kept in memory'];
// what the server sends of every car (the dev server's made-up figures): the day cache, the car list's saves, the
// allocator's memory and what holds each car now (Maple held while its windows are rebuilt, its live values waiting,
// and a log decoded, which the server names no car for)
const EVERY_CAR = ['Day cache', '1.4 GB of 2.8 GB', '2,310 days', 'the machine’s free memory', 'at most 4.3 GB',
  'Car list saves', '18,420 in 2,960 writes', 'Saves per write', '6.2 on average, 31 at most',
  'Server memory', 'In use', 'Held from the system', 'Freed, kept for reuse', 'In RAM', 'Given back',
  'Held and Freed are address space the allocator took and freed, not RAM: they stay the same when memory is given back. In RAM is the RAM the server’s own memory takes, freed memory not yet given back included.',
  'Work now', 'Cars held', 'Work running', 'Live values', 'Busy with Comet: merging',
  'Maple: held by the rebuild of its windows in a new order of its inputs', 'its live values wait',
  'The log 2026-11-30_08-14-02.log.xz · running'];
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

function devServer(pack, args = []) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', pack),
      '--port', '0', '--freeze-clock', ...args], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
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

/** The Server health panel's text (spaces made plain), once it is drawn, and what runs past the right edge. */
async function serverHealth(context, origin) {
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.goto(`${origin}/system`);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'health', null, { timeout: 30000 });
  await page.waitForSelector('.hl-srv-cols', { state: 'attached', timeout: 20000 });
  const { text, wide } = await page.$eval('.hl-srv-panel', (el) => {
    const w = document.documentElement.clientWidth;
    const wide = [...el.querySelectorAll('*')].filter((x) => x.getBoundingClientRect().right > w + 0.5)
      .map((x) => `${x.tagName.toLowerCase()}.${x.className}: ${(x.textContent || '').slice(0, 40)}`);
    if (document.documentElement.scrollWidth > w) wide.push(`the page is ${document.documentElement.scrollWidth} px wide`);
    return { text: (el.textContent || '').replace(/\s+/g, ' '), wide };
  });
  await page.close();
  return { text, wide, errors };
}

for (const pack of BUILTIN_PACKS) {
  test(`${pack}: Server health shows an admin of some cars no count of every car, not even 0`, { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const base = `${server.origin}/api/v1`;
      const every = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const made = await every.request.post(`${base}/accounts`, { headers: H,
        data: { name: 'fleet', password: 'made-up-pass-9', role: 'admin', cars: ['c1'], confirm_password: 'sentry-mate-dev' } });
      assert.equal(made.status(), 201, await made.text());
      const some = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const signed = await some.request.post(`${base}/session`, { headers: H, data: { name: 'fleet', password: 'made-up-pass-9' } });
      assert.equal(signed.status(), 200, await signed.text());

      const all = await serverHealth(every, server.origin);
      for (const r of [...ROWS, ...EVERY_CAR]) assert.ok(all.text.includes(r), `${pack}: every car: ${r}: ${all.text.slice(0, 1600)}`);
      // a log decoded is work the server names no car for (`car` null): it belongs to one car, so it is not "Every car"
      assert.ok(!all.text.includes('Every car:'), `${pack}: work of no named car is not put on every car`);
      assert.deepEqual(all.errors, []);
      const mine = await serverHealth(some, server.origin);
      for (const r of [...ROWS, ...EVERY_CAR]) assert.ok(!mine.text.includes(r), `${pack}: some cars: no ${r}`);
      assert.ok(!/Maple|Atlas/.test(mine.text), `${pack}: some cars: no other car is named`);
      assert.ok(!/\b0 of 0\b|\bnull\b|undefined|NaN/.test(mine.text), `${pack}: some cars: no invented figure: ${mine.text.slice(0, 600)}`);
      assert.ok(mine.text.includes('Upload memory') && mine.text.includes('Server version'), `${pack}: the rest is there`);
      assert.deepEqual(mine.errors, []);
      await some.close();
      await every.close();

      // on a phone (390 px): the same rows, nothing past the right edge
      const phone = await browser.newContext({ ...playwright.devices['iPhone 13'] });
      const ph = await serverHealth(phone, server.origin);
      for (const r of ['Day cache', 'Car list saves', 'Server memory', 'Work now', 'Maple: held by']) assert.ok(ph.text.includes(r), `${pack}: phone: ${r}`);
      assert.deepEqual(ph.wide, [], `${pack}: phone: nothing runs off the side`);
      assert.deepEqual(ph.errors, []);
      await phone.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });

  test(`${pack}: Server health says the memory figures are not available on a build without them`, { skip: !playwright && 'Playwright is not installed', timeout: 120000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack, ['--allocator', 'other']);
    try {
      const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      await ctx.route('**/api/v1/system/health*', async (route) => {
        const r = await route.fetch();
        const body = await r.json();
        if (body.db) Object.assign(body.db, { cache_limit_from: 'unknown', cache_limit_bytes: 256 * 1024 ** 2 });
        await route.fulfill({ response: r, json: body });
      });
      const got = await serverHealth(ctx, server.origin);
      assert.match(got.text, /Its limit is a fixed [\d.,]+ MB, as the server can’t read how much memory is free\./, `${pack}: unknown limit: ${got.text.slice(0, 1600)}`);
      assert.ok(got.text.includes('Server memory') && got.text.includes('Memory figures') && got.text.includes('Not available on this build'), `${pack}: ${got.text.slice(0, 1600)}`);
      for (const r of ['Held from the system', 'In RAM', 'Given back']) assert.ok(!got.text.includes(r), `${pack}: no ${r}`);
      assert.ok(got.text.includes('Day cache'), `${pack}: the rest is there`);
      assert.ok(!/\bnull\b|undefined|NaN/.test(got.text), `${pack}: no invented figure`);
      assert.deepEqual(got.errors, []);
      await ctx.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });
}
