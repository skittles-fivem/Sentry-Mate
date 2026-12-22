// Signing in, in Chromium on the dev API server (`--signed-out`): the sign-in screen shows its card alone (no
// section links, car switcher or account menu of the app behind it), and the page that was asked for is opened
// after signing in at the section its address names (`/help#licences`), also when a session ends on such a page. With
// online tiles on the page is loaded in full (only a page loaded signed in names the tile server in its policy).
// A tab that slept while another account signed in to the same browser starts over as that account.
// The password can be shown while it is typed; the code step says how long to wait, and Start again keeps the name.
// Each test names the packs it runs on; `PACKS=a,b` runs only those.
// Run: node --test ui/tools/sign-in.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

const { BUILTIN_PACKS } = require('./builtin-packs');
const ONLY = process.env.PACKS ? new Set(process.env.PACKS.split(',')) : null;
// a pack named here that is not built in (ui/tools/builtin-packs.js) drops out
const packs = (...list) => list.filter((p) => BUILTIN_PACKS.includes(p) && (!ONLY || ONLY.has(p)));
const BUILT_ON_INSTRUMENT = ['instrument', 'horizon', 'manager'];
const ALL = [...BUILT_ON_INSTRUMENT, 'console', 'pebble', 'logbook'];
// Help has a section with the id "licences" in these; in Pebble and Logbook only the address is checked
const HAS_LICENCES = new Set([...BUILT_ON_INSTRUMENT, 'console']);
const SKIP = !playwright && 'Playwright is not installed';

function devServer(pack, extra = []) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', pack),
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

/** Runs `body({ origin, context })` with a signed-out dev server for the pack and a desktop browser window. */
async function withPack(pack, body) {
  const browser = await playwright.chromium.launch();
  const server = await devServer(pack, ['--signed-out']);
  try {
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    // nothing leaves the machine: a request to another host gets a 1 x 1 picture
    await context.route(/^https?:\/\/(?!127\.0\.0\.1)/, (r) => r.fulfill({ status: 200, contentType: 'image/png',
      body: Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==', 'base64') }));
    await body({ origin: server.origin, context });
    await context.close();
  } finally {
    await server.stop();
    await browser.close();
  }
}

const ready = (page, id) => page.waitForFunction((id) => document.documentElement.dataset.ready === id, id, { timeout: 30000 });
const address = (page) => page.evaluate(() => location.pathname + location.search + location.hash);

/** Types the dev server's admin account into the sign-in form and sends it. */
async function signIn(page) {
  await page.fill('input[name="name"]', 'admin');
  await page.fill('input[name="password"]', 'sentry-mate-dev');
  await page.keyboard.press('Enter');
}

/** Waits until the Licences section of Help is at the top part of the window. */
const atLicences = (page) => page.waitForFunction(() => {
  const e = document.getElementById('licences');
  if (!e || !window.scrollY) return false;
  const top = e.getBoundingClientRect().top;
  return top >= 0 && top < window.innerHeight / 2;
}, null, { timeout: 15000 });

for (const pack of packs(...BUILT_ON_INSTRUMENT)) {
  test(`${pack}: the sign-in screen shows its card alone, nothing of the app's menus`, { skip: SKIP, timeout: 120000 }, async () => {
    await withPack(pack, async ({ origin, context }) => {
      const page = await context.newPage();
      await page.goto(`${origin}/sign-in`);
      await ready(page, 'sign-in');
      // every link and button that can be seen and is not inside the page's own part
      const outside = await page.evaluate(() => [...document.querySelectorAll('a[href], button')]
        .filter((e) => !e.closest('main') && !e.classList.contains('skip-link') && !e.closest('.skip-link, .skip'))
        .filter((e) => { const r = e.getBoundingClientRect(); const s = getComputedStyle(e); return r.width > 1 && r.height > 1 && s.visibility !== 'hidden' && r.bottom > 0 && r.right > 0; })
        .map((e) => (e.getAttribute('aria-label') || e.textContent || e.getAttribute('href') || '').trim().replace(/\s+/g, ' ').slice(0, 40)));
      assert.deepEqual(outside, [], 'no control of the app is shown to someone who is not signed in');
      await page.close();
    });
  });
}

for (const pack of packs(...ALL)) {
  test(`${pack}: signing in opens the page that was asked for at the section its address names`, { skip: SKIP, timeout: 180000 }, async () => {
    await withPack(pack, async ({ origin, context }) => {
      const page = await context.newPage();
      await page.goto(`${origin}/help#licences`);
      await ready(page, 'sign-in');
      assert.equal(await address(page), `/sign-in?next=${encodeURIComponent('/help#licences')}`, 'the address to come back to keeps its section');
      await signIn(page);
      await ready(page, 'help');
      assert.equal(await address(page), '/help#licences');
      if (HAS_LICENCES.has(pack)) await atLicences(page);

      // the session ends while that page is open: the same again
      await page.evaluate(async () => {
        await fetch('/api/v1/session', { method: 'DELETE', headers: { 'X-Sentry-Mate': '1' } });
        const api = await import('/shared/api.js');
        await api.get('me', null, { maxAgeMs: 0 }).catch(() => {});
      }).catch(() => {}); // (Pebble and Logbook load the sign-in screen in full, which ends this call)
      await ready(page, 'sign-in');
      assert.equal(await address(page), `/sign-in?next=${encodeURIComponent('/help#licences')}`, 'a session that ended keeps the section too');
      await signIn(page);
      await ready(page, 'help');
      assert.equal(await address(page), '/help#licences');
      if (HAS_LICENCES.has(pack)) await atLicences(page);
      await page.close();
    });
  });
}

for (const pack of packs('instrument')) {
  test(`${pack}: signing in loads the page in full while online tiles are on, so that its maps may ask for them`, { skip: SKIP, timeout: 180000 }, async () => {
    await withPack(pack, async ({ origin, context }) => {
      for (const mode of ['online', 'offline']) {
        await context.clearCookies();
        const page = await context.newPage();
        await page.route('**/api/v1/maps/config', async (route) => {
          const headers = { ...route.request().headers() };
          delete headers['if-none-match'];
          const res = await route.fetch({ headers });
          const d = await res.json().catch(() => ({}));
          if (d.tiles) d.tiles.mode = mode;
          await route.fulfill({ response: res, json: d });
        });
        const policies = [];
        page.on('response', (r) => { if (r.request().isNavigationRequest()) policies.push(r.headers()['content-security-policy'].includes('tile.openstreetmap.org')); });
        await page.goto(`${origin}/help`);
        await ready(page, 'sign-in');
        assert.deepEqual(policies, [false], 'the sign-in page names no tile server');
        await signIn(page);
        await ready(page, 'help');
        assert.deepEqual(policies, mode === 'online' ? [false, true] : [false], `one more load with online tiles only (${mode})`);
        await page.close();
      }
    });
  });
}

// Run in the page before its own scripts: __sleep() ends the live stream without a word, as for a tab put to sleep, and
// __wake() is the tab shown again.
function sleeper() {
  const Real = window.EventSource;
  let last = null;
  window.EventSource = class extends Real {
    constructor(...a) { super(...a); last = this; }
  };
  window.__streamOpen = () => last?.readyState === 1;
  window.__sleep = () => last.close();
  window.__wake = () => { window.dispatchEvent(new Event('pageshow')); };
}

for (const pack of packs('instrument')) {
  test(`${pack}: a tab that slept while another account signed in keeps nothing of the last one`, { skip: SKIP, timeout: 180000 }, async () => {
    await withPack(pack, async ({ origin, context: shared }) => {
      // (no service worker: its own requests would not pass the route below)
      const context = await shared.browser().newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: 'block' });
      await context.route(/^https?:\/\/(?!127\.0\.0\.1)/, (r) => r.abort());
      await context.addInitScript(sleeper);
      const page = await context.newPage();
      const loads = [];
      page.on('request', (r) => { if (r.isNavigationRequest()) loads.push(new URL(r.url()).pathname); });
      let me = null; // what /me answers; null: the server's own answer
      await page.route('**/api/v1/me', (route) => (me ? route.fulfill(me) : route.continue()));
      const streamOpen = () => page.waitForFunction(() => window.__streamOpen(), null, { timeout: 30000 });
      const name = () => page.locator('.account-name').first().textContent();
      await page.goto(`${origin}/help`);
      await ready(page, 'sign-in');
      await signIn(page);
      await ready(page, 'help');
      await streamOpen();
      const before = loads.length;
      assert.equal(await name(), 'admin');

      // the same account, then a server that cannot say: the tab asks who this is, and the page stays as it is
      for (const answer of [null, { status: 503, contentType: 'application/json', body: '{"error":{"code":"busy","message":"Busy."}}' }]) {
        me = answer;
        const asked = page.waitForResponse((r) => new URL(r.url()).pathname === '/api/v1/me', { timeout: 30000 });
        await page.evaluate(() => { window.__sleep(); window.__wake(); });
        await (await asked).finished();
        await streamOpen();
        assert.equal(loads.length, before, `no load: ${loads.join(', ')}`);
        assert.equal(await address(page), '/help');
        assert.equal(await name(), 'admin');
      }
      me = null;

      // while it sleeps another tab signs out and the watch account in (the browser's one cookie)
      await page.evaluate(() => window.__sleep());
      const headers = { 'X-Sentry-Mate': '1' };
      assert.equal((await context.request.delete(`${origin}/api/v1/session`, { headers })).status(), 200);
      const r = await context.request.post(`${origin}/api/v1/session`, { headers, data: { name: 'watch', password: 'sentry-mate-dev' } });
      assert.equal(r.status(), 200);
      await page.evaluate(() => window.__wake());
      await page.waitForFunction(() => document.querySelector('.account-name')?.textContent === 'watch', null, { timeout: 30000 });
      assert.deepEqual(loads.slice(before), ['/'], 'one full load, at the start page');
      await context.close();
    });
  });
}

for (const pack of packs('instrument')) {
  test(`${pack}: Show and Hide beside the password, which is hidden again once it is sent`, { skip: SKIP, timeout: 120000 }, async () => {
    await withPack(pack, async ({ origin, context }) => {
      const page = await context.newPage();
      await page.goto(`${origin}/sign-in`);
      await ready(page, 'sign-in');
      const pass = page.locator('input[name="password"]');
      const type = () => pass.getAttribute('type');
      assert.equal(await type(), 'password', 'hidden at first');
      await page.fill('input[name="name"]', 'admin');
      await pass.fill('not the password');
      await page.getByRole('button', { name: 'Show the password' }).click();
      assert.equal(await type(), 'text');
      assert.equal(await pass.inputValue(), 'not the password');
      await page.getByRole('button', { name: 'Hide the password' }).click();
      assert.equal(await type(), 'password');
      await page.getByRole('button', { name: 'Show the password' }).click();
      await page.getByRole('button', { name: 'Sign in', exact: true }).click();
      await page.getByText('That name and password do not match an account.').waitFor({ timeout: 10000 });
      assert.equal(await type(), 'password', 'hidden again');
      await page.close();
    });
  });

  test(`${pack}: the code step says how long to wait, and Start again keeps the name`, { skip: SKIP, timeout: 120000 }, async () => {
    await withPack(pack, async ({ origin, context }) => {
      const page = await context.newPage();
      await page.route((u) => u.pathname === '/api/v1/session/two-step', (route) => route.fulfill({ status: 429, headers: { 'Retry-After': '42' },
        json: { error: { code: 'too_many_attempts', message: 'Made up.' } } }));
      await page.goto(`${origin}/sign-in`);
      await ready(page, 'sign-in');
      await page.fill('input[name="name"]', 'alex');
      await page.fill('input[name="password"]', 'sentry-mate-dev');
      await page.keyboard.press('Enter');
      await page.locator('input[name="code"]').fill('000000');
      await page.getByRole('button', { name: 'Confirm' }).click();
      await page.getByText('Too many tries. Wait 42 s, then try again.').waitFor({ timeout: 10000 });
      await page.getByRole('button', { name: 'Start again' }).click();
      assert.equal(await page.locator('input[name="name"]').inputValue(), 'alex');
      assert.equal(await page.locator('input[name="password"]').evaluate((e) => document.activeElement === e && e.value === ''), true, 'the password alone is asked for');
      await page.close();
    });
  });
}
