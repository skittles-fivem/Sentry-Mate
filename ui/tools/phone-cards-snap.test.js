// The rows of a table on a phone are cards (app.css): the whole-pixel snap (core/snap.js) gives each card a whole height
// and leaves its cells alone, as they stand in no line to be centred in. Drives, Charges and Battery in Chromium's phone
// emulation (three device pixels to the CSS pixel) on the dev API server; on a computer the rows are lines of cells.
// The heat maps of Charges (data-snap-cells): on a phone the snap writes nothing on their cells, whose rows are whole
// pixels high by the style sheet; on a computer their columns are whole pixels.
// Run: node --test ui/tools/phone-cards-snap.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

function devServer() {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'), '--port', '0', '--freeze-clock'],
      { cwd: path.dirname(UI_DIR), stdio: ['ignore', 'pipe', 'pipe'] });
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

const CARDS = '.tbl:not(.tbl--keep) > tbody > tr:not(.tbl-empty, .tbl-skel)';

test('a table’s cards on a phone are whole pixels high, their cells as the style sheet has them', { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
  const server = await devServer();
  const browser = await playwright.chromium.launch();
  try {
    for (const [id, display, options] of [
      ...['drives', 'charges', 'battery'].map((x) => [x, 'grid', { viewport: { width: 390, height: 844 }, deviceScaleFactor: 3, isMobile: true, hasTouch: true }]),
      ['drives', 'table-row', { viewport: { width: 1440, height: 900 } }],
    ]) {
      const context = await browser.newContext({ ...options, serviceWorkers: 'block' });
      const page = await context.newPage();
      const errors = [];
      page.on('pageerror', (e) => errors.push(e.message));
      await page.goto(`${server.origin}/cars/c1/${id}`);
      await page.waitForFunction((want) => document.documentElement.dataset.ready === want, id, { timeout: 30000 });
      await page.waitForSelector(CARDS, { state: 'attached', timeout: 15000 });
      const look = () => page.evaluate((sel) => {
        const rows = [...document.querySelectorAll(sel)].filter((r) => r.getBoundingClientRect().height > 0);
        return {
          rows: rows.length,
          displays: [...new Set(rows.map((r) => getComputedStyle(r).display))],
          uneven: rows.map((r) => r.getBoundingClientRect().height).filter((h) => Math.abs(h - Math.round(h)) > 0.02),
          moved: rows.flatMap((r) => [...r.cells]).filter((c) => c.style.paddingTop || c.style.paddingBottom).length,
        };
      }, CARDS);
      // (the snap runs as the page is shown, and again when late parts and the fonts are in)
      let got = await look();
      for (const until = Date.now() + 5000; got.uneven.length && Date.now() < until; got = await look()) await page.waitForTimeout(100);
      const where = `${id} at ${options.viewport.width} px`;
      assert.ok(got.rows > 3, `${where}: ${got.rows} rows`);
      assert.deepEqual(got.displays, [display], where);
      assert.deepEqual(got.uneven, [], `${where}: whole heights`);
      if (display === 'grid') assert.equal(got.moved, 0, `${where}: no cell of a card is moved`);
      assert.deepEqual(errors, []);
      await context.close();
    }
  } finally {
    await browser.close();
    await server.stop();
  }
});

test('a phone’s heat map cells are left as the style sheet has them, a computer’s have whole columns', { skip: !playwright && 'Playwright is not installed', timeout: 120000 }, async () => {
  const server = await devServer();
  const browser = await playwright.chromium.launch();
  try {
    for (const [name, options] of [
      ['a phone', { viewport: { width: 390, height: 844 }, deviceScaleFactor: 3, isMobile: true, hasTouch: true }],
      ['a computer', { viewport: { width: 1440, height: 900 } }],
    ]) {
      const context = await browser.newContext({ ...options, serviceWorkers: 'block' });
      const page = await context.newPage();
      const errors = [];
      page.on('pageerror', (e) => errors.push(e.message));
      await page.goto(`${server.origin}/cars/c1/charges`);
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'charges', null, { timeout: 30000 });
      await page.waitForSelector('.weekmap-cell', { state: 'attached', timeout: 15000 });
      const look = () => page.evaluate(() => {
        const r = devicePixelRatio, whole = (v) => Math.abs(v * r - Math.round(v * r)) <= 0.05;
        const inside = [...document.querySelectorAll('.socmap > :not(.socmap-hl), .weekmap > *')];
        const cells = [...document.querySelectorAll('.socmap-cell, .weekmap-cell')].map((e) => e.getBoundingClientRect());
        return {
          cells: cells.length,
          // (each cell has a variable of its own, --a: what the snap writes is a size or a place)
          written: inside.filter((e) => ['min-width', 'min-height', 'translate', 'padding-right'].some((p) => e.style.getPropertyValue(p))).length,
          uneven: [...document.querySelectorAll('.socmap, .weekmap')].map((e) => e.getBoundingClientRect().height).concat(cells.map((b) => b.height)).filter((v) => !whole(v)),
          columns: cells.map((b) => b.width).filter((v) => !whole(v)).length,
        };
      });
      const done = (x) => !x.uneven.length && (name === 'a phone' || !x.columns);
      let got = await look();
      for (const until = Date.now() + 5000; !done(got) && Date.now() < until; got = await look()) await page.waitForTimeout(100);
      assert.ok(got.cells >= 7 * 24 + 10, `${name}: ${got.cells} cells`);
      assert.deepEqual(got.uneven, [], `${name}: whole heights`);
      if (name === 'a phone') assert.equal(got.written, 0, `${name}: nothing is written on a cell`);
      else assert.equal(got.columns, 0, `${name}: whole columns`);
      // the other side of the same maps is drawn in the same grids: a change in one is found and snapped alike
      await page.evaluate(() => [...document.querySelectorAll('.seg-btn')].find((b) => b.textContent === 'Where they end').click());
      await page.waitForSelector('.weekmap-cell.is-end', { state: 'attached', timeout: 15000 });
      got = await look();
      for (const until = Date.now() + 5000; !done(got) && Date.now() < until; got = await look()) await page.waitForTimeout(100);
      assert.ok(done(got), `${name}, after a press: ${JSON.stringify(got)}`);
      if (name === 'a phone') assert.equal(got.written, 0, `${name}: nor after a press`);
      assert.deepEqual(errors, []);
      await context.close();
    }
  } finally {
    await browser.close();
    await server.stop();
  }
});
