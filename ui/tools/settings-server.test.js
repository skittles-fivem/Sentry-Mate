// Settings: Server and access in every built-in pack (Instrument; the others are archived), in Chromium on the dev API server, at phone size:
//   - the CAN Bridge upload address breaks only after a slash or a colon, never at the hyphen of a host name;
//   - the names in the certificate start with localhost, as the real server's do;
//   - the upload address is the one the page was opened at, with the certificate's names only offered as maybe old
//     (every other way to open it: address-to-enter.test.js), and the page says the CAN Bridge pins the SHA-256;
//   - the page says which names of the home network strangers can read in the certificate in use, and that a new one
//     leaves them out (and each device then needs the new fingerprint); every host name can be removed and saved;
//   - with the owner's own certificate (--own-certificate) the page offers no "Make a new certificate" (the server
//     refuses it there) and says how to change the files instead, also in the "certificate expires" row;
//   - nor to an admin of some cars, in the panel, beside a saved name or in Change names (it is every car's certificate).
// And its Storage panel in every built-in pack, at desktop size (admins only; folded to one line until opened, the
// address's #storage opens it):
//   - the categories of GET /system/storage/detail are grouped by kind, largest first, and the CAN logs group opens
//     to its categories by short name, largest first; with the total, the free space, what compaction saved and
//     its last pass, and the sentence that says compaction is lossless on hover (a title);
//   - "Compact now" posts, the progress shows (the step of three, days done of the total, what the pass freed so far,
//     the estimate and the last progress, read again every 2 s),
//     and when the pass ends the groups are drawn again (the day packs first) and a note says what was freed;
//   - a failed pass shows the server's error; a watch account gets no panel and asks for no detail;
//   - the reading stops when the page is left while a pass runs.
// And the trimming of old CAN logs in it: off at first; turning it on says that what is removed is gone for good and asks
// for the password (a wrong one keeps the dialog open, Cancel changes nothing); how it goes on shows by itself; fewer
// days ask again, more days and off do not; a wrong number of days is not sent; the logs list then says "Trimmed".
// Run: node --test ui/tools/settings-server.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const { BUILTIN_PACKS } = require('./builtin-packs');
const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

function devServer(pack, args = []) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', pack),
      '--port', '0', '--freeze-clock', ...args], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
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

async function openPage(browser, server) {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 }, deviceScaleFactor: 2 });
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.goto(`${server.origin}/settings/server`);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-server', null, { timeout: 30000 });
  // (opened on the server itself, so the upload address is asked for: one with a hyphen)
  await page.locator('input[name="address_upload"]').fill('sentry-mate-of-the-house.example:10100');
  return { page, context, errors };
}

// Where the upload address breaks: the character before each new line.
function breaksOf(page) {
  return page.evaluate(() => {
    const el = [...document.querySelectorAll('dt')].find((d) => /^upload (to|address)/i.test(d.textContent))?.nextElementSibling?.querySelector('code');
    if (!el) return null;
    const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
    const chars = [];
    for (let n = walker.nextNode(); n; n = walker.nextNode()) {
      for (let i = 0; i < n.data.length; i++) {
        const r = document.createRange();
        r.setStart(n, i); r.setEnd(n, i + 1);
        const rect = r.getClientRects()[0];
        if (rect) chars.push({ c: n.data[i], top: Math.round(rect.top) });
      }
    }
    const before = [];
    for (let i = 1; i < chars.length; i++) if (chars[i].top > chars[i - 1].top + 2) before.push(chars[i - 1].c);
    return { text: chars.map((x) => x.c).join(''), before };
  });
}

const visibleText = (page) => page.evaluate(() => document.querySelector('main, #app, body').innerText);
const certButtons = (page) => page.evaluate(() => [...document.querySelectorAll('button')].filter((b) => /make a new certificate/i.test(b.textContent)).length);

for (const pack of BUILTIN_PACKS) {
  test(`${pack}: Settings: Server at phone size, the server's certificate and the owner's own`, { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
    const browser = await playwright.chromium.launch();
    try {
      // a certificate the server made: the address breaks only after / or :, localhost in the names, the button
      let server = await devServer(pack);
      try {
        const { page, context, errors } = await openPage(browser, server);
        const b = await breaksOf(page);
        assert.ok(b, 'the upload address is on the page');
        assert.match(b.text, /^https:\/\/[a-z0-9.-]+-[a-z0-9.-]+:\d+\/api\/can\/logs$/, 'a host name with a hyphen');
        assert.ok(b.before.length >= 1, `it wraps at 390 px: ${b.text}`);
        for (const c of b.before) assert.ok(c === '/' || c === ':', `a break after ${JSON.stringify(c)} in ${b.text}`);
        const names = await page.evaluate(() => [...document.querySelectorAll('.ss-cert-names li')].map((li) => li.textContent.trim()));
        assert.equal(names[0], 'localhost', `names in it: ${names}`);
        assert.ok(await certButtons(page) >= 1, 'Make a new certificate is offered');
        assert.doesNotMatch(await visibleText(page), /certificate expires/i, 'a certificate the server made does not expire soon');
        assert.deepEqual(errors, []);
        await context.close();
      } finally { await server.stop(); }

      // the owner's own certificate: no button that can only fail, the files to change instead
      server = await devServer(pack, ['--own-certificate']);
      try {
        const { page, context, errors } = await openPage(browser, server);
        assert.equal(await certButtons(page), 0, 'no Make a new certificate with the owner\'s own certificate');
        const text = await visibleText(page);
        assert.match(text, /certificate expires/i, 'the expiring row');
        assert.doesNotMatch(text, /button below|with Make a new certificate/i, 'it does not point to a button that fails');
        assert.match(text, /your own certificate/i);
        assert.match(text, /key\.pem/);
        assert.deepEqual(errors, []);
        await context.close();
      } finally { await server.stop(); }
    } finally {
      await browser.close();
    }
  });
}

/* ------------------------------------------------------------------ the CAN Bridge upload address */

// The page opened straight at a public host name (example.com, mapped to the dev server) while the certificate still
// names an old address (made up, 192.0.2.10): the address to upload to is this page's host name with the upload port,
// the certificate's names are offered as maybe old only once another one is asked for, and the page says plainly that
// the CAN Bridge pins the SHA-256, so the names need not match.
test('instrument: Settings: Server, the upload address from the host name the page is reached at', { skip: !playwright && 'Playwright is not installed', timeout: 120000 }, async () => {
  const server = await devServer('instrument');
  const browser = await playwright.chromium.launch({ args: ['--host-resolver-rules=MAP sentry.example.com 127.0.0.1'] });
  try {
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const page = await context.newPage();
    const errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    await page.route('**/api/v1/network', async (route) => {
      const headers = { ...route.request().headers() };
      delete headers['if-none-match'];
      const res = await route.fetch({ headers, url: `${server.origin}/api/v1/network` }); // (Node does not know the mapped name)
      const d = await res.json();
      d.certificate.names = ['localhost', '192.0.2.10', 'home.example.com', 'sentry-mate.local'];
      d.upload_address = 'https://192.0.2.10:10100/api/can/logs';
      const { host, port: web } = new URL(route.request().url());
      d.reached = { host, proxied: false, http2: true }; // (asked for by the other name above)
      d.inbound = [{ purpose: 'web', port: Number(web) }, { purpose: 'upload', port: 10100 }]; // (no port is mapped)
      await route.fulfill({ response: res, json: d });
    });
    const port = new URL(server.origin).port;
    await page.goto(`http://sentry.example.com:${port}/settings/server`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-server', null, { timeout: 30000 });
    const addrs = () => page.locator('.ss-safety .ss-upaddr .ss-address').allTextContents();
    assert.deepEqual(await addrs(), ['https://sentry.example.com:10100/api/can/logs']);
    assert.equal(await page.locator('.ss-safety .ss-upaddr button', { hasText: 'Copy' }).count(), 1, 'it can be copied');
    const others = page.locator('.ss-safety .addr-choices .btn');
    assert.equal(await others.first().isVisible(), false, 'the certificate\'s names are not in the way');
    await page.locator('.ss-safety').getByRole('button', { name: 'Use another address' }).click();
    assert.deepEqual(await others.locator('.mono').allTextContents(), ['192.0.2.10', 'home.example.com', 'sentry-mate.local']);
    assert.match(await others.first().innerText(), /may be an old address/);
    await others.nth(1).click();
    assert.deepEqual(await addrs(), ['https://home.example.com:10100/api/can/logs']);
    assert.match(await page.locator('.ss-safety .ss-cert-pin').innerText(), /pins this SHA-256.*need not match/);
    assert.deepEqual(errors, []);
    await context.close();
  } finally {
    await browser.close();
    await server.stop();
  }
});

test('instrument: Settings: Server, an expired certificate is not in order, and what could not be read is not told as good', { skip: !playwright && 'Playwright is not installed', timeout: 120000 }, async () => {
  const server = await devServer('instrument');
  const browser = await playwright.chromium.launch();
  try {
    const day = 86400000;
    const notice = (code, detail) => ({ code, level: 'warning', message: 'About the certificate.', since_ms: null, fix_link: '/settings/server', detail });
    const cases = [
      [[notice('certificate_expired', { expires_ms: Date.UTC(2026, 9, 1), days: 0 })], /The certificate expired [A-Z]/, /Certificate in order|expires/],
      [[notice('certificate_expiring', { expires_ms: Date.now() + 1.5 * day, days: 1 })], /The certificate expires .*\(in 1 day\)/, /Certificate in order|1 days/],
      [[], /Certificate in order[\s\S]*Recovery key saved/, /could not be read/],
      [null, /expiry could not be read[\s\S]*recovery key is saved could not be read/, /Certificate in order|Recovery key saved/],
    ];
    for (const [given, says, never] of cases) {
      let items = given;
      const context = await browser.newContext({ viewport: { width: 390, height: 844 }, serviceWorkers: 'block' });
      const page = await context.newPage();
      const errors = [];
      page.on('pageerror', (e) => errors.push(e.message));
      await page.route((u) => u.pathname === '/api/v1/notices', (route) => (items ? route.fulfill({ json: { items, next: null } })
        : route.fulfill({ status: 503, json: { error: { code: 'busy', message: 'The made-up server is busy.' } } })));
      await page.goto(`${server.origin}/settings/server`);
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-server', null, { timeout: 30000 });
      const text = await page.locator('.ss-safety .ss-status').innerText();
      assert.match(text, says);
      assert.doesNotMatch(text, never);
      // the words of the page fit a phone: no clock at the top there, "How to update" once
      const all = await page.locator('main').innerText();
      assert.doesNotMatch(all, /clock at the top/);
      assert.equal(all.match(/How to update/g).length, 1);
      assert.doesNotMatch(all, /such as localhost/);
      // an expired one made new: the new SHA-256 is shown without waiting for the notices, then its row is in order
      if (given?.[0]?.code === 'certificate_expired') {
        items = [];
        const dlg = page.locator('dialog[open]');
        await page.locator('.ss-safety .panel-head').getByRole('button', { name: 'Make a new certificate' }).click();
        await dlg.getByLabel('Your password').fill('sentry-mate-dev');
        await dlg.getByRole('button', { name: 'Make a new certificate' }).click();
        await dlg.getByRole('button', { name: 'Done' }).click();
        await page.locator('.ss-safety .ss-status', { hasText: 'Certificate in order' }).waitFor({ timeout: 10000 });
        assert.doesNotMatch(await page.locator('.ss-safety .ss-status').innerText(), /expired/);
      }
      assert.deepEqual(errors, []);
      await context.close();
    }
  } finally {
    await browser.close();
    await server.stop();
  }
});

/* ------------------------------------------------------------------ the names strangers can read */

test('instrument: Settings: Server, the home network names in the certificate', { skip: !playwright && 'Playwright is not installed', timeout: 120000 }, async () => {
  const server = await devServer('instrument');
  const browser = await playwright.chromium.launch();
  try {
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const page = await context.newPage();
    const errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    await page.route('**/api/v1/network', async (route) => {
      const headers = { ...route.request().headers() };
      delete headers['if-none-match'];
      const res = await route.fetch({ headers });
      const d = await res.json();
      d.certificate.names = ['localhost', 'nas.lan', 'fd00::7', 'car.example.org', '192.0.2.10'];
      await route.fulfill({ response: res, json: d });
    });
    await page.goto(`${server.origin}/settings/server`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-server', null, { timeout: 30000 });
    const told = page.locator('.ss-safety .ss-cert-told');
    assert.deepEqual(await told.locator('code').allTextContents(), ['nas.lan', 'fd00::7'], 'only the ones of the home network');
    assert.match(await told.innerText(), /Strangers[\s\S]*A new certificate leaves them out[\s\S]*new SHA-256/);
    // the next certificate: without the saved sentry-mate.local, and the dialog says so
    const dlg = page.locator('dialog[open]');
    await page.locator('.ss-safety .panel-head').getByRole('button', { name: 'Make a new certificate' }).click();
    const lists = dlg.locator('.ss-newcert-names');
    assert.deepEqual(await lists.allTextContents(), ['localhost', 'sentry-mate.local'], 'in it, and left out');
    await page.keyboard.press('Escape');
    await dlg.waitFor({ state: 'detached' });
    // every name can be taken away and saved
    await page.getByRole('button', { name: 'Change names' }).click();
    assert.match(await dlg.locator('.ss-name').innerText(), /sentry-mate\.local[\s\S]*not in the certificate/i);
    await dlg.getByRole('button', { name: 'Remove sentry-mate.local' }).click();
    const [req] = await Promise.all([
      page.waitForRequest((r) => r.method() === 'PATCH' && r.url().endsWith('/api/v1/settings')),
      dlg.getByRole('button', { name: 'Save host names' }).click(),
    ]);
    assert.deepEqual(req.postDataJSON().host_names, []);
    assert.deepEqual(errors, []);
    await context.close();
  } finally {
    await browser.close();
    await server.stop();
  }
});

/* ------------------------------------------------------------------ who may make a new certificate */

test('instrument: Settings: Server offers a new certificate only to an admin who sees every car', { skip: !playwright && 'Playwright is not installed', timeout: 120000 }, async () => {
  const server = await devServer('instrument');
  const browser = await playwright.chromium.launch();
  const base = `${server.origin}/api/v1`;
  const headers = { 'X-Sentry-Mate': '1' };
  try {
    const every = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    // the address the page is opened at is saved for the next certificate, and not in the one in use
    const { version } = await (await every.request.get(`${base}/settings`)).json();
    const saved = await every.request.patch(`${base}/settings`, { headers,
      data: { version, host_names: [new URL(server.origin).hostname], cert_private_names: true } });
    assert.equal(saved.status(), 200, await saved.text());
    const made = await every.request.post(`${base}/accounts`, { headers,
      data: { name: 'fleet', password: 'made-up-pass-9', role: 'admin', cars: ['c1'], confirm_password: 'sentry-mate-dev' } });
    assert.equal(made.status(), 201, await made.text());
    const some = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const signed = await some.request.post(`${base}/session`, { headers, data: { name: 'fleet', password: 'made-up-pass-9' } });
    assert.equal(signed.status(), 200, await signed.text());
    for (const [context, offered] of [[every, true], [some, false]]) {
      const page = await context.newPage();
      const errors = [];
      page.on('pageerror', (e) => errors.push(e.message));
      await page.goto(`${server.origin}/settings/server`);
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-server', null, { timeout: 30000 });
      const who = offered ? 'every car' : 'some cars';
      assert.equal(await certButtons(page), offered ? 2 : 0, `${who}: in the panel's head and beside the saved name`);
      // (the row's explanation is behind its "i")
      const text = await page.locator('.ss-host').textContent();
      assert.match(text, /is saved, not yet in the certificate/, who);
      assert.equal(/until an admin who sees every car makes a new certificate/.test(text), !offered, who);
      assert.equal(/until you make a new certificate/.test(text), offered, who);
      await page.getByRole('button', { name: 'Change names' }).click();
      const dlg = page.locator('dialog[open]');
      await dlg.locator('.dialog-actions').getByRole('button', { name: 'Close' }).waitFor();
      assert.equal(await dlg.getByRole('button', { name: 'Make a new certificate' }).count(), offered ? 1 : 0, `${who}: in Change names`);
      assert.deepEqual(errors, [], who);
    }
    await some.close();
    await every.close();
  } finally {
    await browser.close();
    await server.stop();
  }
});

/* ------------------------------------------------------------------ the Storage panel, in every built-in pack */

const DETAIL = /\/api\/v1\/system\/storage\/detail(\?|$)/;
async function openDesk(browser, server) {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  const page = await context.newPage();
  const errors = [], reads = [];
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('request', (r) => { if (DETAIL.test(r.url())) reads.push(Date.now()); });
  return { page, context, errors, reads };
}
const ready = (page, id = 'settings-server') => page.waitForFunction((want) => document.documentElement.dataset.ready === want, id, { timeout: 30000 });
// the page's text with every run of white space as one space (a figure and its unit are separate elements)
const bodyText = (page) => page.evaluate(() => document.body.innerText.replace(/\s+/g, ' '));
const compactButton = (page) => page.getByRole('button', { name: /compact now/i });
const LOGS = 'can logs';
// the text of the groups by kind, lower case, white space as one space
const groupsText = (page) => page.locator('.st-groups').first().evaluate((e) => e.innerText.replace(/\s+/g, ' ').toLowerCase());
// the CAN logs group opened (open at first in most packs; closed at first in Pebble's tile)
async function openLogs(page) {
  const head = page.locator('.st-groups button[aria-expanded]', { hasText: /can logs/i }).first();
  if (await head.getAttribute('aria-expanded') !== 'true') await head.click();
  await page.waitForFunction(() => [...document.querySelectorAll('button[aria-expanded="true"]')].some((b) => /can logs/i.test(b.textContent)));
}

for (const pack of BUILTIN_PACKS) {
  test(`${pack}: Settings: Server, the Storage panel and Compact now`, { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
    const browser = await playwright.chromium.launch();
    try {
      let server = await devServer(pack);
      try {
        // idle: the categories largest first, the figures, the lossless sentence
        let { page, context, errors, reads } = await openDesk(browser, server);
        await page.goto(`${server.origin}/settings/server#storage`);
        await ready(page);
        await openLogs(page);
        let groups = await groupsText(page);
        const raw = groups.indexOf('one file each', groups.indexOf(LOGS) + LOGS.length);
        const packs = groups.indexOf('packed by day');
        assert.ok(raw >= 0 && packs > raw, 'the logs of a file each come first, then the day packs');
        assert.ok(groups.indexOf('time series') > groups.indexOf('check results'), 'the groups largest first, the open group\'s rows under it');
        assert.ok(groups.indexOf('drives and charges') > groups.indexOf('kept answers and records'), 'largest first');
        assert.doesNotMatch(groups, /offline map tiles/, 'a closed group does not list its rows');
        let text = (await bodyText(page)).toLowerCase();
        assert.doesNotMatch(text, /\bkv\b/, 'no jargon');
        assert.match(text, /saved:? 830 mb/, 'saved so far');
        assert.match(text, /9\.5 MB freed/i, 'what the last pass freed');
        assert.match(text, /runs by itself when the server is idle/i);
        assert.match(text, /442 gb/, 'the free space');
        assert.match(text, /21 gb/, 'the total on disk');
        assert.match(await page.locator('[title*="losslessly"]').first().getAttribute('title'),
          /losslessly: every value stays readable exactly, and the logs[’'] signed originals are kept byte for byte \(unless you trim old logs\)/i, 'on hover');
        assert.equal(await page.locator('.st-rows:not([hidden]) > li').count() >= 4, true, 'the open group lists its categories');
        assert.equal(reads.length, 1, 'idle: the detail is read once');

        // Compact now: progress, then the list again and what was freed
        await compactButton(page).click();
        await page.waitForFunction(() => /Step 1 of 3[^\n]*CAN logs/i.test(document.body.innerText) && /[\d,.]+ of [\d,.]+ days/.test(document.body.innerText), null, { timeout: 15000 });
        text = await bodyText(page);
        assert.match(text, /Freed so far in this pass/i, 'what the pass freed so far');
        assert.match(text, /left in this step/i, 'the estimate');
        assert.match(text, /Last step [\d,.]+\s*s ago/i, 'when it last got on');
        assert.ok(await compactButton(page).isDisabled(), 'no second pass while one runs');
        await page.waitForFunction(() => /Compaction is done: 3\.0\sGB freed on disk\./.test(document.body.innerText), null, { timeout: 30000 });
        text = (await bodyText(page)).toLowerCase();
        groups = await groupsText(page);
        assert.ok(groups.indexOf('packed by day') < groups.indexOf('one file each', groups.indexOf(LOGS) + LOGS.length), 'the groups were drawn again: the day packs are the largest now');
        assert.match(text, /3\.0 gb freed/, 'the last pass');
        assert.match(text, /3\.9 gb/, 'saved so far grew');
        assert.ok(await compactButton(page).isEnabled());
        const n = reads.length;
        await page.waitForTimeout(4500);
        assert.equal(reads.length, n, 'no reading once the pass is done');

        // a second pass finds nothing left; leaving the page while it runs stops the reading
        await compactButton(page).click();
        await page.waitForFunction(() => /Compaction is done: nothing was left to pack\./.test(document.body.innerText), null, { timeout: 30000 });
        assert.match(await bodyText(page), /nothing left to pack/i);
        await compactButton(page).click();
        await page.waitForFunction(() => /Step \d of 3/i.test(document.body.innerText), null, { timeout: 15000 });
        await page.evaluate(() => { history.pushState({}, '', '/settings/display'); dispatchEvent(new PopStateEvent('popstate')); });
        await ready(page, 'settings-display');
        await page.waitForTimeout(2500);   // a read already under way may still land
        const left = reads.length;
        await page.waitForTimeout(5000);
        assert.equal(reads.length, left, 'the page was left: nothing reads the detail any more');
        assert.deepEqual(errors, []);
        await context.close();
      } finally { await server.stop(); }

      // a failed pass says why (the answer is changed on its way to the page). On a server of its own: the one above
      // still has the pass the test left running, and the page rightly shows what the stream says of it, over a read
      // the test changed (the `job` event of the running pass came in before or after the read, run to run)
      server = await devServer(pack);
      try {
        let { page, context, errors, reads } = await openDesk(browser, server);
        await page.route(DETAIL, async (route) => {
          const res = await route.fetch();
          const d = await res.json();
          Object.assign(d.compaction, { status: 'failed', step: null, error: 'No space left on the disk (made up).' });
          await route.fulfill({ response: res, json: d });
        });
        await page.goto(`${server.origin}/settings/server#storage`);
        await ready(page);
        assert.match(await bodyText(page), /No space left on the disk \(made up\)/);
        assert.ok(await compactButton(page).isEnabled(), 'a failed pass can be started again');
        assert.deepEqual(errors, []);
        await context.close();
      } finally { await server.stop(); }

      // a watch account: no panel, no button, no read
      server = await devServer(pack, ['--role', 'watch']);
      try {
        const { page, context, errors, reads } = await openDesk(browser, server);
        await page.goto(`${server.origin}/settings/server`);
        await ready(page);
        assert.equal(await compactButton(page).count(), 0, 'no Compact now for a watch account');
        assert.doesNotMatch(await bodyText(page), /one file each|trim old can logs/i);
        assert.equal(reads.length, 0);
        assert.deepEqual(errors, []);
        await context.close();
      } finally { await server.stop(); }
    } finally {
      await browser.close();
    }
  });
}

/* ------------------------------------------------------------------ trimming old CAN logs */

for (const pack of BUILTIN_PACKS) {
  test(`${pack}: Settings: Server, trimming old CAN logs`, { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const { page, context, errors } = await openDesk(browser, server);
      const sent = [];
      page.on('request', (r) => { if (r.method() === 'PATCH' && r.url().endsWith('/api/v1/settings')) sent.push(r.postDataJSON()); });
      await page.goto(`${server.origin}/settings/server#storage`);
      await ready(page);
      const row = page.locator('#storage .st-trim');
      const box = row.locator('#ss-trim'), track = row.locator('.switch'), days = row.locator('#ss-trim-days');
      const line = () => row.locator('.st-trim-line').innerText();
      const dlg = page.locator('dialog[open]');
      const height = async () => Math.round((await row.boundingBox()).height);
      assert.equal(await box.isChecked(), false, 'off at first');
      assert.equal(await days.inputValue(), '30');
      assert.equal(await line(), 'Off: every log is kept whole.');
      const tall = await height();

      // a wrong number of days: said, put back, nothing sent; a right one waits for the switch
      await days.fill('10');
      await days.press('Enter');
      await page.waitForFunction(() => document.body.innerText.includes('Between 30 and 3650 days.'));
      assert.equal(await days.inputValue(), '30');
      await days.fill('45');
      await days.press('Enter');
      assert.deepEqual(sent, [], 'off: nothing to save yet');

      // turning it on: what is lost in plain words, then the password; Cancel changes nothing
      await track.click();
      await dlg.waitFor();
      const words = (await dlg.innerText()).replace(/\s+/g, ' ');
      assert.match(words, /Trim CAN logs older than 45 days\?/);
      assert.match(words, /What is removed is gone for good\./);
      assert.match(words, /can't be found in those logs later/);
      assert.match(words, /no longer match their original signatures/);
      assert.match(words, /download an export file first/);
      assert.ok(await dlg.locator('button[type="submit"]').evaluate((b) => b.classList.contains('btn--danger')), 'a button that warns');
      await dlg.getByRole('button', { name: 'Cancel' }).click();
      await dlg.waitFor({ state: 'detached' });
      assert.equal(await box.isChecked(), false, 'cancelled: still off');
      assert.deepEqual(sent, []);

      // a wrong password keeps the dialog open; the right one turns it on
      await track.click();
      await dlg.waitFor();
      await dlg.locator('input[name="password"]').fill('not-it');
      await dlg.getByRole('button', { name: 'Trim old logs' }).click();
      await page.waitForFunction(() => /That is not your password/.test(document.querySelector('dialog[open]')?.innerText || ''));
      assert.equal(await box.isChecked(), false);
      await dlg.locator('input[name="password"]').fill('sentry-mate-dev');
      await dlg.getByRole('button', { name: 'Trim old logs' }).click();
      await dlg.waitFor({ state: 'detached' });
      await page.waitForFunction(() => document.getElementById('ss-trim').checked);
      assert.deepEqual(sent.at(-1).can_trim, { enabled: true, days: 30 }, 'the days as they stood after Cancel');
      assert.equal(sent.at(-1).confirm_password, 'sentry-mate-dev');

      // how it goes on, by itself, in a row that keeps its height
      await page.waitForFunction(() => /Saved .+ in [\d,]+ logs\. [\d,]+ logs left\./.test(document.querySelector('.st-trim-line').innerText), null, { timeout: 30000 });
      assert.equal(await height(), tall, 'nothing moves');
      await page.waitForFunction(() => /Up to date\.$/.test(document.querySelector('.st-trim-line').innerText), null, { timeout: 40000 });
      assert.match(await row.locator('.tip-btn').getAttribute('title'), /Kept whole: [\d,]+ logs that would hardly get smaller/);

      // more days: saved at once; fewer: the password again
      await days.fill('90');
      await days.press('Enter');
      await page.waitForFunction(() => /Trimming CAN logs older than 90 days/.test(document.body.innerText));
      assert.deepEqual(sent.at(-1).can_trim, { enabled: true, days: 90 });
      assert.equal(sent.at(-1).confirm_password, undefined);
      const n = sent.length;
      await days.fill('60');
      await days.press('Enter');
      await dlg.waitFor();
      assert.match(await dlg.innerText(), /older than 60 days/);
      await dlg.getByRole('button', { name: 'Cancel' }).click();
      await dlg.waitFor({ state: 'detached' });
      assert.equal(await days.inputValue(), '90', 'back to the saved days');
      assert.equal(sent.length, n);

      // off: nothing is asked, and what is trimmed stays trimmed
      await track.click();
      await page.waitForFunction(() => /^Off\. Logs already trimmed stay trimmed\. Saved /.test(document.querySelector('.st-trim-line').innerText));
      assert.equal(await dlg.count(), 0);
      assert.equal(await box.isChecked(), false);
      assert.deepEqual(sent.at(-1).can_trim, { enabled: false });

      // the logs list: an old log says Trimmed beside its check, its size now, and is not offered as the original
      const one = await context.request.get(`${server.origin}/api/v1/cars/c1/logs?limit=500&to_ms=${await page.evaluate(() => fetch('/api/v1/cars/c1/logs?limit=1').then((r) => r.json()).then((d) => d.items[0].start_ms - 40 * 86400000))}`).then((r) => r.json());
      const name = one.items.find((r) => r.trimmed).name;
      await page.goto(`${server.origin}/settings/integrations?conn=smo:c1`);
      await ready(page, 'settings-integrations');
      await page.waitForSelector('.cd-logs tr[data-vl-row]', { timeout: 30000 });
      const top = page.locator('.cd-logs tr[data-vl-row="0"]');
      assert.doesNotMatch(await top.innerText(), /trimmed/i, 'a young log is whole');
      await page.locator('.cd-logs input[type="search"]').fill(name);
      await page.waitForFunction(() => /Trimmed/i.test(document.querySelector('.cd-logs tr[data-vl-row="0"]')?.innerText || ''), null, { timeout: 20000 });
      assert.match(await top.innerText(), /Verified/i, 'its check stays');
      assert.match(await top.innerText(), /now [\d.,]+\s*[kM]?B/);
      assert.equal(await top.locator('.cd-dl').first().getAttribute('title'), 'Trimmed: not the signed original');
      assert.deepEqual(errors, []);
      await context.close();
    } finally {
      await browser.close();
      await server.stop();
    }
  });
}

/* ------------------------------------------------------------------ an admin of some cars */

// Moving, exporting and the recovery key open every car's history: the page offers an admin of some cars none of them
// and asks the server for nothing it would refuse; the admin of every car has them all.
for (const pack of BUILTIN_PACKS) {
  test(`${pack}: Settings: Server offers the move, the export file and the recovery key to an admin of every car only`, { skip: !playwright && 'Playwright is not installed', timeout: 120000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    const H = { 'X-Sentry-Mate': '1' };
    const look = async (context) => {
      const page = await context.newPage();
      const errors = [], refused = [];
      page.on('pageerror', (e) => errors.push(e.message));
      page.on('response', (r) => { const p = new URL(r.url()).pathname; if (r.status() === 403 && p.startsWith('/api/v1/system/')) refused.push(p); });
      await page.goto(`${server.origin}/settings/server`);
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-server', null, { timeout: 30000 });
      const key = await page.locator('button', { hasText: 'Make a new recovery key' }).count();
      const out = { move: await page.locator('#move').count(), key, errors, refused };
      await page.close();
      return out;
    };
    try {
      const every = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      assert.deepEqual(await look(every), { move: 1, key: 1, errors: [], refused: [] });
      const made = await every.request.post(`${server.origin}/api/v1/accounts`, { headers: H,
        data: { name: 'fleet', password: 'made-up-pass-9', role: 'admin', cars: ['c1'], confirm_password: 'sentry-mate-dev' } });
      assert.equal(made.status(), 201, await made.text());
      const some = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const signed = await some.request.post(`${server.origin}/api/v1/session`, { headers: H, data: { name: 'fleet', password: 'made-up-pass-9' } });
      assert.equal(signed.status(), 200, await signed.text());
      assert.deepEqual(await look(some), { move: 0, key: 0, errors: [], refused: [] });
    } finally {
      await browser.close();
      await server.stop();
    }
  });
}

/* ------------------------------------------------------------------ the audit log follows, a lost save says so */

test('instrument: Settings: Server, the audit log shows a change made on the page, and a save someone overtook says so', { skip: !playwright && 'Playwright is not installed', timeout: 120000 }, async () => {
  const server = await devServer('instrument');
  const browser = await playwright.chromium.launch();
  try {
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: 'block' });
    const page = await context.newPage();
    const errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    let changed = false;
    await page.route((u) => u.pathname === '/api/v1/audit', async (route) => {
      const { 'if-none-match': _, ...headers } = route.request().headers();
      const res = await route.fetch({ headers });
      const body = await res.json();
      if (changed) body.items.unshift({ ...body.items[0], id: 'made-up-entry', summary: 'A made-up change.' });
      const { etag: __, ...out } = res.headers();
      await route.fulfill({ status: 200, headers: out, json: body }).catch(() => {});
    });
    await page.goto(`${server.origin}/settings/server`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-server', null, { timeout: 30000 });
    assert.doesNotMatch(await page.locator('.ss-audit').innerText(), /A made-up change/);
    changed = true;
    await page.evaluate(() => document.querySelector('#ss-release').click());
    await page.locator('.ss-audit:has-text("A made-up change.")').waitFor({ timeout: 10000 });

    // the host names: changed elsewhere meanwhile, and the settings cannot be read again
    await page.getByRole('button', { name: 'Change names' }).click();
    const dlg = page.locator('dialog[open]');
    await dlg.getByRole('button', { name: 'Remove sentry-mate.local' }).click();
    await page.route((u) => u.pathname === '/api/v1/settings', (route) => (route.request().method() === 'PATCH'
      ? route.fulfill({ status: 409, json: { error: { code: 'stale_version', message: 'Changed meanwhile.' } } })
      : route.fulfill({ status: 403, json: { error: { code: 'made_up', message: 'Not now.' } } })));
    await dlg.getByRole('button', { name: 'Save host names' }).click();
    await page.locator('.form-error:has-text("could not be read")').waitFor({ timeout: 10000 });
    assert.deepEqual(errors, []);
    await context.close();
  } finally {
    await browser.close();
    await server.stop();
  }
});
