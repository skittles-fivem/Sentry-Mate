// Saves on Settings: Cars, Integrations (MQTT), Display, and Server and access, in Chromium on the dev API server:
//   - what is typed and not saved yet stays when another setting of the page is saved: a price, a free Supercharging
//     range that shares a day with another (with its reason), the MQTT user name and password;
//   - a refused software version says why, also when the page was drawn again while the server was still answering it;
//   - two changes made right after each other are both saved, the second with the version the first got back, never
//     refused as "someone else changed these settings" (the first save is held by the test until the second is made);
//   - both are saved too when the page is left in between, and one refused after that says so on the next page;
//   - signing out waits a moment for them; after that nothing that still waits is sent, and a note says so;
//   - the list of connections points to each one's page to remove it, not to a Remove that its rows do not have.
// Run: node --test ui/tools/settings-typed-text.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const skip = !playwright && 'Playwright is not installed';
const H = { 'X-Sentry-Mate': '1' };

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

/** Runs `body({ page, get, send, saves })` on a fresh dev server; `saves` lists the page's writes: body and status. */
async function withPage(body) {
  const browser = await playwright.chromium.launch();
  try {
    const server = await devServer();
    try {
      const page = await (await browser.newContext({ viewport: { width: 1440, height: 900 } })).newPage();
      const errors = [], saves = [];
      page.on('pageerror', (e) => errors.push(e.message));
      page.on('request', (r) => { if (['PUT', 'PATCH'].includes(r.method()) && /\/settings(\/mqtt)?$/.test(new URL(r.url()).pathname)) saves.push({ request: r, body: r.postDataJSON(), status: null }); });
      page.on('response', (r) => { const s = saves.find((x) => x.request === r.request()); if (s) s.status = r.status(); });
      const api = `${server.origin}/api/v1`;
      const get = async (u) => (await page.request.get(`${api}/${u}`, { headers: H })).json();
      const send = async (method, u, data) => {
        const r = await page.request.fetch(`${api}/${u}`, { method, headers: H, data });
        assert.equal(r.status(), 200, await r.text());
      };
      const open = async (url, id) => {
        await page.goto(server.origin + url);
        await page.waitForFunction((want) => document.documentElement.dataset.ready === want, id, { timeout: 30000 });
      };
      await body({ page, get, send, open, saves });
      assert.deepEqual(errors, []);
    } finally { await server.stop(); }
  } finally { await browser.close(); }
}

// marks an element, then waits until the page has drawn another in its place
const mark = (page, sel) => page.locator(sel).evaluate((el) => { el.dataset.before = ''; });
const drawnAgain = (page, sel) => page.waitForSelector(`${sel}:not([data-before])`, { state: 'attached', timeout: 15000 });

// holds the page's first write to `url`: `asked` resolves once it was sent, `go()` lets it through
async function holdFirst(page, url) {
  let go, said, first = true;
  const held = new Promise((r) => { go = r; });
  const asked = new Promise((r) => { said = r; });
  await page.route(url, async (route) => {
    if (route.request().method() !== 'GET' && first) { first = false; said(); await held; }
    await route.continue();
  });
  return { asked, go };
}
const leave = async (page) => {
  await page.evaluate(async () => { (await import('/shared/state.js')).navigate('/help'); });
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'help', null, { timeout: 30000 });
};
const answered = async (page, saves, n) => {
  for (let i = 0; i < 150 && !(saves.length >= n && saves.every((s) => s.status !== null)); i++) await page.waitForTimeout(100);
  assert.deepEqual(saves.map((s) => s.status), Array(n).fill(200));
};

test('a car\'s page: a typed price and a refused range stay when another setting is saved', { skip, timeout: 120000 }, async () => {
  await withPage(async ({ page, get, send, open, saves }) => {
    const { version } = await get('cars/c1/settings');
    await send('PATCH', 'cars/c1/settings', { version, free_supercharging: [{ from_date: '2026-01-01', to_date: null }] });
    await open('/settings/cars/c1', 'settings-cars');
    const price = page.locator('input[name="sc-dp-value"]');
    const day = page.getByLabel('Range 2: first day');
    const pct = 'input[name="sc-warranty_threshold_pct"]';

    await price.fill('0.21');
    await page.fill('input[name="sc-dp-currency"]', 'usd');
    await page.click('button:has-text("Add a free range")');
    await day.fill('2026-02-01');
    const reason = page.locator('.form-error', { hasText: 'share days' });
    await reason.waitFor({ timeout: 5000 });
    assert.equal(saves.length, 0, 'neither is saved');

    await mark(page, pct);
    await page.locator(pct).fill('75');
    await page.locator(pct).blur();
    await drawnAgain(page, pct);
    assert.equal(await page.locator(pct).inputValue(), '75');
    assert.equal(await price.inputValue(), '0.21');
    assert.equal(await day.inputValue(), '2026-02-01');
    assert.ok(await reason.isVisible(), 'the range still says why it was not saved');

    // the price's own button saves it, and the field then shows what is saved
    await mark(page, pct);
    await page.locator('.sc-price-acts button', { hasText: 'Save' }).click();
    await drawnAgain(page, pct);
    assert.equal((await get('cars/c1/settings')).default_price_per_kwh.value, 0.21);
    assert.equal(await price.inputValue(), '0.21');
    assert.equal(await page.inputValue('input[name="sc-dp-currency"]'), 'USD');
    assert.equal((await get('cars/c1/settings')).free_supercharging.length, 1, 'the range is still not saved');
  });
});

// a software version the server refuses, and its words under the field that is on the page
const VERSION = 'input[name="sc-sw"]';
const refused = async (page) => {
  await page.locator('.form-row', { has: page.locator(VERSION) }).locator('.form-error', { hasText: 'A version such as 2026.38.4.' }).waitFor({ timeout: 15000 });
  assert.equal(await page.locator(VERSION).getAttribute('aria-invalid'), 'true');
};

test('a car\'s page: a version refused after a drawing that waited for the typing says why', { skip, timeout: 120000 }, async () => {
  await withPage(async ({ page, get, open }) => {
    await open('/settings/cars/c1', 'settings-cars');
    const was = (await get('cars/c1/settings')).software_version_typed;
    const url = /\/api\/v1\/cars\/c1\/settings$/;
    const first = await holdFirst(page, url);
    const pct = page.locator('input[name="sc-warranty_threshold_pct"]');
    await pct.fill('75');
    await pct.blur();
    await first.asked;
    const second = await holdFirst(page, url);
    await page.fill(VERSION, 'v2026.38.4');
    await mark(page, VERSION);
    first.go();
    await page.locator('.flash-note', { hasText: 'saved.' }).waitFor({ timeout: 15000 });
    assert.equal(await page.locator(`${VERSION}[data-before]`).count(), 1, 'the drawing waits for the typing');
    await page.keyboard.press('Tab');
    await second.asked;
    await drawnAgain(page, VERSION);
    second.go();
    await refused(page);
    assert.equal((await get('cars/c1/settings')).software_version_typed, was, 'nothing is saved');
  });
});

test('a car\'s page: a version refused after the name was saved beside it says why', { skip, timeout: 120000 }, async () => {
  await withPage(async ({ page, open }) => {
    await open('/settings/cars/c1', 'settings-cars');
    const name = await holdFirst(page, /\/api\/v1\/cars\/c1$/);
    const version = await holdFirst(page, /\/api\/v1\/cars\/c1\/settings$/);
    await page.fill('input[name="sc-name"]', 'Made-up car');
    await page.fill(VERSION, 'v2026.38.4');
    await page.keyboard.press('Tab');
    await Promise.all([name.asked, version.asked]);
    await mark(page, VERSION);
    name.go();
    await drawnAgain(page, VERSION);
    version.go();
    await refused(page);

    // the reason stays when another setting is saved after it
    const pct = page.locator('input[name="sc-warranty_threshold_pct"]');
    await mark(page, VERSION);
    await pct.fill('75');
    await pct.blur();
    await drawnAgain(page, VERSION);
    await refused(page);

    // and goes once a version is saved
    await page.fill(VERSION, '2026.38.4');
    await mark(page, VERSION);
    await page.keyboard.press('Tab');
    await drawnAgain(page, VERSION);
    assert.equal(await page.inputValue(VERSION), '2026.38.4');
    assert.equal(await page.locator(VERSION).getAttribute('aria-invalid'), null);
  });
});

test('MQTT: a typed user name and password stay when a switch is saved', { skip, timeout: 120000 }, async () => {
  await withPage(async ({ page, get, open, saves }) => {
    await open('/settings/integrations?conn=mqtt&car=c1', 'settings-integrations');
    await page.click('.cd-published > summary'); // the topics' switch and text are folded away
    const was = (await get('settings/mqtt')).publish_location;
    const user = page.locator('#si-broker input[name="username"]'), pass = page.locator('#si-broker input[name="password"]');
    await user.fill('made-up-user');
    await pass.fill('made-up-pass-7');
    await mark(page, '#si-loc');
    await page.click('label[for="si-loc"]');
    // (the position is more than was published: the password is asked)
    await page.locator('dialog[open] input[type="password"]').fill('sentry-mate-dev');
    await page.locator('dialog[open] button[type="submit"]').click();
    await drawnAgain(page, '#si-loc');
    assert.equal((await get('settings/mqtt')).publish_location, !was);
    assert.equal(await user.inputValue(), 'made-up-user');
    assert.ok(await pass.inputValue() === 'made-up-pass-7', 'the password stays');

    // saved with its own button: both are sent, and the form is drawn from what is saved
    await page.click('#si-broker button[type="submit"]');
    await page.waitForFunction(() => document.querySelector('#si-broker input[name="password"]').value === '', null, { timeout: 15000 });
    const last = saves.at(-1);
    assert.equal(last.status, 200);
    assert.ok(last.body.username === 'made-up-user' && last.body.password === 'made-up-pass-7', 'the typed login is what was saved');
    assert.equal(await user.inputValue(), 'made-up-user');
  });
});

test('MQTT: a text and a switch changed right after each other are both saved', { skip, timeout: 120000 }, async () => {
  await withPage(async ({ page, get, send, open, saves }) => {
    // (the position published to begin with: turning it off asks for no password)
    const { password: _p, password_set: _s, ...cur } = await get('settings/mqtt');
    await send('PUT', 'settings/mqtt', { ...cur, publish_location: true, confirm_password: 'sentry-mate-dev' });
    await open('/settings/integrations?conn=mqtt&car=c1', 'settings-integrations');
    await page.click('.cd-published > summary'); // the topics' switch and text are folded away
    const was = await get('settings/mqtt');
    const first = await holdFirst(page, /\/api\/v1\/settings\/mqtt$/);
    await page.locator('input[name="no_place"]').fill('Somewhere');
    await page.click('label[for="si-loc"]'); // straight from the field
    await first.asked;
    first.go();
    await answered(page, saves, 2);
    assert.deepEqual(saves.map((s) => s.body.version), [was.version, was.version + 1]);
    const now = await get('settings/mqtt');
    assert.deepEqual([now.no_place_text, now.publish_location], ['Somewhere', !was.publish_location]);
  });
});

test('Display: two server defaults changed right after each other are both saved', { skip, timeout: 120000 }, async () => {
  await withPage(async ({ page, get, open, saves }) => {
    await open('/settings/display', 'settings-display');
    const was = await get('settings');
    const first = await holdFirst(page, /\/api\/v1\/settings$/);
    const other = (name) => page.locator(`[role="radiogroup"][aria-label="${name}"] button[aria-checked="false"]`);
    await other('Default distance').click();
    await other('Default temperature').click();
    await first.asked;
    first.go();
    await answered(page, saves, 2);
    assert.deepEqual(saves.map((s) => s.body.version), [was.version, was.version + 1]);
    const now = await get('settings');
    assert.notEqual(now.units.distance, was.units.distance);
    assert.notEqual(now.units.temperature, was.units.temperature);
    // the units they bring are in effect, and the page (built again for them) shows both
    await page.waitForFunction((want) => [['Default distance', want.distance], ['Default temperature', want.temperature]].every(([name, v]) =>
      document.querySelector(`[role="radiogroup"][aria-label="${name}"] button[aria-checked="true"]`)?.dataset.v === v), now.units, { timeout: 15000 });
  });
});

test('Display: two server defaults changed just before the page is left are both saved', { skip, timeout: 120000 }, async () => {
  await withPage(async ({ page, get, open, saves }) => {
    await open('/settings/display', 'settings-display');
    const was = await get('settings');
    const first = await holdFirst(page, /\/api\/v1\/settings$/);
    const other = (name) => page.locator(`[role="radiogroup"][aria-label="${name}"] button[aria-checked="false"]`);
    await other('Default distance').click();
    await other('Default temperature').click();
    await first.asked;
    await leave(page);
    first.go();
    await answered(page, saves, 2);
    const now = await get('settings');
    assert.notEqual(now.units.distance, was.units.distance);
    assert.notEqual(now.units.temperature, was.units.temperature);
  });
});

test('Display: a server default refused after the page was left says so on the next page', { skip, timeout: 120000 }, async () => {
  await withPage(async ({ page, open }) => {
    await open('/settings/display', 'settings-display');
    let go, said;
    const held = new Promise((r) => { go = r; }), asked = new Promise((r) => { said = r; });
    await page.route(/\/api\/v1\/settings$/, async (route) => {
      if (route.request().method() !== 'PATCH') { await route.continue(); return; }
      said();
      await held;
      await route.fulfill({ status: 422, json: { error: { code: 'invalid', message: 'Made up.' } } }).catch(() => {}); // (the page may have given it up)
    });
    await page.locator('[role="radiogroup"][aria-label="Default distance"] button[aria-checked="false"]').click();
    await asked;
    await leave(page);
    go();
    await page.locator('.flash-note', { hasText: /Your change on “.+” was not saved/ }).waitFor({ timeout: 15000 });
    assert.equal(await page.evaluate(() => document.documentElement.dataset.ready), 'help', 'the next page stays');
  });
});

// signs out as the account menu does; not waited for
const signOut = (page) => page.evaluate(() => {
  (async () => {
    await (await import('/core/session.js')).signOut();
    (await import('/shared/state.js')).navigate('/sign-in', { replace: true });
  })();
});
const twoDefaults = async (page) => {
  for (const name of ['Default distance', 'Default temperature']) await page.locator(`[role="radiogroup"][aria-label="${name}"] button[aria-checked="false"]`).first().click();
};

test('signing out right after two changes: both are saved first', { skip, timeout: 120000 }, async () => {
  await withPage(async ({ page, open, saves }) => {
    await open('/settings/display', 'settings-display');
    const first = await holdFirst(page, /\/api\/v1\/settings$/);
    await twoDefaults(page);
    await first.asked;
    await signOut(page);
    await page.waitForTimeout(500);
    first.go();
    await answered(page, saves, 2);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'sign-in', null, { timeout: 30000 });
  });
});

test('signing out while the server does not answer: the change that waits is not sent after it, and a note says so', { skip, timeout: 120000 }, async () => {
  await withPage(async ({ page, open, saves }) => {
    await open('/settings/display', 'settings-display');
    let go, said;
    const held = new Promise((r) => { go = r; }), asked = new Promise((r) => { said = r; });
    await page.route(/\/api\/v1\/settings$/, async (route) => {
      if (route.request().method() !== 'PATCH') { await route.continue(); return; }
      said();
      await held;
      await route.abort().catch(() => {}); // (the page gave it up)
    });
    await twoDefaults(page);
    await asked;
    await signOut(page);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'sign-in', null, { timeout: 30000 });
    await page.locator('.flash-note', { hasText: /You were signed out before your last change on “.+” was done/ }).waitFor({ timeout: 15000 });
    go();
    await page.waitForTimeout(1000);
    assert.equal(saves.length, 1);
  });
});

test('a car\'s page: two settings changed just before the page is left are both saved', { skip, timeout: 120000 }, async () => {
  await withPage(async ({ page, get, open, saves }) => {
    await open('/settings/cars/c1', 'settings-cars');
    const was = await get('cars/c1/settings');
    assert.ok(was.warranty_threshold_pct !== 75 && was.capacity_new_kwh !== 77);
    const first = await holdFirst(page, /\/api\/v1\/cars\/c1\/settings$/);
    for (const [name, v] of [['sc-warranty_threshold_pct', '75'], ['sc-capacity_new_kwh', '77']]) {
      await page.fill(`input[name="${name}"]`, v);
      await page.locator(`input[name="${name}"]`).blur();
    }
    await first.asked;
    await leave(page);
    first.go();
    await answered(page, saves, 2);
    assert.deepEqual(saves.map((s) => s.body.version), [was.version, was.version + 1]);
    const now = await get('cars/c1/settings');
    assert.deepEqual([now.warranty_threshold_pct, now.capacity_new_kwh], [75, 77]);
  });
});

test('MQTT: a text and a switch changed just before the page is left are both saved', { skip, timeout: 120000 }, async () => {
  await withPage(async ({ page, get, send, open, saves }) => {
    const { password: _p, password_set: _s, ...cur } = await get('settings/mqtt');
    await send('PUT', 'settings/mqtt', { ...cur, publish_location: true, confirm_password: 'sentry-mate-dev' });
    await open('/settings/integrations?conn=mqtt&car=c1', 'settings-integrations');
    await page.click('.cd-published > summary');
    const first = await holdFirst(page, /\/api\/v1\/settings\/mqtt$/);
    await page.locator('input[name="no_place"]').fill('Somewhere');
    await page.click('label[for="si-loc"]');
    await first.asked;
    await leave(page);
    first.go();
    await answered(page, saves, 2);
    const now = await get('settings/mqtt');
    assert.deepEqual([now.no_place_text, now.publish_location], ['Somewhere', false]);
  });
});

test('Server and access: two switches pressed right after each other are both saved', { skip, timeout: 120000 }, async () => {
  await withPage(async ({ page, get, open, saves }) => {
    await open('/settings/server', 'settings-server');
    const was = await get('settings');
    const first = await holdFirst(page, /\/api\/v1\/settings$/);
    await page.evaluate(() => { for (const id of ['ss-release', 'ss-fr-auto']) document.getElementById(id).click(); });
    await first.asked;
    first.go();
    await answered(page, saves, 2);
    assert.deepEqual(saves.map((s) => s.body.version), [was.version, was.version + 1]);
    const now = await get('settings');
    assert.deepEqual([now.release_check.enabled, now.full_rebuild.auto], [!was.release_check.enabled, !was.full_rebuild.auto]);
  });
});

test('the list of connections says where Remove is', { skip, timeout: 120000 }, async () => {
  await withPage(async ({ page, open }) => {
    await open('/settings/integrations?tab=details', 'settings-integrations');
    const text = await page.locator('#si-list').innerText();
    assert.match(text, /open one to change it, test it, pause it or remove it/);
    assert.doesNotMatch(text, /Remove on its row/);
  });
});
