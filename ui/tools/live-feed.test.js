// Settings: Integrations, the Live feed tab, in Chromium on the dev API server (Instrument; the others are archived):
// its own tab (?tab=live, and a link to #live-links opens it), each car's Live stream switch first (Disabled by
// default; Enabled asks for the password again, Cancel leaves it off; Disabled at once) with its state, and nothing
// else (the older live links are gone: no section, no links in the answer, none to make); Details no longer holds it.
// An admin of some cars sees their own cars alone: no other car's switch, name or state, even one whose stream is on.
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

async function open(context, url) {
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.goto(url);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-integrations', null, { timeout: 30000 });
  return { page, errors };
}

/** The Live feed's rows of switches: { car, checked, label, state }. */
const switches = (page) => page.$$eval('#ll-streams tbody tr', (rows) => rows.map((r) => ({
  car: r.dataset.car,
  checked: r.querySelector('input[role="switch"]').checked,
  label: (r.querySelector('.switch-row label')?.textContent || '').trim(),
  state: (r.querySelector('.ll-state')?.textContent || '').trim(),
})));

/** Which tab is shown: the selected tab's id and which panels are visible. */
const shown = (page) => page.evaluate(() => ({
  selected: document.querySelector('[role="tab"][aria-selected="true"]')?.id,
  live: !document.getElementById('si-live').hidden,
  details: !document.getElementById('si-details').hidden,
}));

for (const pack of PACKS) {
  test(`${pack}: the Live feed is a tab of its own, the switches first, Enabled with the password, Disabled at once`, { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const every = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const base = `${server.origin}/api/v1`;
      const { page, errors } = await open(every, `${server.origin}/settings/integrations?tab=live`);
      await page.waitForSelector('#ll-streams tbody tr', { timeout: 20000 });
      assert.deepEqual(await shown(page), { selected: 'si-tab-live', live: true, details: false });
      assert.equal(await page.$eval('#si-tab-live', (b) => (b.textContent || '').trim()), 'Live feed');
      assert.ok(await page.$eval('#si-live', (p) => !!p.querySelector('#live-links')), `${pack}: the section is on the tab`);
      assert.equal(await page.$('#si-details #live-links'), null, `${pack}: not in Details`);
      assert.ok(!(await page.$eval('#si-details .si-jump', (n) => n.textContent || '')).includes('Live'), `${pack}: no jump to it in Details`);
      // the switches alone: the older live links are gone
      assert.equal(await page.$('#ll-older'), null, `${pack}: no older live links panel`);
      assert.ok(!/live link/i.test(await page.$eval('#live-links', (n) => n.textContent || '')), `${pack}: no word of live links`);
      assert.equal(await page.$('#live-links button.btn'), null, `${pack}: nothing to make or turn off`);
      const before = await switches(page);
      assert.ok(before.length >= 2, `${pack}: a switch per car: ${JSON.stringify(before)}`);
      for (const s of before) assert.deepEqual([s.checked, s.label, s.state], [false, 'Disabled', 'Off'], `${pack}: ${s.car} off by default`);
      const [c1, c2] = [before[0].car, before[1].car];

      // Enabled: the password again
      await page.click(`label[for="ll-stream-${c1}"]`);
      await page.waitForSelector('dialog[open] input[name="password"]');
      await page.fill('dialog[open] input[name="password"]', PASSWORD);
      await page.click('dialog[open] button[type="submit"]');
      await page.waitForFunction((c) => document.querySelector(`#ll-stream-${c}`)?.checked
        && document.querySelector(`label[for="ll-stream-${c}"]`)?.textContent === 'Enabled', c1);
      let s = (await switches(page)).find((x) => x.car === c1);
      assert.deepEqual([s.checked, s.label, s.state], [true, 'Enabled', 'Nothing received yet']);
      const got = await (await every.request.get(`${base}/integrations/live-links`, { headers: H })).json();
      assert.deepEqual(got.streams.map((x) => x.car.id), [c1]);
      assert.deepEqual(Object.keys(got), ['streams'], `${pack}: no links, address or pin in the answer`);
      // (links cannot be made or turned off any more)
      const made = await every.request.post(`${base}/integrations/live-links`, { headers: H, data: { car: c1, confirm_password: PASSWORD } });
      assert.equal(made.status(), 405, await made.text());
      const gone = await every.request.delete(`${base}/integrations/live-links/${c1}`, { headers: H });
      assert.equal(gone.status(), 405, await gone.text());

      // Cancel: stays Disabled, nothing sent
      await page.click(`label[for="ll-stream-${c2}"]`);
      await page.waitForSelector('dialog[open] input[name="password"]');
      await page.click('dialog[open] button.btn--ghost');
      await page.waitForFunction((c) => !document.querySelector(`#ll-stream-${c}`)?.checked, c2);
      const after = await (await every.request.get(`${base}/integrations/live-links`, { headers: H })).json();
      assert.deepEqual(after.streams.map((x) => x.car.id), [c1], `${pack}: cancelled: not on`);

      // Disabled: at once, no password
      await page.click(`label[for="ll-stream-${c1}"]`);
      await page.waitForFunction((c) => document.querySelector(`label[for="ll-stream-${c}"]`)?.textContent === 'Disabled', c1);
      assert.equal(await page.$('dialog[open] input[name="password"]'), null);
      const off = await (await every.request.get(`${base}/integrations/live-links`, { headers: H })).json();
      assert.deepEqual(off.streams, []);
      assert.ok(!/\bnull\b|undefined|NaN/.test(await page.$eval('#live-links', (n) => n.textContent || '')));
      assert.deepEqual(errors, []);
      await page.close();

      // a link to the section opens its tab; the Details tab shows Details
      {
        const { page: p2, errors: e2 } = await open(every, `${server.origin}/settings/integrations#live-links`);
        assert.deepEqual(await shown(p2), { selected: 'si-tab-live', live: true, details: false });
        await p2.click('#si-tab-details');
        assert.deepEqual(await shown(p2), { selected: 'si-tab-details', live: false, details: true });
        assert.ok(p2.url().includes('tab=details'), p2.url());
        await p2.click('#si-tab-live');
        assert.ok(p2.url().includes('tab=live'), p2.url());
        assert.deepEqual(e2, []);
        await p2.close();
      }
      await every.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });

  test(`${pack}: an admin of some cars sees the Live feed of their own cars alone`, { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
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

      const { page, errors } = await open(some, `${server.origin}/settings/integrations?tab=live`);
      await page.waitForSelector('#ll-streams tbody tr', { timeout: 20000 });
      const rows = await switches(page);
      assert.deepEqual(rows.map((r) => r.car), ['c1'], `${pack}: their car alone`);
      const text = await page.$eval('#live-links', (n) => n.textContent || '');
      assert.ok(!text.includes(other.name), `${pack}: no other car's name: ${text.slice(0, 400)}`);
      assert.ok(!/1 on|2 on/.test(text), `${pack}: the other car's stream is not counted: ${text.slice(0, 200)}`);
      // the server answers a car they do not see as one that does not exist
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
