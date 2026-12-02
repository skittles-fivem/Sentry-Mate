// A page drawn from a copy kept from before a server update (the service worker draws its kept page at once), in
// every built-in pack, in Chromium on the dev API server. The dev server names its build in index.html
// (<meta name="sentry-mate-build">) and on every answer, and POST /__dev/new-build stands for an update:
//   - Settings: Integrations is opened from a copy of the page of build 1 while the server runs build 2 (the copy is
//     what the worker kept before the update): the tab loads the address in full by itself, once, and the page that
//     runs is build 2's, with its modules loaded again in the new document; the address is the one asked for;
//   - a copy that stays old (a cache in between that keeps answering build 1): one full load, then the page loads
//     as it is; never a second load, never a loop;
//   - a tab whose page is drawn and is then updated keeps the page shown (a form may be half filled) and loads its
//     next page in full (ui/tools/server-update.test.js tests that one further).
// Run: node --test ui/tools/stale-page.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const { BUILTIN_PACKS } = require('./builtin-packs');
const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
const PACKS = (process.env.PACKS || BUILTIN_PACKS.join(',')).split(',');
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

function devServer(pack) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', pack),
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

const PAGE = '/settings/integrations';
const PAGE_ID = 'settings-integrations';
const META = /<meta name="sentry-mate-build" content="([^"]*)">/;
const readyAs = (page, id) => page.waitForFunction((want) => document.documentElement?.dataset.ready === want, id, { timeout: 30000 });
const pageBuild = (page) => page.evaluate(() => document.querySelector('meta[name="sentry-mate-build"]')?.getAttribute('content') || null);
const serverBuild = async (page, origin) => (await page.request.get(origin + '/health')).headers()['x-sentry-mate-build'];

// The navigations of the main frame to a page address (not the address changes the router makes in the page).
function countLoads(page) {
  const loads = [];
  page.on('request', (req) => {
    if (req.isNavigationRequest() && req.frame() === page.mainFrame()) loads.push(req.url());
  });
  return loads;
}

// The page's modules asked for, per document: the mark of the document is set again on each load.
function countModules(page) {
  const asked = [];
  page.on('request', (req) => {
    const u = new URL(req.url());
    if (req.resourceType() === 'script' || /\.m?js$/.test(u.pathname)) asked.push(u.pathname);
  });
  return asked;
}

// Serve a navigation to PAGE from `html` (a copy kept from another build) `times` times (Infinity: always).
async function keptCopy(page, html, build, times) {
  let served = 0;
  await page.route((url) => url.pathname === PAGE, (route) => {
    if (!route.request().isNavigationRequest() || served >= times) return route.continue();
    served += 1;
    return route.fulfill({ status: 200, body: html, headers: { 'Content-Type': 'text/html; charset=utf-8', 'X-Sentry-Mate-Build': build } });
  });
  return () => served;
}

for (const pack of PACKS) {
  test(`${pack}: a page drawn from a copy of an older build loads the new one once by itself`, { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
    const server = await devServer(pack);
    const browser = await playwright.chromium.launch();
    try {
      // build 1's page, as the service worker kept it, then the update
      const ctx0 = await browser.newContext();
      const old = await (await ctx0.request.get(server.origin + PAGE)).text();
      await ctx0.close();
      const oldBuild = META.exec(old)?.[1];
      assert.ok(oldBuild, `the dev server names its build in the page: ${old.slice(0, 400)}`);
      const r = await (await browser.newContext()).request.post(server.origin + '/__dev/new-build');
      assert.equal(r.status(), 200);
      const newBuild = (await r.json()).build;
      assert.notEqual(newBuild, oldBuild);

      // 1. the kept copy once, then the network (as the worker does for a full load past the cache)
      {
        const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
        const page = await context.newPage();
        const errors = [];
        page.on('pageerror', (e) => errors.push(String(e)));
        const loads = countLoads(page);
        const modules = countModules(page);
        const served = await keptCopy(page, old, oldBuild, 1);
        await page.goto(server.origin + PAGE);
        await page.waitForFunction((want) => document.querySelector('meta[name="sentry-mate-build"]')?.getAttribute('content') === want,
          newBuild, { timeout: 30000 });
        await readyAs(page, PAGE_ID);
        assert.equal(served(), 1, 'the kept copy was drawn first');
        assert.equal(await pageBuild(page), newBuild, 'the page that runs is the new build');
        assert.equal(await serverBuild(page, server.origin), newBuild);
        assert.equal(loads.length, 2, `one full load by itself: ${loads.join(', ')}`);
        assert.ok(new URL(loads[1]).searchParams.has('_fresh'), `past the cache: ${loads[1]}`);
        // the app's modules were asked for again by the new document (a full load, not the old page's modules)
        const app = modules.filter((p) => /\/core\/app\.js$/.test(p));
        assert.ok(app.length >= 2, `core/app.js loaded by each document: ${modules.join(', ')}`);
        const u = new URL(page.url());
        assert.equal(u.pathname, PAGE);
        assert.equal(u.search, '', 'the address is the one asked for');
        // nothing more: the next page loads as a module of this one
        await page.waitForTimeout(1500);
        assert.equal(loads.length, 2, `no further load: ${loads.join(', ')}`);
        assert.deepEqual(errors, [], `${pack}: no uncaught errors`);
        await context.close();
      }

      // 2. a copy that stays old: one full load, then the page as it is; never a loop
      {
        const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
        const page = await context.newPage();
        const loads = countLoads(page);
        const served = await keptCopy(page, old, oldBuild, Infinity);
        await page.goto(server.origin + PAGE);
        await page.waitForFunction(() => !new URL(location.href).searchParams.has('_fresh') && performance.getEntriesByType('navigation')[0]?.name.includes('_fresh'),
          null, { timeout: 30000 });
        await readyAs(page, PAGE_ID);
        await page.waitForTimeout(3000);
        assert.equal(served(), 2, 'the old copy came back on the full load too');
        assert.equal(loads.length, 2, `one full load, never a loop: ${loads.join(', ')}`);
        assert.equal(await pageBuild(page), oldBuild);
        assert.equal(await page.evaluate(() => document.documentElement.dataset.ready), PAGE_ID, 'the page is there');
        await context.close();
      }

      // 3. a tab drawn from the current build, then updated: the page shown stays
      {
        const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
        const page = await context.newPage();
        const loads = countLoads(page);
        await page.goto(server.origin + PAGE);
        await readyAs(page, PAGE_ID);
        await page.evaluate(() => { window.__sameDocument = true; });
        await page.request.post(server.origin + '/__dev/new-build');
        await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange'))); // asks /health
        await page.waitForTimeout(2000);
        assert.equal(await page.evaluate(() => window.__sameDocument === true), true, 'the page shown is not loaded again');
        assert.equal(loads.length, 1, loads.join(', '));
        await context.close();
      }
    } finally {
      await browser.close();
      await server.stop();
    }
  });
}
