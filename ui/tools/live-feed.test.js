// A car's Live stream switch, in Chromium on the dev API server (Instrument; the others are archived): it is in the car's
// CAN Bridge settings (Settings: Cars, the car's "Uploads, tokens and keys", #live-stream): Disabled by default; Enabled
// asks for the password again, Cancel leaves it off; Disabled at once; with its state. There is no Live feed tab or
// section on Settings: Integrations any more, and the old address of it (?tab=live, #live-links) goes to the car's page.
// A sold car's switch is disabled with a note (and the server refuses to turn it on) unless its stream is on, when it stays
// enabled to be turned off. An admin of some cars gets their own
// cars alone. The older live links are gone: nothing to make, no links in the answer. The state follows the stream by
// itself: with the switch on and no frame it says "Nothing received yet"; when frames arrive (the dev server's
// POST /__dev/live-frame) it flips to "Streaming now", and to "Last frame ..." once the newest is older, from the
// server's `age_ms`, polled every 3 s, with no reload and only the state cell drawn again; a stream that had frames and
// has none for 10 minutes says "No frame for over 10 minutes", and one found turned off elsewhere says so and is not asked again.
// Run: node --test ui/tools/live-feed.test.js. `PACKS=a,b` runs only those. Skipped when Playwright is not installed.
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

const PACKS = (process.env.PACKS || BUILTIN_PACKS.join(',')).split(',').filter(Boolean);
const H = { 'X-Sentry-Mate': '1' };
const PASSWORD = 'sentry-mate-dev';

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

/** A page of the car's settings or of Integrations, once it is ready. */
async function open(context, url, ready = 'settings-cars') {
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.goto(url);
  await page.waitForFunction((r) => document.documentElement.dataset.ready === r, ready, { timeout: 30000 });
  return { page, errors };
}

/** The car's switch as drawn: { checked, disabled, label, state }. */
const sw = (page, car) => page.evaluate((c) => ({
  checked: document.querySelector(`#ll-stream-${c}`).checked,
  disabled: document.querySelector(`#ll-stream-${c}`).disabled,
  label: (document.querySelector(`label[for="ll-stream-${c}"]`)?.textContent || '').trim(),
  state: (document.querySelector('#live-stream .ll-state')?.textContent || '').trim(),
}), car);

const streams = async (ctx, base) => (await ctx.request.get(`${base}/integrations/live-links`, { headers: H })).json();

for (const pack of PACKS) {
  test(`${pack}: the Live stream switch is in the car's CAN Bridge settings, Enabled with the password, Disabled at once`, { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const every = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const base = `${server.origin}/api/v1`;

      // Cancel: the switch of c2 stays Disabled and nothing is sent
      const { page: p2, errors: e2 } = await open(every, `${server.origin}/settings/cars/c2`);
      await p2.waitForSelector('#live-stream #ll-stream-c2');
      // the page's whole body is a .settings-stack too, so: the panel's own stack is the nested one of Uploads, tokens and keys
      assert.ok(await p2.$eval('#live-stream', (n) => {
        const slot = n.closest('.settings-stack');
        return !!slot && !!slot.parentElement?.closest('.settings-stack') && (slot.textContent || '').includes('Uploads, tokens and keys');
      }), `${pack}: in the car's uploads, tokens and keys`);
      assert.deepEqual(await sw(p2, 'c2'), { checked: false, disabled: false, label: 'Disabled', state: 'Off' }, `${pack}: off by default`);
      await p2.click('label[for="ll-stream-c2"]');
      await p2.waitForSelector('dialog[open] input[name="password"]');
      await p2.click('dialog[open] button.btn--ghost');
      await p2.waitForFunction(() => !document.querySelector('#ll-stream-c2')?.checked);
      assert.deepEqual((await streams(every, base)).streams, [], `${pack}: cancelled: not on`);
      assert.deepEqual(e2, []);
      await p2.close();

      // Enabled: the password again
      const { page, errors } = await open(every, `${server.origin}/settings/cars/c1#live-stream`);
      await page.waitForSelector('#live-stream #ll-stream-c1');
      assert.equal(await page.$('#ll-older'), null, `${pack}: no older live links panel`);
      assert.ok(!/live link/i.test(await page.$eval('#live-stream', (n) => n.textContent || '')), `${pack}: no word of live links`);
      assert.equal(await page.$('#live-stream button.btn'), null, `${pack}: nothing to make or turn off`);
      assert.deepEqual(await sw(page, 'c1'), { checked: false, disabled: false, label: 'Disabled', state: 'Off' });
      await page.click('label[for="ll-stream-c1"]');
      await page.waitForSelector('dialog[open] input[name="password"]');
      await page.fill('dialog[open] input[name="password"]', PASSWORD);
      await page.click('dialog[open] button[type="submit"]');
      await page.waitForFunction(() => document.querySelector('#ll-stream-c1')?.checked
        && document.querySelector('label[for="ll-stream-c1"]')?.textContent === 'Enabled');
      assert.deepEqual(await sw(page, 'c1'), { checked: true, disabled: false, label: 'Enabled', state: 'Nothing received yet' });

      // frames arrive (the dev server's stand-in for the CAN Bridge streaming): the state flips by itself, no reload,
      // and only the state cell is drawn again (the switch is the very element it was)
      await page.evaluate(() => { window.__noReload = 1; document.querySelector('#ll-stream-c1').__same = 1; });
      const frame = (data) => every.request.post(`${server.origin}/__dev/live-frame`, { data });
      assert.equal((await frame({ car: 'c1' })).status(), 200);
      await page.waitForFunction(() => /Streaming now/.test(document.querySelector('#live-stream .ll-state')?.textContent || ''), null, { timeout: 15000 });
      assert.deepEqual(await page.evaluate(() => [window.__noReload, document.querySelector('#ll-stream-c1').__same]), [1, 1], `${pack}: no reload, the switch was not drawn again`);
      // and the other way: the newest frame is older than the live window by the server's clock
      assert.equal((await frame({ car: 'c1', age_ms: 120000 })).status(), 200);
      await page.waitForFunction(() => /^Last frame /.test(document.querySelector('#live-stream .ll-state')?.textContent || ''), null, { timeout: 15000 });
      assert.match((await sw(page, 'c1')).state, /^Last frame 2 min ago$/, `${pack}: the age is the server's`);
      assert.equal((await frame({ car: 'c1', age_ms: 0 })).status(), 200);
      await page.waitForFunction(() => /Streaming now/.test(document.querySelector('#live-stream .ll-state')?.textContent || ''), null, { timeout: 15000 });

      const got = await streams(every, base);
      assert.deepEqual(got.streams.map((x) => x.car.id), ['c1']);
      assert.deepEqual(Object.keys(got), ['streams'], `${pack}: no links, address or pin in the answer`);
      // (links cannot be made or turned off any more)
      const made = await every.request.post(`${base}/integrations/live-links`, { headers: H, data: { car: 'c1', confirm_password: PASSWORD } });
      assert.equal(made.status(), 405, await made.text());
      const gone = await every.request.delete(`${base}/integrations/live-links/c1`, { headers: H });
      assert.equal(gone.status(), 405, await gone.text());
      // the page of the car read again shows it on
      await page.reload();
      await page.waitForSelector('#live-stream #ll-stream-c1');
      assert.equal((await sw(page, 'c1')).checked, true);

      // Disabled: at once, no password
      await page.click('label[for="ll-stream-c1"]');
      await page.waitForFunction(() => document.querySelector('label[for="ll-stream-c1"]')?.textContent === 'Disabled');
      assert.equal(await page.$('dialog[open] input[name="password"]'), null);
      assert.deepEqual((await streams(every, base)).streams, []);
      assert.ok(!/\bnull\b|undefined|NaN/.test(await page.$eval('#live-stream', (n) => n.textContent || '')));
      assert.deepEqual(errors, []);
      await page.close();

      // the changes were audited, against the car (the audit log's link for it is the car's page)
      const log = await (await every.request.get(`${base}/audit?limit=50`, { headers: H })).json();
      assert.ok((log.items || []).some((r) => r.target === 'live-link:c1'), `${pack}: ${JSON.stringify(log).slice(0, 300)}`);

      // the Connections table's row of the car opens the car's CAN Bridge settings
      const ov = await (await every.request.get(`${base}/integrations/overview`, { headers: H })).json();
      assert.equal(ov.connections.find((c) => c.id === 'smo:c1').link, '/settings/cars/c1#live-stream');
      await every.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });

  test(`${pack}: the state says so when a stream that had frames goes quiet for 10 minutes, and when it is turned off elsewhere`, { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const every = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const base = `${server.origin}/api/v1`;
      const patch = (stream) => every.request.patch(`${base}/integrations/live-links/c1`, { headers: H, data: stream ? { stream, confirm_password: PASSWORD } : { stream } });
      const frame = (data) => every.request.post(`${server.origin}/__dev/live-frame`, { data });
      assert.equal((await patch(true)).status(), 200);
      assert.equal((await frame({ car: 'c1' })).status(), 200);
      const { page, errors } = await open(every, `${server.origin}/settings/cars/c1#live-stream`);
      await page.waitForSelector('#live-stream #ll-stream-c1');
      const waitState = (re) => page.waitForFunction((s) => new RegExp(s).test((document.querySelector('#live-stream .ll-state')?.textContent || '').trim()), re, { timeout: 15000 });
      assert.match((await sw(page, 'c1')).state, /Streaming now/);

      // no frame for 10 minutes: the server forgets the newest (no age), and the page says that, not "Nothing received yet"
      assert.equal((await frame({ car: 'c1', age_ms: 700000 })).status(), 200);
      await waitState('^No frame for over 10 minutes$');
      assert.deepEqual(await sw(page, 'c1'), { checked: true, disabled: false, label: 'Enabled', state: 'No frame for over 10 minutes' }, `${pack}: not "Nothing received yet"`);
      // a frame again
      assert.equal((await frame({ car: 'c1' })).status(), 200);
      await waitState('Streaming now');

      // turned off elsewhere (another admin, another browser): the state says so and the asking stops
      let asks = 0;
      page.on('request', (r) => { if (r.method() === 'GET' && /\/api\/v1\/integrations\/live-links(\?|$)/.test(r.url())) asks++; });
      assert.equal((await patch(false)).status(), 200);
      await waitState('^Turned off elsewhere');
      const asked = asks;
      await page.waitForTimeout(7000);
      assert.equal(asks, asked, `${pack}: no more asking once the stream is found off`);
      assert.equal((await sw(page, 'c1')).checked, true, `${pack}: the switch is not moved by a poll`);
      // the switch is still the admin's: used, it turns the stream off here too
      await page.click('label[for="ll-stream-c1"]');
      await page.waitForFunction(() => document.querySelector('label[for="ll-stream-c1"]')?.textContent === 'Disabled');
      assert.deepEqual(await sw(page, 'c1'), { checked: false, disabled: false, label: 'Disabled', state: 'Off' });
      assert.deepEqual(errors, []);
      await page.close();
      await every.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });

  test(`${pack}: Settings: Integrations has no Live feed tab, and the old address of it goes to the car's page`, { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const every = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const { page, errors } = await open(every, `${server.origin}/settings/integrations`, 'settings-integrations');
      assert.deepEqual(await page.$$eval('[role="tab"]', (t) => t.map((x) => (x.textContent || '').trim())), ['Overview', 'All settings']);
      for (const sel of ['#si-tab-live', '#si-live', '#live-links', '#ll-streams']) assert.equal(await page.$(sel), null, `${pack}: no ${sel}`);
      assert.ok(!(await page.$eval('#si-list', (n) => n.textContent || '')).includes('Live feed'), `${pack}: nothing of it in All settings`);
      assert.deepEqual(errors, []);
      await page.close();

      // the old addresses: the page of a car, at its Live stream
      for (const old of ['?tab=live', '#live-links', '?tab=live#live-links']) {
        const p = await every.newPage();
        const errs = [];
        p.on('pageerror', (e) => errs.push(e.message));
        await p.goto(`${server.origin}/settings/integrations${old}`);
        await p.waitForFunction(() => document.documentElement.dataset.ready === 'settings-cars', null, { timeout: 30000 });
        const at = await p.evaluate(() => ({ path: location.pathname, hash: location.hash }));
        assert.match(at.path, /^\/settings\/cars\/c\d+$/, `${pack}: ${old} -> ${at.path}`);
        assert.equal(at.hash, '#live-stream', `${pack}: ${old}`);
        assert.ok(await p.$('#live-stream input[role="switch"]'), `${pack}: ${old}: the switch is there`);
        assert.deepEqual(errs, []);
        await p.close();
      }
      await every.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });

  test(`${pack}: a watch account at the old live address stays on Integrations (the switch is the admin's)`, { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack, ['--role', 'watch']);
    try {
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      for (const old of ['?tab=live', '#live-links']) {
        const p = await context.newPage();
        const errs = [];
        p.on('pageerror', (e) => errs.push(e.message));
        await p.goto(`${server.origin}/settings/integrations${old}`);
        await p.waitForFunction(() => document.documentElement.dataset.ready === 'settings-integrations', null, { timeout: 30000 });
        assert.equal(await p.evaluate(() => location.pathname), '/settings/integrations', `${pack}: ${old}: not sent to a car's page that has no switch for them`);
        assert.deepEqual(errs, []);
        await p.close();
      }
      await context.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });

  test(`${pack}: a sold car's switch is disabled with a note, and the server will not turn it on`, { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const every = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const base = `${server.origin}/api/v1`;
      const car = await (await every.request.get(`${base}/cars/c1`, { headers: H })).json();
      const sold = await every.request.patch(`${base}/cars/c1`, { headers: H, data: { version: car.version, sold: true, sold_date: '2026-03-14' } });
      assert.equal(sold.status(), 200, await sold.text());
      const { page, errors } = await open(every, `${server.origin}/settings/cars/c1#live-stream`);
      await page.waitForSelector('#live-stream #ll-stream-c1');
      const s = await sw(page, 'c1');
      assert.deepEqual([s.checked, s.disabled, s.label], [false, true, 'Disabled'], `${pack}: ${JSON.stringify(s)}`);
      assert.match(await page.$eval('#live-stream', (n) => n.textContent || ''), /sold/i, `${pack}: the note says why`);
      // a click on the disabled switch asks for nothing
      await page.click('label[for="ll-stream-c1"]', { force: true, timeout: 5000 }).catch(() => {});
      assert.equal(await page.$('dialog[open]'), null, `${pack}: no password dialog`);
      const r = await every.request.patch(`${base}/integrations/live-links/c1`, { headers: H, data: { stream: true, confirm_password: PASSWORD } });
      assert.equal(r.status(), 409, await r.text());
      assert.equal((await r.json()).error.code, 'car_sold');
      assert.deepEqual((await streams(every, base)).streams, []);
      // and the Connections table has no row for it
      const ov = await (await every.request.get(`${base}/integrations/overview`, { headers: H })).json();
      assert.ok(!ov.connections.some((c) => c.id === 'smo:c1'), `${pack}: no CAN Bridge row of a sold car`);
      assert.deepEqual(errors, []);
      await page.close();
      await every.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });

  test(`${pack}: a sold car's live stream that is on can still be turned off from its page`, { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const every = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const base = `${server.origin}/api/v1`;
      // c2's stream is on, then c2 is marked sold (the server keeps the stream entry)
      const on = await every.request.patch(`${base}/integrations/live-links/c2`, { headers: H, data: { stream: true, confirm_password: PASSWORD } });
      assert.equal(on.status(), 200, await on.text());
      const car = await (await every.request.get(`${base}/cars/c2`, { headers: H })).json();
      const sold = await every.request.patch(`${base}/cars/c2`, { headers: H, data: { version: car.version, sold: true, sold_date: '2026-03-14' } });
      assert.equal(sold.status(), 200, await sold.text());
      assert.deepEqual((await streams(every, base)).streams.map((x) => x.car.id), ['c2'], `${pack}: still on`);

      const { page, errors } = await open(every, `${server.origin}/settings/cars/c2#live-stream`);
      await page.waitForSelector('#live-stream #ll-stream-c2');
      const s = await sw(page, 'c2');
      assert.deepEqual([s.checked, s.disabled, s.label], [true, false, 'Enabled'], `${pack}: on, so it can be turned off: ${JSON.stringify(s)}`);
      const note = await page.$eval('#live-stream', (n) => n.textContent || '');
      assert.match(note, /turn its live stream off/i, `${pack}: the note says to turn it off`);
      assert.ok(!/stays off/.test(note), `${pack}: not the note of a stream that is off`);
      // Disabled: at once, no password
      await page.click('label[for="ll-stream-c2"]');
      await page.waitForFunction(() => document.querySelector('label[for="ll-stream-c2"]')?.textContent === 'Disabled');
      assert.equal(await page.$('dialog[open]'), null, `${pack}: no password dialog`);
      assert.deepEqual((await streams(every, base)).streams, [], `${pack}: off`);
      // and a sold car's switch that is off is disabled again, with the note that it stays off
      const off = await sw(page, 'c2');
      assert.deepEqual([off.checked, off.disabled, off.label], [false, true, 'Disabled'], `${pack}: ${JSON.stringify(off)}`);
      assert.match(await page.$eval('#live-stream', (n) => n.textContent || ''), /stays off/, `${pack}: the note of a stream that is off`);
      assert.deepEqual(errors, []);
      await page.close();
      await every.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });

  test(`${pack}: an admin of some cars gets the Live stream switch of their own cars alone`, { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const every = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const base = `${server.origin}/api/v1`;
      const cars = (await (await every.request.get(`${base}/cars?limit=200`, { headers: H })).json()).items;
      const other = cars.find((c) => c.id === 'c2');
      assert.ok(other, `${pack}: the dev server has a c2`);
      // the other car's stream is on
      const on = await every.request.patch(`${base}/integrations/live-links/c2`, { headers: H, data: { stream: true, confirm_password: PASSWORD } });
      assert.equal(on.status(), 200, await on.text());
      const made = await every.request.post(`${base}/accounts`, { headers: H,
        data: { name: 'fleet', password: 'made-up-pass-9', role: 'admin', cars: ['c1'], confirm_password: PASSWORD } });
      assert.equal(made.status(), 201, await made.text());
      const some = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const signed = await some.request.post(`${base}/session`, { headers: H, data: { name: 'fleet', password: 'made-up-pass-9' } });
      assert.equal(signed.status(), 200, await signed.text());

      const { page, errors } = await open(some, `${server.origin}/settings/cars/c1#live-stream`);
      await page.waitForSelector('#live-stream #ll-stream-c1');
      assert.deepEqual(await sw(page, 'c1'), { checked: false, disabled: false, label: 'Disabled', state: 'Off' });
      const text = await page.$eval('#live-stream', (n) => n.textContent || '');
      assert.ok(!text.includes(other.name), `${pack}: no other car's name: ${text.slice(0, 400)}`);
      // the answer they get holds their cars alone (the other car's stream is on, and not told of); a car they do not see is "no such car"
      assert.deepEqual((await streams(some, base)).streams, []);
      const r = await some.request.patch(`${base}/integrations/live-links/c2`, { headers: H, data: { stream: false } });
      assert.equal(r.status(), 404);
      assert.equal((await r.json()).error.code, 'no_such_car');
      assert.deepEqual(errors, []);
      await page.close();
      await some.close();
      await every.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });
}
