// Settings: Cars and the dialogs that ask for a password, in Chromium on the dev API server (admin), with the
// answers slowed or broken by the test:
//   - the keyboard focus stays on a control after a change is saved on a car's page (the page is drawn again);
//   - "Make upload token" pressed twice makes one token and shows one "shown once" dialog (a car's page and the list);
//   - "Prefer this key" and "Mark as sold" pressed twice send one request each, and a place's Delete asks once;
//   - a dialog whose request runs stays open (Esc, Cancel and the close button do nothing) until the answer is in,
//     so its result (a new recovery key, a Tesla account added) is never lost; when its page is left it goes, and the
//     new recovery key is shown all the same;
//   - a save that fails (500, offline, 422) puts the field back to the saved value; a 422 keeps its message;
//   - "Uploading" and "Last upload" are said of the car's own logs, never of a Tesla API answer;
//   - after "Mark as sold" the car's live stream switches are the server's; a price per kWh in yen can be typed.
// Run: node --test ui/tools/settings_cars_saves.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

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

const wait = (ms) => new Promise((r) => setTimeout(r, ms));

// A fresh page on the dev server; `posts` lists the writes (method, path and body) the page sent.
async function open(browser, server, url, { slow = 0 } = {}) {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  const page = await context.newPage();
  const errors = [], posts = [];
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('request', (r) => { if (r.url().includes('/api/') && r.method() !== 'GET') posts.push(`${r.method()} ${new URL(r.url()).pathname} ${r.postData() || ''}`.trim()); });
  if (slow) {
    await page.route('**/api/v1/**', async (route) => {
      if (route.request().method() !== 'GET') await wait(slow);
      await route.continue();
    });
  }
  await page.goto(server.origin + url);
  await page.waitForFunction(() => /^settings-/.test(document.documentElement.dataset.ready || ''), null, { timeout: 30000 });
  return { page, context, errors, posts };
}
const count = (posts, re) => posts.filter((p) => re.test(p)).length;
const active = (page) => page.evaluate(() => { const a = document.activeElement; return a && a !== document.body ? `${a.tagName}${a.name ? `[${a.name}]` : ''}` : 'BODY'; });
const dialogs = (page) => page.locator('dialog[open]').count();

async function withServer(fn, extra = []) {
  const browser = await playwright.chromium.launch();
  const server = await devServer(extra);
  try { await fn(browser, server); } finally { await browser.close(); await server.stop(); }
}

const skip = !playwright && 'Playwright is not installed';

test('a car\'s page: the keyboard focus stays after a change is saved', { skip, timeout: 120000 }, async () => {
  await withServer(async (browser, server) => {
    const { page, context, errors, posts } = await open(browser, server, '/settings/cars/c1');
    const tz = page.locator('input[name="sc-tz"]');
    await tz.focus();
    await tz.fill('Europe/Amsterdam');
    await page.keyboard.press('Tab');
    await page.waitForFunction(() => /Time zone saved/.test(document.body.innerText), null, { timeout: 10000 });
    await wait(300);
    assert.equal(count(posts, /PATCH .*\/cars\/c1 /), 1, posts.join('\n'));
    assert.notEqual(await active(page), 'BODY', 'the focus is on a control after the page was drawn again');
    await page.keyboard.press('Tab');
    assert.notEqual(await active(page), 'BODY', 'Tab goes on from where it was');
    assert.deepEqual(errors, []);
    await context.close();
  });
});

test('Make upload token pressed twice makes one token and shows one dialog', { skip, timeout: 120000 }, async () => {
  await withServer(async (browser, server) => {
    for (const url of ['/settings/cars/c1', '/settings/cars']) {
      const { page, context, errors, posts } = await open(browser, server, url, { slow: 600 });
      await page.locator('button:has-text("Make upload token")').first().dblclick();
      await wait(2500);
      assert.equal(count(posts, /POST .*upload-tokens/), 1, `${url}: ${posts.join('\n')}`);
      assert.equal(await dialogs(page), 1, `${url}: one dialog`);
      await page.keyboard.press('Escape');
      await wait(300);
      assert.equal(await page.locator('dialog').count(), 0, `${url}: one Esc closes it`);
      assert.deepEqual(errors, []);
      await context.close();
    }
  });
});

test('Prefer this key and Mark as sold pressed twice send one request each', { skip, timeout: 120000 }, async () => {
  await withServer(async (browser, server) => {
    const { page, context, errors, posts } = await open(browser, server, '/settings/cars/c1', { slow: 600 });
    const prefer = page.locator('button:has-text("Prefer this key")').first();
    assert.ok(await prefer.count(), 'the car has a key that is not preferred');
    await prefer.dblclick();
    await wait(2500);
    assert.equal(count(posts, /PATCH .*can-keys/), 1, posts.join('\n'));
    const n = posts.length;
    await page.locator('button:has-text("Mark as sold")').dblclick();
    await wait(2500);
    assert.equal(count(posts.slice(n), /PATCH .*\/cars\/c1 /), 1, posts.slice(n).join('\n'));
    assert.deepEqual(errors, []);
    await context.close();
  });
});

test('Delete pressed twice on the list of places asks once', { skip, timeout: 120000 }, async () => {
  await withServer(async (browser, server) => {
    const { page, context, errors, posts } = await open(browser, server, '/settings/display', { slow: 600 });
    await page.goto(`${server.origin}/places`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'places', null, { timeout: 30000 });
    posts.length = 0;
    await page.locator('main button[aria-label^="Delete "]').first().dblclick();
    await wait(2500);
    assert.equal(count(posts, /POST .*\/places\/preview/), 1, posts.join('\n'));
    assert.equal(await dialogs(page), 1);
    assert.deepEqual(errors, []);
    await context.close();
  });
});

test('a dialog whose request runs stays open: a new recovery key is not lost', { skip, timeout: 120000 }, async () => {
  await withServer(async (browser, server) => {
    const { page, context, errors } = await open(browser, server, '/settings/server', { slow: 2500 });
    await page.click('button:has-text("Make a new recovery key")');
    await page.fill('dialog input[name=password]', 'sentry-mate-dev');
    await page.keyboard.press('Enter');
    await wait(400);
    assert.equal(await page.locator('dialog button[type=submit]').getAttribute('aria-busy'), 'true');
    // three times: a browser holds a cancel back only once between two gestures
    for (let i = 0; i < 3; i++) { await page.keyboard.press('Escape'); await wait(100); }
    assert.equal(await dialogs(page), 1, 'Esc does nothing while the request runs');
    assert.ok(await page.locator('dialog button:has-text("Cancel")').isDisabled(), 'Cancel is disabled');
    assert.ok(await page.locator('dialog button[aria-label="Close"]').isDisabled(), 'the close button is disabled');
    await page.waitForFunction(() => document.querySelector('dialog .mv-key'), null, { timeout: 15000 });
    assert.deepEqual(errors, []);
    await context.close();
  });
});

test('a dialog whose request runs goes with its page: the new recovery key is still shown', { skip, timeout: 120000 }, async () => {
  await withServer(async (browser, server) => {
    const { page, context, errors } = await open(browser, server, '/settings/server');
    let go;
    const held = new Promise((r) => { go = r; });
    await page.route('**/api/v1/system/recovery-key/new', async (route) => { await held; await route.continue(); });
    await page.click('button:has-text("Make a new recovery key")');
    await page.fill('dialog input[name=password]', 'sentry-mate-dev');
    const sent = page.waitForRequest('**/api/v1/system/recovery-key/new');
    await page.keyboard.press('Enter');
    await sent;
    await page.evaluate(async () => { (await import('/shared/state.js')).navigate('/help'); });
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'help', null, { timeout: 30000 });
    assert.equal(await dialogs(page), 0, 'the next page can be used');
    go();
    // the old key stopped working, so the new one is not lost with the page
    await page.waitForSelector('dialog[open] .mv-key', { timeout: 15000 });
    await page.click('dialog[open] .dialog-actions button:has-text("Close")');
    await page.waitForFunction(() => !document.querySelector('dialog[open]'), null, { timeout: 10000 });
    assert.deepEqual(errors, []);
    await context.close();
  });
});

test('adding a Tesla account: Esc while it runs does not lose the answer', { skip, timeout: 120000 }, async () => {
  await withServer(async (browser, server) => {
    const { page, context, errors } = await open(browser, server, '/settings/integrations?add=tesla');
    await page.waitForSelector('button:has-text("Paste a refresh token")');
    await page.route('**/api/v1/**/tesla/accounts', async (route) => { if (route.request().method() === 'POST') await wait(1500); await route.continue(); });
    await page.click('button:has-text("Paste a refresh token")');
    await page.fill('dialog textarea[name=refresh_token]', 'abc');
    await page.fill('dialog input[name=password]', 'sentry-mate-dev');
    await page.click('dialog button[type=submit]');
    await wait(300);
    await page.keyboard.press('Escape');
    // the answer is kept: the new account's own page opens
    await page.waitForFunction(() => /conn=tesla(%3A|:)/.test(location.search) && !document.querySelector('dialog[open]'), null, { timeout: 15000 });
    assert.deepEqual(errors, []);
    await context.close();
  });
});

test('a save that fails puts the field back to the saved value', { skip, timeout: 180000 }, async () => {
  await withServer(async (browser, server) => {
    const kinds = {
      500: (route) => route.fulfill({ status: 500, contentType: 'application/json', body: JSON.stringify({ error: { code: 'internal', message: 'Boom.' } }) }),
      offline: (route) => route.abort('internetdisconnected'),
      422: (route) => route.fulfill({ status: 422, contentType: 'application/json', body: JSON.stringify({ error: { code: 'invalid', message: 'bad', fields: { name: 'Name is taken.', time_zone: 'Not a zone.', capacity_new_kwh: 'Not that.' } } }) }),
    };
    for (const [kind, answer] of Object.entries(kinds)) {
      const { page, context, errors } = await open(browser, server, '/settings/cars/c1');
      await page.route('**/api/v1/cars/c1', (route) => (route.request().method() === 'PATCH' ? answer(route) : route.continue()));
      await page.route('**/api/v1/cars/c1/settings', (route) => (route.request().method() === 'PATCH' ? answer(route) : route.continue()));
      for (const [name, typed] of [['sc-name', 'Zed'], ['sc-tz', 'Europe/Paris'], ['sc-capacity_new_kwh', '77']]) {
        const input = page.locator(`input[name="${name}"]`);
        const saved = await input.inputValue();
        await input.fill(typed);
        await input.blur();
        await page.waitForFunction(([n, v]) => document.querySelector(`input[name="${n}"]`)?.value === v, [name, saved], { timeout: 5000 })
          .catch(() => assert.fail(`${kind}: ${name} still shows ${typed} instead of ${JSON.stringify(saved)}`));
        if (kind === '422') {
          const msg = await page.locator(`input[name="${name}"]`).evaluate((i) => i.closest('.form-row').querySelector('.form-error')?.textContent.trim() || '');
          assert.ok(msg, `422: ${name} keeps a message`);
        }
      }
      assert.deepEqual(errors.filter((e) => !/Failed to load resource|ERR_/.test(e)), []);
      await context.close();
    }
  });
});

// Before the page asks: the answer of GET `path` as `change` leaves it (whole each time, never a 304).
async function answered(page, pathname, change) {
  await page.route((u) => u.pathname === pathname, async (route) => {
    if (route.request().method() !== 'GET') { await route.continue(); return; }
    const { 'if-none-match': _, ...headers } = route.request().headers();
    const res = await route.fetch({ headers });
    const body = await res.json();
    change(body);
    const { etag: __, ...out } = res.headers();
    await route.fulfill({ status: 200, headers: out, json: body }).catch(() => {}); // (the page may have left it)
  });
}
const serverNow = async (page, server) => (await (await page.request.post(`${server.origin}/__dev/advance-clock`, { headers: { 'X-Sentry-Mate': '1' }, data: { ms: 1 } })).json()).now_ms;

test('Uploading and Last upload are said of the car\'s logs, not of an API answer', { skip, timeout: 180000 }, async () => {
  await withServer(async (browser, server) => {
    const MIN = 60000;
    // [when the newest log arrived (min ago, null: none came), the newest data of any input (min ago), stale, what the page says]
    const cases = [
      [3 * 1440, 1, false, /^Quiet: the last log arrived 3\s(d|days) ago/],
      [1, 300, true, /^Uploading: the last log arrived/],
      [null, 1, false, /^No log has arrived for this car yet/],
    ];
    for (const [log, any, stale, says] of cases) {
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: 'block' });
      const page = await context.newPage();
      const now = await serverNow(page, server);
      await answered(page, '/api/v1/cars/c1/health', (b) => { b.newest_log_ms = log == null ? null : now - log * MIN; b.last_upload_ms = now - MIN; });
      await answered(page, '/api/v1/cars/c1', (b) => { delete b.now.smo_received_ms; Object.assign(b.now, { received_ms: now - any * MIN, stale }); });
      await page.goto(`${server.origin}/settings/cars/c1`);
      await page.waitForSelector('.sc-outcome-head', { timeout: 30000 });
      assert.match(await page.locator('.sc-outcome-head').innerText(), says);
      await context.close();
    }
    // the list: the time of the car's own logs when the server gives it; without it the time shown is not called an upload
    for (const [given, says] of [[-3 * 1440 * MIN, /^3\s(d|days) ago$/], [null, /^Never$/], [undefined, /^Data /]]) {
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: 'block' });
      const page = await context.newPage();
      const now = await serverNow(page, server);
      await answered(page, '/api/v1/cars', (b) => {
        for (const c of b.items) {
          delete c.now.smo_received_ms;
          c.now.received_ms = now - MIN;
          if (given !== undefined) c.now.smo_received_ms = given === null ? null : now + given;
        }
      });
      await page.goto(`${server.origin}/settings/cars`);
      const cell = page.locator('td[data-label="Last upload"]').first();
      await cell.waitFor({ timeout: 30000 });
      assert.match((await cell.innerText()).trim(), says);
      await context.close();
    }
  });
});

test('Mark as sold: the live stream switches are read again with it', { skip, timeout: 120000 }, async () => {
  await withServer(async (browser, server) => {
    const { page, context, errors } = await open(browser, server, '/settings/cars/c1');
    const overview = page.locator('#live-overview input');
    assert.equal(await overview.isChecked(), true, 'on to begin with');
    await page.locator('button:has-text("Mark as sold")').click();
    await page.waitForFunction(() => /A sold car is not read, so its Overview shows no live stream/.test(document.querySelector('#live-overview')?.textContent || ''), null, { timeout: 10000 });
    assert.equal(await overview.isChecked(), false, 'the server turned the Overview switch off with the sale');
    await wait(3500); // (a poll of the stream)
    assert.doesNotMatch(await page.locator('#live-stream').innerText(), /Turned off elsewhere/);
    assert.deepEqual(errors, []);
    await context.close();
  }, ['--live-now', 'live']);
});

test('a default price per kWh in yen is sent, and a limit of the server is said under the field', { skip, timeout: 120000 }, async () => {
  await withServer(async (browser, server) => {
    const { page, context, errors } = await open(browser, server, '/settings/cars/c1');
    const sent = [];
    await page.route('**/api/v1/cars/c1/settings', async (route) => {
      if (route.request().method() !== 'PATCH') { await route.continue(); return; }
      sent.push(route.request().postDataJSON().default_price_per_kwh);
      await route.fulfill({ status: 422, contentType: 'application/json', body: JSON.stringify({ error: { code: 'invalid', message: 'bad', fields: { 'default_price_per_kwh.value': 'Must be between 0 and 100000.' } } }) });
    });
    await page.fill('input[name="sc-dp-value"]', '31');
    await page.fill('input[name="sc-dp-currency"]', 'jpy');
    await page.locator('.sc-price-acts button', { hasText: 'Save' }).click();
    await page.locator('.form-error', { hasText: 'Must be between 0 and 100000.' }).waitFor({ timeout: 10000 });
    assert.deepEqual(sent, [{ value: 31, currency: 'JPY' }]);
    assert.deepEqual(errors, []);
    await context.close();
  });
});

test('a reference value is read in the unit its field names, also once another tab changed the units', { skip, timeout: 120000 }, async () => {
  await withServer(async (browser, server) => {
    const { page, context, errors } = await open(browser, server, '/settings/cars/c1');
    const sent = [];
    await page.route('**/api/v1/cars/c1/settings', async (route) => {
      if (route.request().method() === 'PATCH') sent.push(route.request().postDataJSON().full_range_new_km);
      await route.continue();
    });
    const label = await page.evaluate(async () => {
      const units = await import('/shared/units.js');
      const input = document.querySelector('input[name="sc-full_range_new_km"]');
      const words = document.querySelector(`label[for="${input.id}"]`).textContent;
      units.setUnits({ distance: units.getUnits().distance === 'mi' ? 'km' : 'mi' });
      input.value = '300';
      input.dispatchEvent(new Event('change'));
      return words;
    });
    for (let i = 0; i < 50 && !sent.length; i++) await wait(100);
    assert.deepEqual(sent, [/\(mi\)/.test(label) ? 482.8 : 300], label);
    assert.deepEqual(errors, []);
    await context.close();
  });
});

test('a sold car is said to be sold, its date in words, and the words of the page fit it', { skip, timeout: 120000 }, async () => {
  await withServer(async (browser, server) => {
    const { page, context, errors } = await open(browser, server, '/settings/cars');
    const row = page.locator('main tr', { hasText: 'Ember' }).first();
    await row.waitFor();
    assert.doesNotMatch(await row.innerText(), /Parked|Asleep|Driving|Charging|Online/, 'no state of now for a sold car');
    // one field has a Save button, so the page does not say there is none
    assert.doesNotMatch(await page.locator('.saving-note').innerText(), /there is no Save button/);
    await context.close();

    const phone = await browser.newContext({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true });
    const p = await phone.newPage();
    await p.goto(`${server.origin}/settings/cars/c0`);
    await p.waitForFunction(() => /^settings-/.test(document.documentElement.dataset.ready || ''), null, { timeout: 30000 });
    const text = await p.locator('main').innerText();
    assert.match(text, /Sold on [A-Z][a-z]{2}, [A-Z][a-z]{2} \d{1,2}, \d{4}/);
    assert.doesNotMatch(text, /or press/, 'no key to press on a phone');
    assert.ok(await p.locator('main button', { hasText: /^Save$/ }).count() >= 1);
    assert.doesNotMatch(text, /there is no Save button/);
    await phone.close();
    assert.deepEqual(errors, []);
  });
});
