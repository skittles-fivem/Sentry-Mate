// Long lists that start with their first rows (core/table.js firstRows), in Chromium on the dev server with made-up rows:
// - Travel's places and cities draw 15 rows, on a phone and a computer, and scrolling to the foot draws no more; "Show
//   all" does; the count, the order, the search and the CSV are of every row; a list a little longer is drawn whole;
// - a list left open is open again, at the same place, on Back, and stays open when the page is built again live;
// - print and Ctrl+F get every row;
// - Settings: Integrations: every value, the groups and the entities the same, also when they are made again by a save;
// - Logbook: an address stands whole in two lines under its place's name, in rows of one height;
// - a date or a time in a table never loses its last letter to a column set on whole pixels.
// Run: node --test ui/tools/first-rows.test.js. Skipped when Playwright is not installed.
'use strict';

const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const RUN = { skip: !playwright && 'Playwright is not installed', timeout: 120000 };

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

const DESKTOP = { viewport: { width: 1440, height: 900 } };
const PHONE = { viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true };
const SIZES = [['a phone', PHONE], ['a computer', DESKTOP]];

/** A page of its own; body(page) runs on it, and no script error may happen meanwhile. */
async function withPage(view, body) {
  const context = await browser.newContext({ ...view, locale: 'en-US', timezoneId: 'America/Los_Angeles', acceptDownloads: true, serviceWorkers: 'block' });
  await context.route(/^https?:\/\/(?!127\.0\.0\.1)/, (r) => r.abort()); // nothing leaves the machine
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  try {
    await body(page);
    assert.deepEqual(errors, []);
  } finally { await page.unrouteAll({ behavior: 'ignoreErrors' }); await context.close(); }
}
const ready = (page, id) => page.waitForFunction((x) => document.documentElement.dataset.ready === x, id, { timeout: 30000 });
const open = async (page, address, id, origin = server.origin) => { await page.goto(origin + address); await ready(page, id); };
/** The JSON answers of one path, each changed by change(body). */
const edited = (page, pathname, change) => page.route((u) => u.pathname === pathname, async (route) => {
  const { 'if-none-match': _, ...headers } = route.request().headers();
  const res = await route.fetch({ headers }), body = await res.json();
  await route.fulfill({ response: res, json: change(body) ?? body });
});
/** `n` made-up places (or cities) in Travel's lists, the first with the most stops. */
const many = (page, kind, n) => edited(page, `/api/v1/visits/${kind}`, (d) => {
  const base = d.items[0];
  d.items = Array.from({ length: n }, (_, i) => ({ ...base, key: i ? `made-${i}` : base.key, label: `Sampletown ${i + 1}`, visits: 1000 - i, days: 1000 - i, ...(kind === 'places' ? { place: null } : { locality: `Sampletown ${i + 1}` }) }));
  d.next = null;
  if ('total' in d) d.total = n;
});
const rows = (page, list) => page.locator(`${list} tbody tr`).count();
const firstName = (page, list) => page.locator(`${list} tbody tr td:first-child`).first().innerText();

for (const [size, view] of SIZES) {
  test(`Travel on ${size}: the lists draw 15 rows until "Show all" is pressed`, RUN, () => withPage(view, async (page) => {
    await many(page, 'places', 60);
    await many(page, 'cities', 40);
    await open(page, '/travel?preset=30d', 'travel');
    for (const [list, n] of [['.tv-places', 60], ['.tv-cities', 40]]) {
      const all = page.locator(`${list} .tbl-foot button`);
      assert.equal(await rows(page, list), 15);
      assert.equal(await all.innerText(), `Show all ${n}`);
      assert.equal(await page.locator(`${list} .tbl-count`).innerText(), `${n} rows`);
      assert.match(await page.locator(`${list} .tbl-foot`).innerText(), new RegExp(`Showing 15 of ${n}`));
      await all.scrollIntoViewIfNeeded();
      await page.waitForTimeout(500);
      assert.equal(await rows(page, list), 15, 'the foot in view draws nothing');
      // the order is of every row
      await page.locator(`${list} .tbl-sort-pick`).selectOption('visits:asc');
      assert.match(await firstName(page, list), new RegExp(`Sampletown ${n}\\b`));
      assert.equal(await rows(page, list), 15);
      const [dl] = await Promise.all([page.waitForEvent('download', { timeout: 15000 }), page.locator(`${list} .csv-btn`).click()]);
      const lines = fs.readFileSync(await dl.path(), 'utf8').split('\r\n').filter(Boolean);
      assert.equal(lines.length, n + 1, 'the CSV has every row');
      await all.click();
      assert.equal(await rows(page, list), n);
      assert.equal(await page.locator(`${list} .tbl-foot`).isVisible(), false);
    }
  }));
}

test('Travel: a city past the first rows is found, and a list a little longer is drawn whole', RUN, () => withPage(DESKTOP, async (page) => {
  await many(page, 'places', 20);
  await many(page, 'cities', 40);
  await open(page, '/travel?preset=30d', 'travel');
  assert.equal(await rows(page, '.tv-places'), 20);
  assert.equal(await page.locator('.tv-places .tbl-foot').isVisible(), false);
  await page.locator('.tv-cities .tv-find').fill('sampletown 38');
  await page.waitForFunction(() => document.querySelectorAll('.tv-cities tbody tr').length === 1, null, { timeout: 5000 });
  assert.match(await firstName(page, '.tv-cities'), /Sampletown 38/);
  await page.locator('.tv-cities .tv-find').fill('');
  await page.waitForFunction(() => document.querySelectorAll('.tv-cities tbody tr').length === 15, null, { timeout: 5000 });
}));

for (const [size, view] of SIZES) {
  test(`Travel on ${size}: Back finds a list left open as it was, at the same place`, RUN, () => withPage(view, async (page) => {
    await many(page, 'places', 60);
    await open(page, '/travel?preset=30d', 'travel');
    await page.locator('.tv-places [data-show-all]').click();
    await page.locator('.tv-places tbody tr').nth(50).scrollIntoViewIfNeeded();
    await page.waitForTimeout(500);
    const at = await page.evaluate(() => scrollY);
    await page.evaluate(() => { const a = document.createElement('a'); a.href = '/help'; document.querySelector('main').append(a); a.click(); });
    await ready(page, 'help');
    await page.goBack();
    await ready(page, 'travel');
    assert.equal(await rows(page, '.tv-places'), 60);
    await page.waitForFunction((y) => Math.abs(scrollY - y) <= 40, at, { timeout: 10000 });
    // opened by a link it starts with its first rows
    await page.evaluate(() => { const a = document.createElement('a'); a.href = '/help'; document.querySelector('main').append(a); a.click(); });
    await ready(page, 'help');
    await page.evaluate(() => { const a = document.createElement('a'); a.href = '/travel?preset=30d'; document.querySelector('main').append(a); a.click(); });
    await ready(page, 'travel');
    assert.equal(await rows(page, '.tv-places'), 15);
  }));
}

test('Travel: the place in the page is kept, and found again on Back, while its routes still load', RUN, () => withPage(DESKTOP, async (page) => {
  await many(page, 'places', 60);
  // (the map waits for the routes, and the page's own code for the map: neither ends within this test)
  await page.route((u) => u.pathname === '/api/v1/tracks', async (r) => { await new Promise((go) => { setTimeout(go, 20000); }); await r.abort().catch(() => {}); });
  await open(page, '/travel?preset=30d', 'travel');
  await page.locator('.tv-places [data-show-all]').click();
  await page.locator('.tv-places tbody tr').nth(50).scrollIntoViewIfNeeded();
  await page.waitForTimeout(300);
  const at = await page.evaluate(() => scrollY);
  assert.ok(at > 1000, `scrolled down (${at})`);
  await page.evaluate(() => { const a = document.createElement('a'); a.href = '/help'; document.querySelector('main').append(a); a.click(); });
  await ready(page, 'help');
  assert.equal(await page.evaluate(() => scrollY), 0, 'another page opens at its top');
  await page.goBack();
  await ready(page, 'travel');
  await page.waitForFunction((y) => Math.abs(scrollY - y) <= 40, at, { timeout: 4000 });
}));

test('Travel: a field the reader is in keeps the focus when the routes come in at last', RUN, () => withPage(DESKTOP, async (page) => {
  let go;
  const held = new Promise((r) => { go = r; });
  await page.route((u) => u.pathname === '/api/v1/tracks', async (r) => { await held; await r.abort().catch(() => {}); });
  await open(page, '/help', 'help');
  await page.evaluate(() => { const a = document.createElement('a'); a.href = '/travel?preset=30d'; document.querySelector('main').append(a); a.click(); });
  await ready(page, 'travel');
  const field = page.locator('.field--search input').first();
  await field.click();
  await page.keyboard.type('Sam');
  go();
  await page.locator('main', { hasText: 'The route could not be loaded' }).waitFor({ timeout: 15000 });
  await page.waitForTimeout(11000); // (the page waits 10 s at most for its map)
  assert.equal(await field.evaluate((e) => e === document.activeElement), true);
}));

test('Travel: a list opened stays open when new rows build the page again', RUN, async () => {
  const live = await devServer(['--rows-every-s', '2']);
  try {
    await withPage(DESKTOP, async (page) => {
      await many(page, 'places', 60);
      await open(page, '/travel?preset=30d', 'travel', live.origin);
      // (#view: the page being built stands beside it, with lists of its own)
      await page.locator('#view .tv-places [data-show-all]').click();
      await page.evaluate(() => { window.__old = document.querySelector('#view .tv-places'); });
      await page.waitForFunction(() => !window.__old.isConnected, null, { timeout: 60000 });
      assert.equal(await rows(page, '#view .tv-places'), 60);
      assert.ok(await rows(page, '#view .tv-cities') <= 20, 'the other list stays as it was');
    });
  } finally { await live.stop(); }
});

test('Travel on a phone: "Show all" pressed at the top of the screen leaves the reader at the first rows that come', RUN, () => withPage(PHONE, async (page) => {
  await many(page, 'cities', 40);
  await open(page, '/travel?preset=30d', 'travel');
  // (the foot under the top bar, the next list right below it)
  await page.evaluate(() => { const f = document.querySelector('.tv-cities .tbl-foot'); window.scrollBy(0, f.getBoundingClientRect().bottom - 70); });
  await page.waitForTimeout(500);
  const was = await page.evaluate(() => { const y = scrollY; document.querySelector('.tv-cities [data-show-all]').click(); return y; });
  await page.waitForTimeout(500);
  assert.equal(await rows(page, '.tv-cities'), 40);
  const now = await page.evaluate(() => scrollY);
  assert.ok(Math.abs(now - was) <= 80, `moved ${now - was} px`);
}));

test('Print and Ctrl+F get every row of a list that shows its first ones', RUN, () => withPage(DESKTOP, async (page) => {
  await many(page, 'places', 60);
  await open(page, '/travel?preset=30d', 'travel');
  await page.evaluate(() => window.dispatchEvent(new Event('beforeprint')));
  assert.equal(await rows(page, '.tv-places'), 60);
  await page.evaluate(() => window.dispatchEvent(new Event('afterprint')));
  assert.equal(await rows(page, '.tv-places'), 15);
  await page.evaluate(() => window.dispatchEvent(new KeyboardEvent('keydown', { key: 'f', ctrlKey: true })));
  assert.equal(await rows(page, '.tv-places'), 60);
}));

test('Settings: Integrations: the long lists show their first rows, and one opened stays open when it is made again', RUN, () => withPage(PHONE, async (page) => {
  await open(page, '/settings/integrations?conn=mqtt&car=c1', 'settings-integrations');
  await page.locator('.cd-published > summary').click();
  const lists = page.locator('#si-values .tbl-panel, #si-entities .tbl-panel');
  await lists.nth(2).waitFor({ timeout: 15000 });
  assert.equal(await lists.count(), 3);
  for (let i = 0; i < 3; i++) {
    const list = lists.nth(i), all = Number(/^(\d+)/.exec(await list.locator('.tbl-count').innerText())[1]);
    assert.ok(all > 20, `${all} rows`);
    assert.equal(await list.locator('tbody tr').count(), 15);
    await list.locator('[data-show-all]').click();
    assert.equal(await list.locator('tbody tr').count(), all);
  }
  await page.evaluate(() => { window.__old = document.querySelector('#si-values .tbl-panel'); document.querySelector('#si-ha-on').click(); });
  await page.waitForFunction(() => !window.__old.isConnected && document.querySelectorAll('#si-values .tbl-panel tbody tr').length > 20, null, { timeout: 15000 });
}));

for (const [size, view, address] of [['a phone', PHONE, '1234 Example Street, Sampletown, CA 90000'], ['a computer', DESKTOP, '12 Example Street, Sampletown']]) {
  test(`Logbook on ${size}: an address is whole in its two lines, in rows of one height`, RUN, () => withPage(view, async (page) => {
    await edited(page, '/api/v1/cars/c1/logbook', (d) => d.items?.forEach((r) => Object.assign(r, { start_place: 'Sample garage', start_place_id: 'p1', start_address: address })));
    await open(page, '/cars/c1/logbook?preset=all', 'logbook');
    await page.locator('.lb-where .sub .two-lines').first().waitFor({ timeout: 15000 });
    await page.waitForTimeout(300); // (set on whole pixels)
    const got = await page.evaluate(() => {
      const box = document.querySelector('.lb-table .vl-box'), subs = [...box.querySelectorAll('td:nth-child(4) .sub .two-lines')];
      return {
        cut: subs.filter((e) => e.scrollHeight > e.clientHeight + 2 || e.scrollWidth > e.clientWidth + 1).length, n: subs.length, words: subs[0].textContent,
        heights: [...new Set([...box.querySelectorAll('tr[data-vl-row]:not(.tbl-skel)')].map((r) => Math.round(r.getBoundingClientRect().height)))],
        view: box.clientHeight - box.querySelector('thead').offsetHeight,
      };
    });
    assert.ok(got.n > 5 && got.words === address);
    assert.equal(got.cut, 0, JSON.stringify(got));
    assert.equal(got.heights.length, 1, JSON.stringify(got));
    if (view === DESKTOP) assert.ok(Math.abs(got.view - 7 * got.heights[0]) <= 2, `seven whole rows: ${JSON.stringify(got)}`);
    // a row far down stands where its number says
    const off = await page.evaluate(async (h) => {
      const box = document.querySelector('.lb-table .vl-box');
      box.scrollTop = 40 * h;
      for (let i = 0; i < 100 && !box.querySelector('tr[data-vl-row="40"]:not(.tbl-skel)'); i++) await new Promise((r) => setTimeout(r, 50));
      return box.querySelector('tr[data-vl-row="40"]').getBoundingClientRect().top - box.querySelector('thead th').getBoundingClientRect().bottom;
    }, got.heights[0]);
    assert.ok(Math.abs(off) <= 2, `${off} px off`);
    // and it stays there (scroll anchoring once ran the list to its end on a phone)
    await page.waitForTimeout(500);
    const at = await page.evaluate(() => document.querySelector('.lb-table .vl-box').scrollTop);
    assert.ok(Math.abs(at - 40 * got.heights[0]) <= 2, `scrolled on by itself to ${at}`);
  }));
}

test('Trip, Charges and Logbook on a computer: no date or time loses its last letter to the column\'s rounding', RUN, async () => {
  for (const width of [1366, 1440, 1537]) {
    await withPage({ viewport: { width, height: 900 }, deviceScaleFactor: 1.25 }, async (page) => {
      for (const id of ['trip', 'charges', 'logbook']) {
        await open(page, `/cars/c1/${id}?preset=30d`, id);
        await page.locator('#view td .main').first().waitFor({ timeout: 15000 });
        await page.waitForTimeout(400); // (set on whole pixels)
        const cut = await page.evaluate(() => [...document.querySelectorAll('#view td :is(.main, .sub)')].filter((e) => {
          const s = getComputedStyle(e);
          if (!e.offsetParent || s.overflowX === 'visible' || s.whiteSpace !== 'nowrap') return false;
          const words = document.createRange(); words.selectNodeContents(e);
          const over = words.getBoundingClientRect().width - (e.getBoundingClientRect().width - parseFloat(s.paddingLeft) - parseFloat(s.paddingRight));
          return over > 0.02 && over < 4; // (a long name is cut by more, and on purpose)
        }).map((e) => e.textContent));
        assert.deepEqual(cut, [], `${id} at ${width} px`);
      }
    });
  }
});
