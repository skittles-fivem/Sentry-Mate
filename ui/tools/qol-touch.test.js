// Small things that make the pages easier to use, most of them on a phone, in Chromium on the dev server with made-up data:
//   - a chart's value is shown whole and the chart stays where it is when it comes; a finger slid sideways reads the
//     chart, opens nothing and picks no span, and up and down still scrolls the page;
//   - Enter in a search box puts a phone's keyboard away, and the page finder still opens its page;
//   - a number field names the keys a phone shows for it;
//   - the finder knows the words for backups, tyre pressure and Help;
//   - a list's longer explanation opens under its note on a phone;
//   - a notice about the certificate, the recovery key or the data opens the panel it is about;
//   - "Sign in at Tesla again" is there only for an account Tesla stopped taking, and keeps the account;
//   - Efficiency: a group's drives come into view, and Close goes back to the group;
//   - "Change your password" opens the person's own sessions; Import has one trail; the storage chart's 0 and first date
//     stand apart; a problem on Data health shows its part of the page.
// Run: node --test ui/tools/qol-touch.test.js. Skipped when Playwright is not installed.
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
  browser = await playwright.chromium.launch();
  server = await devServer();
});
after(async () => {
  await browser?.close();
  await server?.stop();
});

const PHONE = { viewport: { width: 375, height: 812 }, isMobile: true, hasTouch: true };
const DESKTOP = { viewport: { width: 1440, height: 900 } };

/** Runs `body({ page, context })` in a new window of `size`; no error of the page is let through. */
async function withPage(size, body) {
  const context = await browser.newContext({ ...size, locale: 'en-US', timezoneId: 'America/Los_Angeles', serviceWorkers: 'block' });
  try {
    await context.route(/^https?:\/\/(?!127\.0\.0\.1)/, (r) => r.abort());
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
/** Waits until `sel` begins in the upper half of the window, under the bar at the top. */
const landed = (page, sel) => page.waitForFunction((s) => {
  const e = document.querySelector(s);
  if (!e) return false;
  const top = e.getBoundingClientRect().top;
  const bar = document.querySelector('.topbar')?.getBoundingClientRect().bottom || 0;
  // (the last part of a page cannot come up further than the page's end lets it)
  const end = window.scrollY + window.innerHeight >= document.documentElement.scrollHeight - 2;
  return top >= bar - 2 && (top < window.innerHeight / 2 || (end && top < window.innerHeight));
}, sel, { timeout: 15000 });

// One finger, by the browser's own touch events, from one point to another. `held` runs before the finger is lifted.
async function slide(page, from, to, held = null) {
  const cdp = await page.context().newCDPSession(page);
  const at = (f) => [{ x: from[0] + (to[0] - from[0]) * f, y: from[1] + (to[1] - from[1]) * f, id: 1 }];
  await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: at(0) });
  for (let i = 1; i <= 14; i++) {
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: at(i / 14) });
    await page.waitForTimeout(16);
  }
  if (held) await held();
  await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
  await cdp.detach();
}
/** The plot of a chart, brought to the middle of the window: its box. */
async function plotBox(page, sel) {
  await page.locator(sel).first().evaluate((e) => e.scrollIntoView({ block: 'center' })); // (a chart is drawn once it is near)
  const over = page.locator(`${sel} .u-over`).first();
  await over.waitFor({ timeout: 20000 });
  await over.evaluate((e) => e.scrollIntoView({ block: 'center' }));
  await page.waitForTimeout(300);
  return over.boundingBox();
}

/* ------------------------------------------------------------------ charts under a finger */

test('Drive page on a phone: a chart\'s values are whole, and the charts stay where they are when the values come', RUN, () => withPage(PHONE, async ({ page }) => {
  const list = await (await page.request.get(`${server.origin}/api/v1/cars/c1/drives?limit=50`)).json();
  const drive = list.items.find((d) => d.end_ms != null && (d.sources || []).some((s) => s.kind === 'smo')) || list.items.find((d) => d.end_ms != null);
  await open(page, `/cars/c1/drives/${drive.id}`, 'drive');
  const b = await plotBox(page, '.drive-charts');
  const look = () => page.evaluate(() => ({
    plots: [...document.querySelectorAll('.drive-charts .u-over')].map((e) => Math.round(e.getBoundingClientRect().top + window.scrollY)),
    vals: [...document.querySelectorAll('.drive-charts .chart-label .val')].map((e) => ({ text: e.textContent, cut: e.scrollWidth - e.clientWidth })),
  }));
  const was = await look();
  await slide(page, [b.x + b.width * 0.2, b.y + b.height / 2], [b.x + b.width * 0.6, b.y + b.height / 2]);
  await page.waitForFunction(() => [...document.querySelectorAll('.drive-charts .chart-label .val')].some((e) => /\d/.test(e.textContent)), null, { timeout: 5000 });
  const now = await look();
  assert.deepEqual(now.vals.filter((v) => v.cut > 1), [], 'no value is cut');
  assert.deepEqual(now.plots, was.plots, 'the charts did not move');
}));

test('Battery page on a phone: a finger slid over the chart reads it, opens no charge, and up and down scrolls', RUN, () => withPage(PHONE, async ({ page }) => {
  await open(page, '/cars/c1/battery', 'battery');
  const b = await plotBox(page, '.cap-chart-slot');
  const text = () => page.locator('.cap-chart-slot .chart-label .val').innerText();
  const address = page.url(), idle = await text(), y = b.y + b.height / 2;
  let half = null;
  await slide(page, [b.x + b.width * 0.15, y], [b.x + b.width * 0.5, y], async () => { half = await text(); });
  assert.notEqual(half, idle, 'the value comes while the finger is still down');
  assert.match(half, /\d/);
  await slide(page, [b.x + b.width * 0.5, y], [b.x + b.width * 0.95, y]);
  const right = await text();
  assert.match(right, /\d/, 'it stays once the finger is lifted');
  assert.notEqual(right, half, 'it follows the finger');
  await page.waitForTimeout(400);
  assert.equal(page.url(), address, 'no charge is opened');
  const picked = await page.evaluate(() => [...document.querySelectorAll('.cap-chart-slot .u-select')].filter((e) => { const r = e.getBoundingClientRect(); return r.width > 4 && r.height > 0; }).length); // (its two borders are always there)
  assert.equal(picked, 0, 'no span is picked');

  const before = await page.evaluate(() => window.scrollY);
  await slide(page, [b.x + b.width / 2, y], [b.x + b.width / 2, y - 200]);
  await page.waitForFunction((s) => window.scrollY > s + 80, before, { timeout: 5000 });
}));

/* ------------------------------------------------------------------ the keyboard */

test('On a phone Enter in a search box leaves the box, and the finder still opens its page', RUN, () => withPage(PHONE, async ({ page }) => {
  await open(page, '/places', 'places');
  const box = page.locator('main input[type="search"]:visible').first();
  await box.fill('a');
  assert.equal(await box.evaluate((e) => document.activeElement === e), true);
  await box.press('Enter');
  assert.equal(await box.evaluate((e) => document.activeElement === e), false, 'the keyboard goes away');
  assert.equal(await box.inputValue(), 'a', 'what was typed stays');

  await page.locator('.tab--menu').click();
  await page.locator('.menu-panel input').fill('display and units');
  await page.keyboard.press('Enter');
  await ready(page, 'settings-display');
}));

test('Number fields name the keys a phone shows for them', RUN, () => withPage(DESKTOP, async ({ page }) => {
  const mode = (name) => page.locator(`input[name="${name}"]`).first().getAttribute('inputmode');
  await page.goto(`${server.origin}/settings/integrations?conn=mqtt`);
  await page.locator('#si-conn input[name="port"]').waitFor({ state: 'attached', timeout: 30000 });
  assert.equal(await page.locator('#si-conn input[name="port"]').getAttribute('inputmode'), 'numeric', 'a port: digits');
  const place = (await (await page.request.get(`${server.origin}/api/v1/places?limit=1`)).json()).items[0];
  await page.goto(`${server.origin}/places?place=${encodeURIComponent(place.id)}`);
  await page.locator('input[name="session_fee"]').waitFor({ state: 'attached', timeout: 30000 });
  assert.equal(await mode('session_fee'), 'decimal', 'a price: digits and a point');
  assert.equal(await mode('lat'), null, 'a latitude may be below 0: the usual keys');
}));

/* ------------------------------------------------------------------ finding and reading */

test('The finder knows the words for backups, tyre pressure and Help', RUN, () => withPage(DESKTOP, async ({ page }) => {
  await open(page, '/places', 'places');
  await page.locator('.finder-btn').click();
  const box = page.locator('.menu-panel input');
  const found = () => page.$$eval('.menu-panel .menu-item', (l) => l.map((e) => e.id.replace('menu-', '')));
  assert.equal((await found()).includes('help'), false, 'with nothing typed Help is not listed');
  for (const [typed, want] of [['backup', 'settings-server'], ['tyre pressure', 'settings-cars'], ['faq', 'help'], ['teslafi', 'import']]) {
    await box.fill(typed);
    assert.ok((await found()).includes(want), `${typed}: ${await found()}`);
  }
  await box.fill('faq');
  await page.keyboard.press('Enter');
  await ready(page, 'help');
}));

test('A list\'s longer explanation opens under its note on a phone, and is the hover title on a computer', RUN, async () => {
  for (const [size, folds] of [[PHONE, 1], [DESKTOP, 0]]) {
    await withPage(size, async ({ page }) => {
      await open(page, '/cars/c1/drives', 'drives');
      await page.locator('.tbl-note[title]').first().waitFor({ state: 'attached', timeout: 15000 });
      const fold = page.locator('details.tbl-more', { hasText: 'More about this list' });
      assert.equal(await fold.count(), folds);
      if (!folds) return;
      const words = fold.locator('p');
      assert.equal(await words.isVisible(), false, 'closed at first');
      await fold.locator('summary').click();
      assert.equal(await words.isVisible(), true);
      assert.equal(await words.textContent(), await page.locator('.tbl-note[title]').first().getAttribute('title'));
    });
  }
});

test('Timeline: many stretches with two sources are told in one sentence, and its notes are folded on a phone', RUN, async () => {
  const H = 3600e3;
  for (const [size, folds] of [[PHONE, 1], [DESKTOP, 0]]) {
    await withPage(size, async ({ page }) => {
      // (by the server's clock, which stands still)
      const end = (await (await page.request.get(`${server.origin}/api/v1/cars/c1/drives?limit=1`)).json()).items[0].start_ms;
      const items = Array.from({ length: 8 }, (_, i) => ({ start_ms: end - (i * 3 + 2) * H, end_ms: end - i * 3 * H, ...(i ? { kind: 'live', shown_source: 'live' } : { kind: 'imports', shown_source: 'import:teslamate' }) }));
      await page.route((u) => u.pathname === '/api/v1/cars/c1/overlaps', (r) => r.fulfill({ json: { items } }));
      await open(page, '/cars/c1/timeline?preset=all', 'timeline');
      const told = page.locator('.tl-legend-note.warn');
      await told.waitFor({ timeout: 15000 });
      assert.match(await told.innerText(), /^\s*8 stretches have two histories: live data is shown in 7, imported history in 1\. Choose which side in Import\.$/);
      const times = page.locator('.tl-two details');
      assert.equal(await times.locator('li').first().isVisible(), false);
      await times.locator('summary').click();
      assert.equal(await times.locator('li').filter({ visible: true }).count(), 8);
      const fold = page.locator('.tl-rows details.tl-notes', { hasText: 'More about this list' }), how = page.locator('.tl-legend-note', { hasText: 'A time opens that span' });
      assert.equal(await fold.count(), folds);
      assert.equal(await how.isVisible(), !folds);
      if (!folds) return;
      await fold.locator('summary').click();
      assert.equal(await how.isVisible(), true);
    });
  }
});

/* ------------------------------------------------------------------ where a link lands */

test('Each notice about the server opens the panel it is about', RUN, async () => {
  const WHERE = { certificate_expiring: 'certificate', key_file_open: 'certificate', key_file_with_data: 'certificate', recovery_key_unsaved: 'certificate', data_damaged: 'full-rebuild', data_repaired: 'full-rebuild', rebuild_failed: 'full-rebuild' };
  for (const [code, id] of Object.entries(WHERE)) {
    await withPage(DESKTOP, async ({ page }) => {
      await page.route((u) => u.pathname === '/api/v1/notices', (r) => r.fulfill({ json: { items: [{ code, level: 'warning', message: 'Made up.', since_ms: 1780000000000, fix_link: '/settings/server' }] } }));
      await open(page, '/places', 'places');
      const link = page.locator(`.notice[data-code="${code}"] a`);
      await link.waitFor({ timeout: 15000 });
      assert.equal(await link.getAttribute('href'), `/settings/server#${id}`);
      await link.click();
      await ready(page, 'settings-server');
      await landed(page, `#${id}`);
    });
  }
});

test('"Change your password" opens the person\'s own sessions, for an admin and for an account that only watches', RUN, async () => {
  const watch = await devServer(['--role', 'watch']);
  try {
    for (const origin of [server.origin, watch.origin]) {
      await withPage(DESKTOP, async ({ page }) => {
        await open(page, '/places', 'places', origin);
        await page.locator('.account-name').first().click();
        await page.locator('.account-menu a', { hasText: 'Change your password' }).click();
        await ready(page, 'settings-server');
        await landed(page, '#sessions');
        assert.equal(await page.locator('#sessions.ss-sessions').count(), 1);
      });
    }
  } finally { await watch.stop(); }
});

test('Import has one trail: the top bar\'s on a computer, its own on a phone', RUN, async () => {
  for (const [size, own] of [[DESKTOP, false], [PHONE, true]]) {
    await withPage(size, async ({ page }) => {
      await open(page, '/settings/import', 'import');
      assert.equal(await page.locator('.im-trail').isVisible(), own);
      assert.equal(await page.locator('.crumbs').isVisible(), !own);
      assert.equal(await page.locator('.im-trail', { hasText: 'All cars' }).count(), 0);
    });
  }
});

test('Efficiency on a phone: a group\'s drives come into view, Close goes back to the group, and a load scrolls nowhere', RUN, () => withPage(PHONE, async ({ page }) => {
  await open(page, '/cars/c1/efficiency?preset=30d', 'efficiency');
  const btn = page.locator('.ef-bytemp-tbl tbody button[data-group]').first();
  await btn.waitFor({ timeout: 30000 });
  const group = await btn.getAttribute('data-group');
  await btn.click();
  await page.locator('.ef-group tbody tr').first().waitFor({ timeout: 30000 });
  await landed(page, '#ef-group');
  await page.locator('.ef-group button[title="Close this list"]').click();
  await page.waitForFunction((g) => {
    const e = document.querySelector(`.ef-bytemp-tbl [data-group="${g}"]`), r = e?.getBoundingClientRect();
    return r && r.top > 0 && r.bottom < window.innerHeight && document.activeElement === e;
  }, group, { timeout: 5000 });
  assert.equal(await page.locator('.ef-group').count(), 0);

  await open(page, `/cars/c1/efficiency?preset=30d&group=${encodeURIComponent(group)}`, 'efficiency');
  await page.locator('.ef-group tbody tr').first().waitFor({ timeout: 30000 });
  assert.equal(await page.evaluate(() => window.scrollY), 0, 'opened by its address the page stays at its top');
}));

test('Data health: a problem that is put right further down has a button that goes there', RUN, () => withPage(PHONE, async ({ page }) => {
  await answered(page, '/api/v1/cars/c1/health', (b) => {
    b.healthy = false;
    b.reasons = ['logs_missing'];
    b.missing_logs = { ...b.missing_logs, count: 3 };
  });
  await open(page, '/cars/c1/health', 'health');
  await page.locator('.hl-fix', { hasText: 'Logs missing on the server' }).getByRole('button', { name: 'Show it' }).click();
  await landed(page, '#missing-logs');
}));

test('The storage chart\'s 0 and its first date stand apart', RUN, () => withPage(DESKTOP, async ({ page }) => {
  await open(page, '/system', 'health');
  await page.waitForFunction(() => document.querySelector('.hl-growth')?.__smPlot?.u, null, { timeout: 20000 });
  const gap = await page.evaluate(() => document.querySelector('.hl-growth').__smPlot.u.axes[0].gap);
  const px = await page.evaluate(() => parseFloat(getComputedStyle(document.documentElement).fontSize));
  assert.ok(gap >= (7 / 16) * px, `${gap} px between the plot and the dates`);
}));

/* ------------------------------------------------------------------ Tesla's sign-in */

test('"Sign in at Tesla again" is there only when Tesla stopped taking the account, and keeps it', RUN, () => withPage(DESKTOP, async ({ page }) => {
  let stopped = false;
  await answered(page, '/api/v1/integrations/tesla/accounts', (b) => {
    for (const a of b.items) if (a.id === 'ta1') Object.assign(a, { label: 'Comet\'s account', status: stopped ? 'sign_in_needed' : 'ok', paused: false });
  });
  const at = `${server.origin}/settings/integrations?conn=${encodeURIComponent('tesla:ta1')}`;
  const again = page.locator('#si-conn .cd-config .cd-actions button', { hasText: 'Sign in at Tesla again' });
  const token = page.locator('#si-conn .cd-config .cd-actions button', { hasText: 'Replace token' });
  await page.goto(at);
  await token.waitFor({ timeout: 30000 });
  assert.equal(await again.count(), 0, 'not while it is read');

  stopped = true;
  await page.goto(at);
  await again.waitFor({ timeout: 30000 });
  assert.match(await page.locator('#si-conn .cd-config .cd-actions button').first().innerText(), /Sign in at Tesla again/);
  // the sign-in is made up: it starts on the dev server, and its end is answered here as the server does for this account
  const sent = [];
  await page.route(/\/api\/v1\/integrations\/tesla\/sign-in\/[^/]+$/, async (route) => {
    sent.push(route.request().postDataJSON());
    stopped = false;
    await route.fulfill({ json: { id: 'ta1', label: 'Comet\'s account', status: 'checking', version: 2 } });
  });
  await again.click();
  const dialog = page.locator('dialog[open]');
  await dialog.locator('[name="pasted_url"]').fill('tesla://auth/callback?code=made-up&state=made-up');
  assert.equal(await dialog.locator('[name="label"]').count(), 0, 'its name is not asked again');
  await dialog.locator('input[name="password"]').fill('sentry-mate-dev');
  await dialog.locator('button[type="submit"]').click();
  await page.getByText('Comet\'s account is signed in again.').first().waitFor({ timeout: 15000 });
  assert.equal(sent[0].label, 'Comet\'s account');
  assert.equal(await page.getByText(/Match its cars below/).count(), 0);
}));
