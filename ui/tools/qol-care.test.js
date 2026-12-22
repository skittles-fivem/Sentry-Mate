// What Sentry Mate says when something needs care, and the short ways to put it right, in Chromium on the dev server
// with made-up data:
//   - while the server does not answer, a line says since when and that what is shown may be old; not while only the live
//     stream is down, and not on the sign-in page;
//   - a notice says since when the trouble is there, or when it was last tried, in the reader's own time;
//   - a new account sees at least one car, and where it signs in is said afterwards (not at localhost);
//   - beside a newer build: what it changes, and for an admin who sees every car a link to make a copy first;
//   - the period picker's "Only the first day"; the words for no answer; "Change your password" opens its window; the
//     MQTT form says what is not saved; the words the finder knows.
// Run: node --test ui/tools/qol-care.test.js. Skipped when Playwright is not installed.
'use strict';

const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const RUN = { skip: !playwright && 'Playwright is not installed', timeout: 180000 };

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

let browser = null, server = null;
before(async () => {
  if (!playwright) return;
  browser = await playwright.chromium.launch({ args: ['--host-resolver-rules=MAP mate.example.org 127.0.0.1'] });
  server = await devServer(['--release-check', 'newer']);
});
after(async () => {
  await browser?.close();
  await server?.stop();
});

const PHONE = { viewport: { width: 375, height: 667 }, isMobile: true, hasTouch: true };
const DESKTOP = { viewport: { width: 1440, height: 900 } };

/** Runs `body({ page, context })` in a new window of `size`; no error of the page is let through. */
async function withPage(size, body) {
  const context = await browser.newContext({ ...size, locale: 'en-US', timezoneId: 'America/Los_Angeles', serviceWorkers: 'block' });
  try {
    await context.route(/^https?:\/\/(?!127\.0\.0\.1|mate\.example\.org)/, (r) => r.abort());
    const page = await context.newPage();
    const errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    await body({ page, context });
    assert.deepEqual(errors, []);
  } finally { for (const p of context.pages()) await p.unrouteAll({ behavior: 'ignoreErrors' }); await context.close(); }
}
const ready = (page, id) => page.waitForFunction((x) => document.documentElement.dataset.ready === x, id, { timeout: 30000 });
async function open(page, at, id, origin = server.origin) {
  await page.goto(`${origin}${at}`);
  await ready(page, id);
}
/** The answers to GETs of an API path, changed on their way to the page. */
async function answered(page, pathname, change) {
  await page.route((u) => u.pathname === pathname, async (route) => {
    if (route.request().method() !== 'GET') { await route.fallback(); return; }
    const { 'if-none-match': _, ...headers } = route.request().headers();
    const res = await route.fetch({ headers });
    const body = await res.json();
    change(body);
    const { etag: __, ...out } = res.headers();
    await route.fulfill({ status: 200, headers: out, json: body }).catch(() => {}); // (the page may have left it)
  });
}

/* ------------------------------------------------------------------ the server does not answer */

test('A server that stops answering is said after a while, and no more once it is back', RUN, async () => {
  let own = await devServer();
  try {
    const { port } = new URL(own.origin);
    await withPage(DESKTOP, async ({ page }) => {
      await open(page, '/places', 'places', own.origin);
      const line = page.locator('#connection');
      assert.equal(await line.isVisible(), false);
      await own.stop();
      own = null;
      await line.waitFor({ state: 'visible', timeout: 45000 });
      assert.match(await line.innerText(), /^\s*No connection to the server since \S.*\. What you see may be old\. It connects again by itself\.\s*$/);
      own = await devServer(['--port', port]);
      await line.waitFor({ state: 'hidden', timeout: 60000 });
    });
  } finally { await own?.stop(); }
});

test('While only the live stream is down, no line says that the server is away', RUN, () => withPage(DESKTOP, async ({ page }) => {
  await page.route((u) => u.pathname === '/api/v1/events', (r) => r.abort());
  await open(page, '/places', 'places');
  await page.waitForTimeout(14000);
  assert.equal(await page.locator('#connection').isVisible(), false);
}));

test('The sign-in page has no such line: nothing on it is old', RUN, async () => {
  let own = await devServer(['--signed-out']);
  try {
    await withPage(DESKTOP, async ({ page }) => {
      await page.goto(`${own.origin}/sign-in`);
      await page.locator('input[name="password"]').waitFor({ timeout: 30000 });
      await own.stop();
      own = null;
      await page.waitForTimeout(14000);
      assert.equal(await page.locator('#connection').isVisible(), false);
    });
  } finally { await own?.stop(); }
});

test('No answer has its cause: no network, a busy server, or none that answers; the page says that it tries again', RUN, async () => {
  let own = await devServer();
  try {
    await withPage(DESKTOP, async ({ page, context }) => {
      await open(page, '/places', 'places', own.origin);
      const words = (e) => page.evaluate(async (err) => (await import('/core/states.js')).errorWords(err), e);
      assert.deepEqual(await words({ status: 0, code: 'network' }), { title: 'No answer from the server', text: 'Sentry Mate may be restarting, or this device is not on the right network.' });
      assert.deepEqual(await words({ status: 0, code: 'timeout' }), { title: 'No answer from the server', text: 'The server is busy and took too long to answer.' });
      await context.setOffline(true);
      assert.deepEqual(await words({ status: 0, code: 'network' }), { title: 'This device has no internet', text: 'Turn on Wi-Fi or mobile data.' });
      await context.setOffline(false);
      // what is not there stays so: nothing is said of another try
      await page.goto(`${own.origin}/cars/c99`);
      await page.waitForFunction(() => /^error:/.test(document.documentElement.dataset.ready || ''), null, { timeout: 30000 });
      assert.doesNotMatch(await page.locator('main').innerText(), /tries again by itself/);
      await open(page, '/places', 'places', own.origin);
      await own.stop();
      own = null;
      await page.locator('a[href="/travel"]').filter({ visible: true }).first().click();
      await page.getByText('This page tries again by itself.').waitFor({ timeout: 45000 });
    });
  } finally { await own?.stop(); }
});

/* ------------------------------------------------------------------ the notices */

test('A notice says since when, or when it was last tried, in the reader\'s own time', RUN, () => withPage(DESKTOP, async ({ page }) => {
  const at = Date.UTC(2026, 10, 14, 20, 30);
  const items = [
    { code: 'tesla_sign_in_needed', level: 'warning', message: 'Made up: sign in again.', since_ms: at, fix_link: '/settings/integrations' },
    { code: 'teslafi_account_error', level: 'warning', message: 'Made up: no answer.', since_ms: at, fix_link: '/settings/integrations' },
    { code: 'made_limit', level: 'warning', message: 'Made up: asked again after 2026-11-14 20:30 UTC.', since_ms: at, detail: { until_ms: at }, fix_link: '/settings/integrations' },
  ];
  await page.route((u) => u.pathname === '/api/v1/notices', (r) => r.fulfill({ json: { items } }));
  await open(page, '/places', 'places');
  const said = async (code) => (await page.locator(`.notice[data-code="${code}"]`).innerText()).replace(/\s+/g, ' ');
  await page.locator('.notice[data-code="made_limit"]').waitFor({ timeout: 15000 });
  assert.match(await said('tesla_sign_in_needed'), /sign in again\. since .*14.*:30/);
  assert.match(await said('teslafi_account_error'), /no answer\. last tried .*14.*:30/);
  const limit = await said('made_limit');
  assert.match(limit, /asked again after .*14.*:30/);
  assert.doesNotMatch(limit, /UTC|since|last tried/);
}));

/* ------------------------------------------------------------------ accounts */

async function addAccount(page, name) {
  await page.locator('main button', { hasText: /^\s*Add account\s*$/ }).first().click();
  const dlg = page.locator('dialog[open]');
  await dlg.locator('[name=name]').fill(name);
  await dlg.locator('[name=password]').fill('correct horse battery staple 9');
  await dlg.locator('[name=confirm_password]').fill('sentry-mate-dev');
  return dlg;
}

test('A new account needs a car, and where it signs in is said with a Copy, never its password', RUN, () => withPage(DESKTOP, async ({ page }) => {
  const origin = `http://mate.example.org:${new URL(server.origin).port}`;
  const posts = [];
  page.on('request', (r) => { if (r.method() === 'POST' && new URL(r.url()).pathname === '/api/v1/accounts') posts.push(r.postDataJSON()); });
  await open(page, '/settings/server', 'settings-server', origin);
  const dlg = await addAccount(page, 'Sam');
  await dlg.locator('button[type=submit]').click();
  await dlg.getByText('Choose at least one car, or tick All cars.').waitFor({ timeout: 5000 });
  assert.equal(posts.length, 0, 'nothing was sent');
  await dlg.locator('.ss-carlist input').first().check();
  assert.equal(await dlg.getByText('Choose at least one car, or tick All cars.').isVisible(), false);
  await dlg.locator('button[type=submit]').click();
  const said = page.locator('dialog[open] .ss-signin');
  await said.waitFor({ timeout: 10000 });
  assert.equal(posts.length, 1);
  assert.equal(posts[0].cars.length, 1);
  const text = (await said.innerText()).replace(/\s+/g, ' ');
  assert.ok(text.startsWith(`Sam can sign in at ${origin} as watch-only.`), text);
  assert.equal(await said.getByRole('button', { name: 'Copy the address' }).count(), 1);
  assert.doesNotMatch(await page.locator('dialog[open]').innerText(), /battery staple/);
  await page.locator('dialog[open]').getByRole('button', { name: 'Done' }).click();
  // an account there is may have all its cars taken away
  const row = page.locator('main tr', { has: page.locator('b', { hasText: /^Sam$/ }) });
  await row.getByRole('button', { name: 'Edit' }).click();
  await dlg.locator('.ss-carlist input:checked').uncheck();
  await dlg.locator('[name=confirm_password]').fill('sentry-mate-dev');
  await dlg.locator('button[type=submit]').click();
  await row.getByText('No cars').waitFor({ timeout: 10000 });
}));

test('At localhost no address is given; an admin of some cars is not pointed at All cars', RUN, async () => {
  await withPage(DESKTOP, async ({ page }) => {
    await open(page, '/settings/server', 'settings-server');
    const dlg = await addAccount(page, 'Kim');
    await dlg.locator('[name=all_cars]').check();
    await dlg.locator('button[type=submit]').click();
    await page.getByText('Kim can sign in now, as watch-only.').waitFor({ timeout: 10000 });
    assert.equal(await page.locator('dialog[open]').count(), 0);
  });
  await withPage(DESKTOP, async ({ page }) => {
    await answered(page, '/api/v1/me', (b) => { b.cars = ['c1']; });
    await open(page, '/settings/server', 'settings-server');
    const dlg = await addAccount(page, 'Lee');
    await dlg.locator('button[type=submit]').click();
    await dlg.getByText('Choose at least one car.', { exact: true }).waitFor({ timeout: 5000 });
  });
});

test('"Change your password" opens its window once: a reload does not', RUN, () => withPage(DESKTOP, async ({ page }) => {
  await open(page, '/places', 'places');
  await page.locator('.account-name').first().click();
  await page.locator('.account-menu a', { hasText: 'Change your password' }).click();
  await ready(page, 'settings-server');
  const dlg = page.locator('dialog[open]');
  await dlg.locator('[name=new_password]').waitFor({ timeout: 15000 });
  assert.equal(new URL(page.url()).hash, '');
  await page.reload();
  await ready(page, 'settings-server');
  await page.waitForTimeout(500);
  assert.equal(await dlg.count(), 0);
}));

/* ------------------------------------------------------------------ a newer build */

test('A newer build says what it changes, and an admin who sees every car is offered a copy first', RUN, async () => {
  const PAGES = [['/settings/server', 'settings-server', '.ss-upd-new li'], ['/help', 'help', '.help-release-titles li']];
  const copy = (page) => page.locator('main a', { hasText: 'Make an export file.' });
  await withPage(DESKTOP, async ({ page }) => {
    for (const [at, id, titles] of PAGES) {
      await open(page, at, id);
      await page.locator(titles).first().waitFor({ timeout: 15000 });
      assert.equal(await copy(page).getAttribute('href'), '/settings/server#move');
    }
  });
  await withPage(DESKTOP, async ({ page }) => {
    await answered(page, '/api/v1/me', (b) => { b.cars = ['c1']; });
    for (const [at, id, titles] of PAGES) {
      await open(page, at, id);
      await page.locator(titles).first().waitFor({ timeout: 15000 });
      assert.equal(await copy(page).count(), 0, `${id}: an admin of some cars cannot make one`);
    }
  });
});

/* ------------------------------------------------------------------ the period, MQTT and the finder */

test('"Only the first day" shows that one day, and the picker fits a small phone', RUN, () => withPage(PHONE, async ({ page }) => {
  await open(page, '/cars/c1/drives?preset=7d', 'drives');
  const button = page.locator('.period-btn').filter({ visible: true }).first();
  await button.click();
  const only = page.locator('.period-custom').getByRole('button', { name: 'Only the first day' });
  await only.scrollIntoViewIfNeeded();
  const box = await only.boundingBox();
  assert.ok(box.x >= 0 && box.x + box.width <= 375 && box.y >= 0 && box.y + box.height <= 667, JSON.stringify(box));
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'the page is no wider than the phone');
  await page.fill('#period-from', '2026-11-05');
  await only.click();
  await page.waitForFunction(() => !/preset=7d/.test(location.search), null, { timeout: 10000 });
  await ready(page, 'drives');
  await button.click();
  assert.deepEqual([await page.inputValue('#period-from'), await page.inputValue('#period-to')], ['2026-11-05', '2026-11-05']);
}));

test('The MQTT form says that the test uses the saved settings, while something is not saved', RUN, () => withPage(DESKTOP, async ({ page }) => {
  await open(page, '/settings/integrations?conn=mqtt', 'settings-integrations');
  const host = page.locator('#si-broker input[name="host"]'), note = page.locator('#si-broker .si-unsaved');
  await host.waitFor({ timeout: 15000 });
  const saved = await host.inputValue();
  assert.equal(await note.isVisible(), false);
  await host.fill('broker.example.org');
  assert.equal(await note.innerText(), 'Not saved yet. The test uses the saved settings.');
  await host.fill(saved);
  assert.equal(await note.isVisible(), false);
}));

test('The finder knows more words people use', RUN, () => withPage(DESKTOP, async ({ page }) => {
  await open(page, '/places', 'places');
  await page.locator('.finder-btn').click();
  const box = page.locator('.menu-panel input');
  for (const [typed, want] of [['rename', 'places'], ['family', 'settings-server'], ['add account', 'settings-server'], ['uploading', 'logs'], ['range lost', 'battery']]) {
    await box.fill(typed);
    const found = await page.$$eval('.menu-panel .menu-item', (l) => l.map((e) => e.id.replace('menu-', '')));
    assert.ok(found.includes(want), `${typed}: ${found}`);
  }
}));
