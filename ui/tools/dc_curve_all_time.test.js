// Charges: the fast-charging curve shows every DC session of the car (all time) by default, whatever the period,
// and its toggle switches to the period's sessions alone and back; its dots open nothing; with a places filter and no
// DC session there it says so; for several cars the car picker's counts and first car follow the curve's span.
// Browser test in Chromium on the dev server with made-up data.
// Run: node --test ui/tools/dc_curve_all_time.test.js. Skipped when Playwright is not installed.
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

const ready = (page, id) => page.waitForFunction((x) => document.documentElement.dataset.ready === x, id, { timeout: 30000 });
const DAY = 86400000;
// the dev server's frozen "now" (ui/devserver/tests/helpers.py NOW, 2026-11-16T17:30:00Z)
const NOW = 1794850200000;

test('Charges: the fast-charging curve is all time by default and its toggle shows the period alone', { skip: SKIP, timeout: 120000 }, async () => {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: 'en-US', timezoneId: 'UTC' });
  const page = await context.newPage();
  try {
    // a car with DC sessions, none of them in the last 7 days (the made-up data's frozen clock)
    const all = await (await page.request.get(`${server.origin}/api/v1/cars/c2/charging-stats/dc-curve`)).json();
    assert.ok(all.total > 0 && all.sessions.length === Math.min(all.total, 200), JSON.stringify({ total: all.total, n: all.sessions.length }));
    assert.equal(all.since_ms, all.sessions[0].start_ms);
    const newest = Math.max(...all.sessions.map((s) => s.start_ms));
    assert.ok(newest < NOW - 7 * DAY, 'the made-up car fast-charged in the last 7 days; pick another');

    await page.goto(`${server.origin}/cars/c2/charges?preset=7d`);
    await ready(page, 'charges');
    const panel = page.locator('section.curve-panel');
    await panel.scrollIntoViewIfNeeded();
    const allBtn = panel.locator('.curve-span button', { hasText: 'All sessions' });
    const periodBtn = panel.locator('.curve-span button', { hasText: 'This period' });
    // all time: every session, with how many and since when, and a chart
    assert.equal(await allBtn.getAttribute('aria-pressed'), 'true');
    await panel.locator('.curve-chart canvas').first().waitFor({ timeout: 15000 });
    const title = await panel.locator('.chart-title').innerText();
    assert.match(title, /all time/);
    assert.match(title, new RegExp(`${all.total} DC sessions? since`), title);
    assert.match(await panel.locator('.chart-read').innerText(), /\(0 in the period\)/);
    assert.equal(await panel.locator('.map-fallback').count(), 0, 'no "did not fast-charge" while all time');

    // this period: the last 7 days have no DC session
    await periodBtn.click();
    await panel.locator('.map-fallback', { hasText: 'did not fast-charge in this period' }).waitFor({ timeout: 15000 });
    assert.equal(await periodBtn.getAttribute('aria-pressed'), 'true');
    assert.match(page.url(), /curve_span=period/);
    assert.match(await panel.locator('.chart-title').innerText(), /last 7 days/i);

    // and back: the address no longer names it, and the chart is there again
    await panel.locator('.curve-span button', { hasText: 'All sessions' }).click();
    await panel.locator('.curve-chart canvas').first().waitFor({ timeout: 15000 });
    assert.doesNotMatch(page.url(), /curve_span=/);
    assert.equal(await panel.locator('.map-fallback').count(), 0);

    // a link with the period's span opens on it
    await page.goto(`${server.origin}/cars/c2/charges?preset=7d&curve_span=period`);
    await ready(page, 'charges');
    await page.locator('section.curve-panel .map-fallback', { hasText: 'did not fast-charge in this period' }).waitFor({ timeout: 15000 });

    // the curves are only to look at: pointing at the chart opens nothing, and clicking it stays on the page
    await page.goto(`${server.origin}/cars/c2/charges?preset=7d`);
    await ready(page, 'charges');
    const over = page.locator('section.curve-panel .curve-chart .u-over');
    await over.waitFor({ timeout: 15000 });
    await over.scrollIntoViewIfNeeded();
    const box = await over.boundingBox();
    for (const fx of [0.3, 0.5, 0.7]) await page.mouse.click(box.x + box.width * fx, box.y + box.height * 0.5);
    await page.waitForTimeout(300);
    assert.match(new URL(page.url()).pathname, /^\/cars\/c2\/charges$/);
    assert.doesNotMatch(await page.locator('section.curve-panel .note').last().innerText(), /open the charge/);
  } finally { await context.close(); }
});

test('Charges: with a places filter and no DC session there, the curve says so instead of "never fast-charged"', { skip: SKIP, timeout: 120000 }, async () => {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: 'en-US', timezoneId: 'UTC' });
  const page = await context.newPage();
  try {
    const get = async (p) => (await page.request.get(`${server.origin}${p}`)).json();
    // a place of c2's charges with no DC session there (home), while c2 has DC sessions elsewhere
    const places = (await get('/api/v1/charging-stats/places?cars=c2&limit=50')).items.filter((x) => x.place);
    let home = null;
    for (const p of places) {
      if (!(await get(`/api/v1/cars/c2/charging-stats/dc-curve?places=${encodeURIComponent(p.place)}`)).total) { home = p.place; break; }
    }
    assert.ok(home, 'every place of c2 has a DC session; pick another car');
    assert.ok((await get('/api/v1/cars/c2/charging-stats/dc-curve')).total > 0);

    await page.goto(`${server.origin}/cars/c2/charges?preset=30d&places=${encodeURIComponent(home)}`);
    await ready(page, 'charges');
    const panel = page.locator('section.curve-panel');
    await panel.scrollIntoViewIfNeeded();
    await panel.locator('.map-fallback', { hasText: 'at the chosen places' }).waitFor({ timeout: 15000 });
    const fallback = await panel.locator('.map-fallback').innerText();
    assert.match(fallback, /^No DC session of .+ at the chosen places\.$/, fallback);
    assert.doesNotMatch(fallback, /no fast charge|recorded yet|did not fast-charge/);
    assert.match(await panel.locator('.chart-read').innerText(), /no DC session at the chosen places/);
    assert.match(await panel.locator('.chart-title').innerText(), /every DC session at the chosen places, all time/);

    // the period's span says the period too
    await panel.locator('.curve-span button', { hasText: 'This period' }).click();
    await panel.locator('.map-fallback', { hasText: 'at the chosen places in this period' }).waitFor({ timeout: 15000 });
  } finally { await context.close(); }
});

test('Charges for several cars: the curve\'s car picker counts and first car follow the curve\'s span', { skip: SKIP, timeout: 120000 }, async () => {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: 'en-US', timezoneId: 'UTC' });
  const page = await context.newPage();
  try {
    const get = async (p) => (await page.request.get(`${server.origin}${p}`)).json();
    // each car's DC sessions in a span; the first car is the one with the most (the picker's first of a tie)
    const counts = async (ids, q) => new Map(await Promise.all(ids.map(async (c) => [c, (await get(`/api/v1/cars/${c}/charges?kind=dc&limit=1${q}`)).totals.count])));
    const best = (ids, m) => ids.filter((c) => m.get(c) > 0).sort((a, b) => m.get(b) - m.get(a))[0] || ids[0];

    await page.goto(`${server.origin}/charges?cars=all&preset=7d`);
    await ready(page, 'charges');
    const panel = page.locator('section.curve-panel');
    await panel.scrollIntoViewIfNeeded();
    const sel = panel.locator('select[aria-label^="Car for the curve"]');
    await sel.waitFor({ timeout: 15000 });
    const options = async () => sel.locator('option').evaluateAll((os) => os.map((o) => [o.value, o.textContent, o.selected]));
    // all time: each car's DC sessions over its whole history, and the car with the most of them first
    let opts = await options();
    const ids = opts.map((o) => o[0]);
    assert.ok(ids.length > 1, 'the made-up fleet has one car');
    const allTime = await counts(ids, '');
    assert.ok([...allTime.values()].some((n) => n > 0), 'no made-up car ever fast-charged');
    for (const [id, text] of opts) assert.match(text, new RegExp(`\\(${allTime.get(id)} DC\\)$`), `${id}: ${text}`);
    assert.equal(opts.find((o) => o[2])[0], best(ids, allTime));
    await panel.locator('.curve-chart canvas').first().waitFor({ timeout: 15000 });

    // this period: the period's DC sessions (its edges as the curve asks for them)
    const asked = page.waitForRequest((r) => r.url().includes('/charging-stats/dc-curve') && new URL(r.url()).searchParams.has('from_ms'),{ timeout: 15000 });
    await panel.locator('.curve-span button', { hasText: 'This period' }).click();
    const u = new URL((await asked).url());
    await page.waitForFunction(() => /in the period/.test(document.querySelector('section.curve-panel select')?.getAttribute('aria-label') || ''), null, { timeout: 15000 });
    const week = await counts(ids, `&from_ms=${u.searchParams.get('from_ms')}${u.searchParams.get('to_ms') ? `&to_ms=${u.searchParams.get('to_ms')}` : ''}`);
    opts = await options();
    for (const [id, text] of opts) assert.match(text, new RegExp(`\\(${week.get(id)} DC\\)$`), `${id}: ${text}`);
    assert.equal(opts.find((o) => o[2])[0], best(ids, week));
  } finally { await context.close(); }
});

test('Charges for several cars: the curve\'s all-time car picker counts follow places picked in the Places picker', { skip: SKIP, timeout: 120000 }, async () => {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: 'en-US', timezoneId: 'UTC' });
  const page = await context.newPage();
  try {
    const get = async (p) => (await page.request.get(`${server.origin}${p}`)).json();
    const counts = async (ids, q) => new Map(await Promise.all(ids.map(async (c) => [c, (await get(`/api/v1/cars/${c}/charges?kind=dc&limit=1${q}`)).totals.count])));
    const best = (ids, m) => ids.filter((c) => m.get(c) > 0).sort((a, b) => m.get(b) - m.get(a))[0] || ids[0];

    await page.goto(`${server.origin}/charges?cars=all&preset=7d`);
    await ready(page, 'charges');
    const panel = page.locator('section.curve-panel');
    await panel.scrollIntoViewIfNeeded();
    const sel = panel.locator('select[aria-label^="Car for the curve"]');
    await sel.waitFor({ timeout: 15000 });
    const options = async () => sel.locator('option').evaluateAll((os) => os.map((o) => [o.value, o.textContent, o.selected]));
    const ids = (await options()).map((o) => o[0]);
    assert.ok(ids.length > 1, 'the made-up fleet has one car');
    const allTime = await counts(ids, '');
    for (const [id, text] of await options()) assert.match(text, new RegExp(`\\(${allTime.get(id)} DC\\)$`), `${id}: ${text}`);

    // a saved place (its name its own) at which some car's all-time DC sessions are not all of its DC sessions
    const places = (await get('/api/v1/places?sort=visits&limit=200')).items;
    let place = null, there = null;
    for (const p of places.filter((x, _, a) => a.filter((y) => y.name === x.name).length === 1)) {
      const m = await counts(ids, `&places=${encodeURIComponent(p.id)}`);
      if (ids.some((c) => m.get(c) !== allTime.get(c))) { place = p; there = m; break; }
    }
    assert.ok(place, 'every saved place holds every DC session of the made-up cars; pick another way');

    // picked in the Places picker (the page is not loaded again): the counts and the first car are the place's
    await page.locator('button.pick-btn[title="Charges at saved places only"]').click();
    const pop = page.locator('.pick-pop[aria-label="Places"]');
    await pop.locator('label.check').filter({ has: page.locator(`span:text-is(${JSON.stringify(place.name)})`) }).locator('input').check();
    await pop.locator('button', { hasText: 'Done' }).click();
    const want = ids.map((id) => [id, `(${there.get(id)} DC)`]);
    try {
      await page.waitForFunction((w) => {
        const os = [...document.querySelectorAll('section.curve-panel select[aria-label^="Car for the curve"] option')];
        return w.every(([id, end]) => os.find((o) => o.value === id)?.textContent.endsWith(end));
      }, want, { timeout: 15000 });
    } catch { /* said below */ }
    const opts = await options();
    for (const [id, text] of opts) assert.match(text, new RegExp(`\\(${there.get(id)} DC\\)$`), `${id} at ${place.name}: ${text}`);
    assert.equal(opts.find((o) => o[2])[0], best(ids, there));
  } finally { await context.close(); }
});
