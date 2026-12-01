// Build dates in the page's time zone, in Chromium on the dev API server: a build made at 01:14 UTC on Dec 1 (and a newer
// one published then) is "Nov 30" to an owner in America (the dev cars' zone, Pacific time), never UTC's "Dec 1":
//   - Settings: Server and access, Server updates: "Built Nov 30" and "Newest published build 165, Nov 30, 2 changes",
//     each with the full time on hover (… 5:14 PM PST);
//   - the footer: "build 164 · Nov 30", its time on hover;
//   - Help: the version and "A newer build is ready: build 165, Nov 30, 2 changes".
// The made-up build comes from routing /about and /release in the browser.
// Run: node --test ui/tools/build-dates.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

const BUILT = Date.UTC(2026, 11, 1, 1, 14); // 01:14 UTC on Dec 1 = 5:14 PM PST on Nov 30
const SHA = '2f44a52'.padEnd(40, '0');
const NEWER = '9c1e7d3'.padEnd(40, '1');

function devServer() {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'),
      '--port', '0', '--freeze-clock', '--release-check', 'newer'], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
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

// /about and /release answer a build made just after midnight UTC, and a newer one published at the same moment
async function routeBuild(page, origin) {
  const fresh = async (route, p) => {
    const headers = { ...route.request().headers() };
    delete headers['if-none-match']; delete headers['if-modified-since'];
    const res = await route.fetch({ headers, url: `${origin}${p}` });
    return { res, d: await res.json() };
  };
  await page.route('**/api/v1/about', async (route) => {
    const { res, d } = await fresh(route, '/api/v1/about');
    d.build = { version: d.build?.version || '0.1.0', number: 164, commit: SHA, short: SHA.slice(0, 7), built_ms: BUILT, dev: false };
    await route.fulfill({ response: res, json: d });
  });
  await page.route('**/api/v1/release', async (route) => {
    const { res, d } = await fresh(route, '/api/v1/release');
    d.current = { commit: SHA, short: SHA.slice(0, 7), built_ms: BUILT, number: 164 };
    d.newest = { ...(d.newest || {}), commit: NEWER, short: NEWER.slice(0, 7), date_ms: BUILT, build: 165, changes: 2, titles: ['A made-up change', 'Another made-up change'], more: 0 };
    d.status = 'newer'; d.enabled = true;
    await route.fulfill({ response: res, json: d });
  });
}

test('build dates are said in the page\'s time zone, the time on hover', { skip: !playwright && 'Playwright is not installed', timeout: 120000 }, async () => {
  const server = await devServer();
  const browser = await playwright.chromium.launch();
  try {
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, timezoneId: 'America/Los_Angeles' });
    const page = await context.newPage();
    const errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    await routeBuild(page, server.origin);
    const hover = /^Nov 30, 2026, 5:14 PM PST$/;

    await page.goto(`${server.origin}/settings/server`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-server', null, { timeout: 30000 });
    const row = (label) => page.locator('#updates .kv-row', { has: page.locator('dt', { hasText: label }) });
    assert.equal((await row('Built').locator('dd').innerText()).trim(), 'Nov 30');
    assert.match(await row('Built').locator('[title]').first().getAttribute('title'), hover);
    assert.match(await row('Newest published').locator('dd').innerText(), /build 165, Nov 30, 2 changes/);
    assert.match(await row('Newest published').locator('[title]').first().getAttribute('title'), /^commit 9c1e7d3 · published Nov 30, 2026, 5:14 PM PST$/);
    assert.doesNotMatch(await page.locator('#updates').innerText(), /Dec 1/, 'never UTC\'s date');

    // the footer, its zone the clock's
    const foot = page.locator('#footer .footer-version');
    await page.waitForFunction(() => /build 164/.test(document.querySelector('#footer .footer-version')?.textContent || ''));
    assert.match(await foot.innerText(), /build 164 · Nov 30\b/);
    assert.match(await foot.getAttribute('title'), /^commit 2f44a52 · built Nov 30, 2026, 5:14 PM PST$/);

    // Help: the version and the newer build
    await page.goto(`${server.origin}/help#about`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'help', null, { timeout: 30000 });
    const ver = page.locator('.help-version-main');
    assert.match(await ver.innerText(), /build 164 · Nov 30\b/);
    assert.match(await ver.getAttribute('title'), /built Nov 30, 2026, 5:14 PM PST$/);
    assert.match(await page.locator('.help-release').innerText(), /A newer build is ready: build 165, Nov 30, 2 changes/);
    assert.deepEqual(errors, []);
    await context.close();
  } finally {
    await browser.close();
    await server.stop();
  }
});
