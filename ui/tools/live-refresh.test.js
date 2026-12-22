// The router's live refresh (core/router.js, ctx.refresh()) in Chromium on the dev API server, with a page of the test's
// own in place of Help's module, so each step comes when the test says so:
//   - the page on screen stays while the new one waits for its reads, however long (the 12 s cap is 20 ms here), and goes
//     when the new one is ready;
//   - a new one that fails leaves it there as well and is tried again, 2 s and 4 s later and at once when the live stream
//     opens; one that is not there any more (404) shows that;
//   - a page whose first load failed is built over its error by a refresh, as the stream opens, or by the clock when the
//     server was busy; a second failure leaves the error as it is;
//   - an address that says the same page in other words leaves it ready;
//   - after the swap ctx.view is the view on screen, and a later ctx.fail() shows there;
//   - a page that never says ready still comes; a second refresh and leaving the page in mid-refresh leave no box behind;
//   - a refresh asked for while the new page loads, or before it is on screen, never throws that page away: it is shown first,
//     stays as long as it took to come, and the typed text goes along to the last one;
//   - after a server update a live refresh does not reload the tab and keeps the typed text; the next page loads in full.
// Run: node --test ui/tools/live-refresh.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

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

// The page: the n-th mount draws "page n" as the n-th of window.__how says. 'ready': at once. 'slow': an almost empty
// root first, the rest once its read is in (mount returns before that, as Statistics and a drive do). 'silent': drawn at
// once, never ready. 'asks': ready at once, and asks for the next refresh right then, before it is on screen.
const PAGE = `
export function mount(ctx) {
  const n = window.__ctx.push(ctx), how = window.__how[n - 1] || 'ready';
  window.__at.push(performance.now());
  const root = document.createElement('div');
  const draw = () => {
    const p = document.createElement('p'), i = document.createElement('input');
    p.textContent = 'page ' + n;
    i.name = 'typed';
    root.append(p, i);
  };
  ctx.view.replaceChildren(root);
  if (how === 'slow') { ctx.api.get('test/slow').then(() => { draw(); ctx.ready(); }, (e) => ctx.fail(e)); return; }
  draw();
  if (how !== 'silent') ctx.ready();
  if (how === 'asks') ctx.refresh();
}
`;

test('a live refresh swaps in a finished page only, into the view the page goes on drawing in', { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async (t) => {
  const server = await devServer();
  const browser = await playwright.chromium.launch();
  try {
    // the live stream is open (asked again and again: a promise given to waitForFunction may count as true at once)
    const streamOpen = async (page) => {
      const isOpen = () => page.evaluate(async () => (await import('/shared/api.js')).eventsState().state === 'open');
      for (let i = 0; i < 200; i++) { if (await isOpen()) return; await page.waitForTimeout(100); }
      assert.fail('the live stream did not open in 20 s');
    };
    const shown = (page, text) => page.waitForFunction((x) => document.querySelector('main p')?.textContent === x, text, { timeout: 20000 });
    const refresh = (page) => page.evaluate(() => window.__ctx.at(-1).refresh());
    const viewIsShown = (page) => page.evaluate(() => window.__ctx.at(-1).view === document.querySelector('main') && !document.querySelector('.view-stage'));
    // Help, as the test's page, drawn; held: the slow reads waiting for an answer
    const open = async (...how) => {
      const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, serviceWorkers: 'block' });
      const page = await context.newPage();
      const errors = [], held = [];
      page.on('pageerror', (e) => errors.push(String(e)));
      await page.addInitScript((x) => {
        window.__ctx = [];
        window.__at = []; // when each was mounted
        window.__how = x;
        const real = window.setTimeout.bind(window);
        window.setTimeout = (f, ms, ...a) => real(f, ms === 12000 ? 20 : ms, ...a);
      }, how);
      await page.route(/\/pages\/help\.js(\?|$)/, (route) => route.fulfill({ status: 200, contentType: 'text/javascript; charset=utf-8', body: PAGE }));
      await page.route('**/api/v1/test/slow', (route) => { held.push(route); });
      await page.goto(`${server.origin}/help`);
      if (how[0] === 'slow') return { context, page, errors, held }; // (a first load the test answers)
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'help', null, { timeout: 30000 });
      await shown(page, 'page 1');
      await page.evaluate(() => { window.__sameDocument = true; });
      return { context, page, errors, held };
    };
    // a live refresh whose read waits, well past the cap: page 1 is still there
    const refreshHeld = async (page) => {
      const asked = page.waitForRequest('**/api/v1/test/slow');
      await refresh(page);
      await asked;
      await page.evaluate(() => new Promise((r) => { setTimeout(r, 150); }));
      assert.equal(await page.evaluate(() => document.querySelector('main p')?.textContent), 'page 1', 'the page on screen stays until the new one is ready');
    };

    await t.test('slow reads: the old page stays, then the new one comes whole', async () => {
      const { context, page, errors, held } = await open('ready', 'slow');
      await refreshHeld(page);
      await held[0].fulfill({ json: {} });
      await shown(page, 'page 2');
      assert.equal(await viewIsShown(page), true, 'ctx.view is the view on screen');
      // what the page says later is on screen too
      await page.evaluate(() => window.__ctx.at(-1).fail(new Error('a later failure')));
      await page.waitForSelector('main [role=alert]', { timeout: 20000 });
      assert.deepEqual(errors, []);
      await context.close();
    });

    const fails = (route, status = 500) => route.fulfill({ status, json: { error: { code: 'made_up', message: 'made up' } } });
    // what is on screen: the page's own words, whether an error is, and what the page is ready as
    const now = (page) => page.evaluate(() => [document.querySelector('main p')?.textContent, !!document.querySelector('main [role=alert]'), document.documentElement.dataset.ready]);

    await t.test('reads that fail: the page on screen stays, and the new one is tried again', async () => {
      const { context, page, errors, held } = await open('ready', 'slow');
      await page.fill('main input[name=typed]', 'half written');
      await refreshHeld(page);
      await fails(held[0]);
      await page.waitForTimeout(500);
      assert.deepEqual(await now(page), ['page 1', false, 'help']);
      await shown(page, 'page 3');
      assert.equal(await viewIsShown(page), true);
      assert.equal(await page.inputValue('main input[name=typed]'), 'half written');
      assert.deepEqual(errors, []);
      await context.close();
    });

    await t.test('reads that say the thing is not there: the error is on screen', async () => {
      const { context, page, errors, held } = await open('ready', 'slow');
      await refreshHeld(page);
      await fails(held[0], 404);
      await page.waitForSelector('main [role=alert]', { timeout: 20000 });
      assert.equal(await viewIsShown(page), true);
      assert.equal(await page.evaluate(() => document.documentElement.dataset.ready), 'error:help');
      assert.deepEqual(errors, []);
      await context.close();
    });

    await t.test('a page that never says ready, a refresh over a refresh, and leaving in between', async () => {
      const silent = await open('ready', 'silent');
      await refresh(silent.page);
      await shown(silent.page, 'page 2');
      assert.equal(await viewIsShown(silent.page), true);
      assert.deepEqual(silent.errors, []);
      await silent.context.close();

      const { context, page, errors } = await open('ready', 'ready', 'ready', 'slow');
      await refresh(page);
      await page.waitForFunction(() => window.__ctx.length === 2);
      await refresh(page); // (page 2 may still be in its box)
      await shown(page, 'page 3');
      assert.equal(await viewIsShown(page), true);
      const asked = page.waitForRequest('**/api/v1/test/slow');
      await refresh(page);
      await asked;
      await page.evaluate(() => window.__ctx.at(-1).navigate('/settings/display'));
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-display', null, { timeout: 30000 });
      assert.equal(await page.evaluate(() => !document.querySelector('.view-stage') && !document.querySelector('main input[name=typed]')), true, 'nothing of the page left behind');
      assert.deepEqual(errors, []);
      await context.close();
    });

    // the n-th slow read, once it is held (given up after 20 s, so a page that never comes fails the test and ends it)
    const heldAt = async (page, held, n) => {
      const until = Date.now() + 20000;
      while (!held[n]) {
        assert.ok(Date.now() < until, `slow read ${n + 1} was never asked for`);
        await page.evaluate(() => new Promise((r) => { requestAnimationFrame(r); }));
      }
      return held[n];
    };
    const onScreen = (page) => page.evaluate(() => document.querySelector('main p')?.textContent);

    await t.test('a refresh that failed twice is tried again at once when the live stream opens', async () => {
      const { context, page, errors, held } = await open('ready', 'slow', 'slow');
      await refreshHeld(page);
      await fails(held[0]);
      await fails(await heldAt(page, held, 1));
      await page.waitForTimeout(300);
      assert.deepEqual(await now(page), ['page 1', false, 'help']);
      // (the next try by the clock is 4 s after the second failure)
      const from = await page.evaluate(async () => { const at = performance.now(); (await import('/shared/api.js')).reconnectEvents(); return at; });
      await shown(page, 'page 4');
      const waited = await page.evaluate((x) => window.__at[3] - x, from);
      assert.ok(waited < 3000, `tried again after ${waited} ms`);
      assert.equal(await viewIsShown(page), true);
      assert.deepEqual(errors, []);
      await context.close();
    });

    await t.test('a page whose first load failed comes when it hears of a change, or when the stream opens', async () => {
      const { context, page, errors, held } = await open('slow', 'slow');
      const first = await heldAt(page, held, 0);
      await streamOpen(page);
      await fails(first);
      await page.waitForSelector('main [role=alert]', { timeout: 20000 });
      await refresh(page);
      const second = await heldAt(page, held, 1);
      await fails(second);
      await page.waitForTimeout(300);
      assert.deepEqual(await now(page), [await onScreen(page), true, 'error:help'], 'a second failure leaves the error as it is');
      await shown(page, 'page 3');
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'help', null, { timeout: 20000 });
      assert.equal(await page.locator('main [role=alert]').count(), 0);
      assert.equal(await viewIsShown(page), true);
      assert.deepEqual(errors, []);
      await context.close();

      const other = await open('slow', 'ready');
      const its = await heldAt(other.page, other.held, 0);
      await streamOpen(other.page);
      await fails(its);
      await other.page.waitForSelector('main [role=alert]', { timeout: 20000 });
      await other.page.evaluate(async () => { (await import('/shared/api.js')).reconnectEvents(); });
      const said = await other.page.waitForFunction(() => document.documentElement.dataset.ready === 'help' && { error: !!document.querySelector('main [role=alert]') }, null, { timeout: 20000 });
      assert.deepEqual(await said.jsonValue(), { error: false }, 'not said to be ready while the error is still on screen');
      await shown(other.page, 'page 2');
      assert.deepEqual(other.errors, []);
      await other.context.close();

      // (nobody does anything: a busy server is asked again by itself)
      const busy = await open('slow', 'ready');
      await fails(await heldAt(busy.page, busy.held, 0), 429);
      await busy.page.waitForSelector('main [role=alert]', { timeout: 20000 });
      await shown(busy.page, 'page 2');
      await busy.page.waitForFunction(() => document.documentElement.dataset.ready === 'help', null, { timeout: 20000 });
      // the period of the tab, first in the address and then not: the same page, which stays ready
      for (const to of ['/help?preset=7d', '/help']) {
        await busy.page.evaluate((x) => { window.__ctx.at(-1).navigate(x); }, to);
        await busy.page.waitForFunction((x) => location.pathname + location.search === x && document.documentElement.dataset.ready === 'help', to, { timeout: 20000 });
      }
      assert.deepEqual(busy.errors, []);
      await busy.context.close();
    });

    await t.test('a refresh asked for while the new page loads: that page is shown first, and stays a while', async () => {
      const { context, page, errors, held } = await open('ready', 'slow', 'slow');
      await page.fill('main input[name=typed]', 'half written');
      await refreshHeld(page);
      await refresh(page); // (asked of page 2, which still loads)
      await page.evaluate(() => {
        const main = document.querySelector('main');
        new MutationObserver((_, mo) => {
          if (main.querySelector('p')?.textContent === 'page 2') { window.__swapped = performance.now(); mo.disconnect(); }
        }).observe(main, { childList: true });
      });
      await held[0].fulfill({ json: {} });
      const last = await heldAt(page, held, 1);
      assert.equal(await onScreen(page), 'page 2', 'the finished page is on screen before the next one is built');
      // (half: the two are taken a moment apart from the router's own)
      const { took, stayed } = await page.evaluate(() => ({ took: window.__swapped - window.__at[1], stayed: window.__at[2] - window.__swapped }));
      assert.ok(stayed >= took / 2, `page 2 came in ${took} ms and could be used for ${stayed} ms`);
      await last.fulfill({ json: {} });
      await shown(page, 'page 3');
      assert.equal(await viewIsShown(page), true);
      assert.equal(await page.inputValue('main input[name=typed]'), 'half written');
      assert.deepEqual(errors, []);
      await context.close();
    });

    await t.test('a refresh asked for when the new page is ready but not on screen yet: that page is shown first', async () => {
      const { context, page, errors, held } = await open('ready', 'asks', 'slow');
      await refresh(page);
      const last = await heldAt(page, held, 0);
      assert.equal(await onScreen(page), 'page 2');
      await last.fulfill({ json: {} });
      await shown(page, 'page 3');
      assert.equal(await viewIsShown(page), true);
      assert.deepEqual(errors, []);
      await context.close();
    });

    await t.test('a refresh asked for while the new page loads, and its reads fail: the page on screen stays until the next one', async () => {
      const { context, page, errors, held } = await open('ready', 'slow');
      await refreshHeld(page);
      await refresh(page);
      await fails(held[0]);
      await shown(page, 'page 3');
      assert.equal(await viewIsShown(page), true);
      assert.deepEqual(errors, []);
      await context.close();
    });

    await t.test('after a server update the refresh keeps the tab and the typed text; the next page loads in full', async () => {
      const { context, page, errors } = await open();
      await page.fill('main input[name=typed]', 'half written');
      const r = await page.request.post(`${server.origin}/__dev/new-build`);
      assert.equal(r.status(), 200);
      // (the very module the app uses: it has heard of the new build once this is true)
      await page.evaluate(async () => {
        const build = await import('/shared/build.js');
        await build.checkBuild();
        if (!build.buildChanged()) throw new Error('the tab did not hear of the new build');
      });
      await refresh(page);
      await shown(page, 'page 2');
      assert.equal(await page.evaluate(() => window.__sameDocument === true), true, 'the tab is not loaded again');
      assert.equal(await page.inputValue('main input[name=typed]'), 'half written');
      await page.evaluate(() => { window.__ctx.at(-1).navigate('/settings/display'); });
      await page.waitForFunction(() => !window.__sameDocument && document.documentElement?.dataset.ready === 'settings-display', null, { timeout: 30000 });
      assert.deepEqual(errors, []);
      await context.close();
    });
  } finally {
    await browser.close();
    await server.stop();
  }
});
