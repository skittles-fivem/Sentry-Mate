// The address of this server to enter on another device (core/address.js), on the places that give one: the Sentry
// USB's broker on Controls: Car control (of a car paired before, too), the built-in broker's settings to paste, a new
// upload token, Upload to on Settings: Server, the Stream Deck link and the end of a move. Opened straight at the
// server: the address it was opened at, never the certificate's first name (it can be an old one). Through a proxy (one
// that says so, or not), over a VPN, on the server itself, or for the upload port of a server whose web port is mapped:
// none until one is chosen, and the choice is kept for the next place. In Chromium on the dev server with made-up data, a made-up host name resolved to it.
// Run: node --test ui/tools/address-to-enter.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

function devServer(extra) {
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

const ROW = (label) => `.mb-paste-row:has(.mb-paste-label:text-is("${label}"))`;

async function pairing(page, origin) {
  await page.goto(`${origin}/settings/car-control?car=c1`);
  await page.getByText('What the Sentry USB has from here').click();
  await page.locator(ROW('Broker URL')).waitFor();
  return page.locator(ROW('Broker URL'));
}
async function token(page, origin) {
  await page.goto(`${origin}/settings/cars?car=c1`);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-cars', null, { timeout: 30000 });
  await page.getByRole('button', { name: /token/i }).filter({ hasNotText: /revoke/i }).first().click();
  await page.locator('dialog[open] .addr').waitFor();
  return page.locator('dialog[open] input[aria-label="Server address"]');
}
async function deck(page, origin) {
  await page.goto(`${origin}/settings/integrations?tab=details`);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-integrations', null, { timeout: 30000 });
  await page.locator('#stream-deck').getByRole('button', { name: /^(Make a link|New link)$/ }).click();
  for (const box of await page.locator('dialog[open] .sd-car input').all()) await box.check();
  await page.locator('dialog[open] input[type="password"]').fill('sentry-mate-dev');
  await page.locator('dialog[open] button[type="submit"]').click();
  await page.locator('dialog[open] .addr').waitFor();
  return page.locator('dialog[open] input[aria-label="The Stream Deck link"]');
}
/** Another page of the same visit, without loading the pages again. */
async function goOn(page, to) {
  await page.evaluate((x) => { history.pushState({}, '', `/settings/${x}`); dispatchEvent(new PopStateEvent('popstate')); }, to);
  await page.waitForFunction((x) => document.documentElement.dataset.ready === `settings-${x}`, to, { timeout: 30000 });
}

let served = null;   // the dev server's own address (Node does not know the mapped names)
/** GET /network as a server would answer it that a browser reached straight, with `change` on top. */
async function network(page, change) {
  await page.route('**/api/v1/network', async (route) => {
    const headers = { ...route.request().headers() };
    delete headers['if-none-match'];
    const host = new URL(route.request().url()).host;
    const res = await route.fetch({ headers, url: `${served}/api/v1/network` });
    const d = await res.json();
    d.reached = { host, proxied: false, http2: true };
    change(d, host);
    await route.fulfill({ response: res, json: d });
  });
}
/** The web port inside is the page's own: nothing is mapped. */
const unmapped = (d, host) => { d.inbound = [{ purpose: 'web', port: Number(host.split(':').pop()) }, { purpose: 'upload', port: 10100 }]; };

test('the address to enter on another device', { skip: !playwright && 'Playwright is not installed', timeout: 300000 }, async (t) => {
  const browser = await playwright.chromium.launch({
    args: ['--host-resolver-rules=MAP opened-at.example 127.0.0.1, MAP 192.0.2.3 127.0.0.1, MAP nas.tail1234.ts.net 127.0.0.1'] });
  const server = await devServer(['--carlink-login']);
  served = server.origin;
  const port = new URL(server.origin).port, origin = `http://opened-at.example:${port}`;
  const errors = [];
  const open = async (change = null, opts = {}) => {
    const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, ...opts });
    const page = await context.newPage();
    page.on('pageerror', (e) => errors.push(e.message));
    if (change) await network(page, change);
    return page;
  };
  const choices = (page) => page.locator('.addr-choices .mono').allInnerTexts();
  try {
    await t.test('opened straight at the server: that address, the certificate\'s only offered as maybe old', async () => {
      // an app's own port on an address the certificate doesn't name (it has an old one)
      const at = `http://192.0.2.3:${port}`;
      const page = await open((d, host) => { unmapped(d, host); d.certificate.names = ['localhost', '192.0.2.57']; d.upload_address = 'https://192.0.2.57:10100/api/can/logs'; });
      const row = await pairing(page, at);
      assert.match(await row.innerText(), new RegExp(`mqtts://192\\.0\\.2\\.3:${port}(\\s|$)`));
      assert.equal(await page.locator('.addr-pick').isVisible(), false, 'nothing is asked');
      await page.locator('.addr').getByRole('button', { name: 'Use another address' }).click();
      assert.deepEqual(await choices(page), ['192.0.2.57'], 'the old one, on the same port');
      assert.match(await page.locator('.addr-choices .btn').innerText(), /may be an old address/);
      const field = await token(page, at);
      assert.equal(await field.inputValue(), 'https://192.0.2.3:10100/api/can/logs');
      const dialog = page.locator('dialog[open]');
      assert.match(await dialog.innerText(), /Port 10100 is the upload port inside the server, and this page can’t check it/, 'never a port given without a word');
      const input = dialog.locator('input[name="address_upload"]');
      assert.ok(await input.isVisible(), 'only assumed: there to be changed');
      await input.fill('192.0.2.8:700');
      assert.equal(await field.inputValue(), 'https://192.0.2.8:700/api/can/logs');
      await input.fill('https://opened-at.example:600/settings');
      assert.equal(await field.inputValue(), 'https://opened-at.example:10100/api/can/logs', 'the pages\' port is not the upload one');
      for (const [typed, want] of [['https://192.0.2.8:10200', 'https://192.0.2.8:10200'], [`https://192.0.2.8:${port}`, 'https://192.0.2.8:10100'], ['https://192.0.2.8', 'https://192.0.2.8:10100']]) {
        await input.fill(typed);
        assert.equal(await field.inputValue(), `${want}/api/can/logs`, `${typed}: a port typed on purpose stays, the pages' own does not`);
      }
      await input.fill('https://up.example/api/can/logs');
      assert.equal(await field.inputValue(), 'https://up.example:443/api/can/logs', 'a whole upload address, as it is');
      for (const bad of ['localhost', '192.0.2', '192.0.2.300']) {
        await input.fill(bad);
        assert.equal(await field.count(), 0, `never ${bad}`);
      }
      await input.blur();
      assert.match(await dialog.locator('.addr .form-error').innerText(), /not a name or address/);
    });
    await t.test('a mapped web port: it is given, and the upload port is asked for', async () => {
      const page = await open();
      const row = await pairing(page, origin);
      assert.match(await row.innerText(), new RegExp(`mqtts://opened-at\\.example:${port}(\\s|$)`));
      const field = await token(page, origin);
      const dialog = page.locator('dialog[open]');
      assert.equal(await field.count(), 0);
      assert.match(await dialog.locator('.addr-pick').innerText(), /upload port \(10100 inside\) probably is too/);
      assert.equal((await choices(page))[0], 'opened-at.example:10100');
      const input = dialog.locator('input[name="address_upload"]');
      await input.pressSequentially('192.0.2.8');
      assert.equal(await field.count(), 0, 'no port, no address');
      await input.blur();
      assert.match(await dialog.locator('.addr .form-error').innerText(), /Add the port/);
      await input.focus();
      await input.press('End');
      await input.pressSequentially(':10200');
      assert.equal(await input.inputValue(), '192.0.2.8:10200');
      assert.ok(await input.evaluate((e) => e === document.activeElement), 'the field keeps the focus while typing');
      assert.equal(await field.inputValue(), 'https://192.0.2.8:10200/api/can/logs');
    });
    await t.test('through a proxy: asked, and a choice kept for the next place', async () => {
      const page = await open(null, { extraHTTPHeaders: { 'X-Forwarded-For': '192.0.2.99' } });
      const row = await pairing(page, origin);
      assert.doesNotMatch(await row.innerText(), /mqtts:/);
      assert.match(await page.locator('.addr-pick').innerText(), /through a proxy/);
      const first = page.locator('.addr-choices .btn').first();
      const host = await first.locator('.mono').innerText();
      await first.click();
      assert.ok((await row.innerText()).includes(`mqtts://${host}:443`), await row.innerText());
      await page.locator('input[name="address_web"]').fill('192.0.2.8');
      assert.match(await row.innerText(), /mqtts:\/\/192\.0\.2\.8:443/);
      assert.match(await page.locator('.addr-side').innerText(), /Port 443 is the web port inside the server/);
      await goOn(page, 'server');
      assert.equal(await page.locator('.ss-upaddr .ss-address').innerText(), 'https://192.0.2.8:10100/api/can/logs');
      assert.equal(await page.locator('input[name="address_upload"]').inputValue(), '192.0.2.8', 'there to be changed');
    });
    for (const [what, at, change, words] of [
      ['a proxy that says nothing (HTTP/1.1)', origin, (d, host) => { unmapped(d, host); d.reached.http2 = false; }, /can’t tell whether/],
      ['over a VPN', `http://nas.tail1234.ts.net:${port}`, unmapped, /over a VPN/],
      ['on the server itself', server.origin, unmapped, /on the server itself/],
      ['a server that does not say how it was reached', origin, (d) => { delete d.reached; }, /can’t tell whether/],
    ]) {
      await t.test(`${what}: asked`, async () => {
        const page = await open(change);
        const row = await pairing(page, at);
        assert.doesNotMatch(await row.innerText(), /mqtts:/);
        assert.match(await page.locator('.addr-pick').innerText(), words);
        const field = await token(page, at);
        assert.equal(await field.count(), 0);
        assert.match(await page.locator('dialog[open] .addr-pick').innerText(), words);
      });
    }
    await t.test('Settings: Server, Upload to', async () => {
      const page = await open(unmapped);
      const go = async (at) => {
        await page.goto(`${at}/settings/server`);
        await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-server', null, { timeout: 30000 });
      };
      await go(origin);
      assert.deepEqual(await page.locator('.ss-upaddr .ss-address').allInnerTexts(), ['https://opened-at.example:10100/api/can/logs']);
      await go(server.origin);
      assert.equal(await page.locator('.ss-upaddr').count(), 0);
      assert.match(await page.locator('.ss-cert .addr-pick').innerText(), /on the server itself/);
    });
    await t.test('the Stream Deck link: with the page\'s address, or this computer\'s own when it is chosen', async () => {
      const page = await open();
      let link = await deck(page, origin);
      assert.ok((await link.inputValue()).startsWith(`${origin.replace('http:', 'https:')}/`), await link.inputValue());
      link = await deck(page, server.origin);
      assert.equal(await link.count(), 0, 'on the server itself: asked');
      const own = page.locator('dialog[open] .addr-choices .btn').first();
      assert.match(await own.innerText(), /this computer itself/);
      await own.click();
      assert.ok((await link.inputValue()).startsWith(`https://127.0.0.1:${port}/`), await link.inputValue());
      // and it is never kept for a device of its own
      await page.keyboard.press('Escape');
      await page.locator('dialog[open]').waitFor({ state: 'detached' });
      await goOn(page, 'server');
      assert.equal(await page.locator('.ss-upaddr').count(), 0);
      assert.equal(await page.locator('input[name="address_upload"]').inputValue(), '');
    });
    await t.test('the built-in broker\'s settings to paste', async () => {
      const page = await open();
      await page.goto(`${origin}/settings/integrations?conn=mqtt_broker`);
      await page.locator('#mqtt-broker-paste').waitFor();
      const text = await page.locator('#mqtt-broker-paste').innerText();
      assert.ok(text.includes(`ssl://opened-at.example:${port}`) && text.includes(`mqtts://opened-at.example:${port}`), text);
    });
    await t.test('a finished restore: nobody is signed in, so it is asked, and what is typed stays', async () => {
      const page = await open();
      const job = { kind: 'move_here', state: 'done', from: '192.0.2.57', started_ms: 1, progress: null, log: [],
        result: { kind: 'move', from: '192.0.2.57', accounts: 2, cars: 1, at_ms: 2, same_machine: false, cert_sha256: 'AA:BB' } };
      let asked = 0;
      await page.route('**/api/v1/setup', (route) => route.fulfill({ json: { needs_setup: true, claimed: true, state: 'done', job } }));
      await page.route('**/api/v1/setup/job', (route) => { asked++; return route.fulfill({ json: job }); });
      await page.goto(`${origin}/setup`);
      const input = page.locator('input[name="address_upload"]');
      await input.waitFor();
      assert.doesNotMatch(await page.locator('.su-result').innerText(), /https:\/\//);
      assert.equal((await choices(page))[0], 'opened-at.example');
      await input.pressSequentially('192.0.2');
      const n = asked;
      while (asked < n + 2) await page.waitForTimeout(200);
      assert.ok(await input.evaluate((e) => e === document.activeElement), 'the field keeps the focus while the job is followed');
      await input.pressSequentially('.8');
      assert.match(await page.locator('.su-result').innerText(), /https:\/\/192\.0\.2\.8:10100\/api\/can\/logs/);
    });
    assert.deepEqual(errors, []);
  } finally { await server.stop(); await browser.close(); }
});
