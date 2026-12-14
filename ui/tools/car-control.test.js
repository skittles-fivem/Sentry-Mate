// Car control's pages in every built-in pack, in Chromium on the dev API server (--carlink-login: car c1 is paired):
//   - before an admin paired a car or set car control up: no "Car commands" panel and no "Car control" button on Settings: Server and
//     access; "Car control" is in the settings list for an admin, and for a watch-only account it is not, and the page
//     itself says it is for admins;
//   - "Car commands" offers no 2FA code to an account without two-step sign-in, and once that step is on anyway it is
//     there to be turned off, with what it stops;
//   - the line under a step follows its box, and a step an admin asks for on every car is ticked and locked;
//   - the question that turns a car's control on names the switches on the Sentry USB, which pairing leaves off;
//   - a command the car has no parts for is not listed, and what was set for it stays;
//   - cancelling a pairing that would replace another leaves that one as it is;
//   - the set-up is one list of steps: the broker is turned on and the Sentry USB paired without leaving the page, what
//     the Sentry USB is given has its names and its order, and the password shown once is there after another page;
//   - what is ticked waits while another page is looked at, and the access dialog asks before it closes with changes;
//   - a last day that is over is said before the password; turning the broker off names the paired cars;
//   - the page finder knows the words of Controls; Controls is a tab on a phone, and the menu shows the open page.
// Run: node --test ui/tools/car-control.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const { BUILTIN_PACKS } = require('./builtin-packs');
const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
const PASSWORD = 'sentry-mate-dev';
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

async function open(page, server, id, query = '') {
  await page.goto(`${server.origin}/settings/${id}${query}`);
  await page.waitForFunction((x) => document.documentElement.dataset.ready === `settings-${x}`, id, { timeout: 30000 });
}

/** A change sent to the API as the page sends it, with the version read first. */
const change = (page, at, body) => page.evaluate(async ([at, body]) => {
  const url = `/api/v1/${at}`;
  const { version } = await (await fetch(url)).json();
  const r = await fetch(url, { method: 'PUT', headers: { 'Content-Type': 'application/json', 'X-Sentry-Mate': '1' }, body: JSON.stringify({ ...(version === undefined ? {} : { version }), ...body }) });
  if (!r.ok) throw new Error(`${at}: ${r.status} ${await r.text()}`);
}, [at, { ...body, confirm_password: PASSWORD }]);

/** Everything said under the box named `name`. */
const step = (page, name) => page.locator('.cc-step').filter({ has: page.locator(`input[name="${name}"]`) });

for (const pack of BUILTIN_PACKS) {
  test(`${pack}: car control's pages`, { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async (t) => {
    const browser = await playwright.chromium.launch();
    const fresh = await devServer(pack);
    const server = await devServer(pack, ['--carlink-login']);
    const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
    const errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    try {
      await t.test('nothing on Server and access before car control is set up', async () => {
        await open(page, fresh, 'server');
        assert.equal(await page.locator('#car-commands').count(), 0);
        assert.equal(await page.getByRole('button', { name: /^Car control/ }).count(), 0);
        assert.ok(await page.locator('a.nav-link[href$="/settings/car-control"]:not([hidden])').count() > 0, 'in the settings list');
      });
      await t.test('the question that turns a car on', async () => {
        await open(page, server, 'car-control', '?car=c1');
        await page.getByRole('button', { name: 'Turn on for this car' }).click();
        const says = await page.locator('dialog[open]').innerText();
        assert.match(says, /Accept commands from Sentry Mate/);
        assert.match(says, /The car code is off for this car/);
        await page.locator('dialog[open]').getByRole('button', { name: 'Cancel' }).click();
      });
      await t.test('the set-up from the broker to the pairing, on one page', async () => {
        const list = page.locator('.cc-setup'), next = () => list.locator('[aria-current="step"]').getAttribute('data-step');
        await open(page, fresh, 'car-control', '?car=c1');
        assert.equal(await next(), 'broker');
        assert.match(await page.locator('.cc-first').innerText(), /web login[\s\S]*Bluetooth[\s\S]*VIN/);
        const confirm = async (name) => { await page.locator('dialog[open] [name="password"]').fill(PASSWORD); await page.locator('dialog[open]').getByRole('button', { name, exact: true }).click(); };
        await page.getByRole('button', { name: 'Turn the broker on' }).click();
        await confirm('Turn on');
        await page.getByRole('button', { name: 'Pair Sentry USB' }).click();
        assert.equal(await next(), 'pair');
        await page.locator('dialog[open] [name="vin"]').fill('7SAYGDEE0SF000001');
        await confirm('Start pairing');
        const labels = page.locator('.cc-steps .mb-paste-label'), secret = page.locator('.mb-paste-row', { has: page.locator('.mb-paste-label:text-is("Password")') }).locator('code');
        await secret.waitFor();
        assert.deepEqual((await labels.allInnerTexts()).filter((x) => x !== 'Password'), ['Broker URL', 'User name', 'Car', 'Sentry Mate key', 'Certificate pin']);
        assert.match(await page.locator('.cc-steps').innerText(), /press Save/);
        assert.match(await page.locator('.cc-pairing').innerText(), /minutes left/);
        const shown = await secret.innerText();
        await page.locator('a.nav-link[href$="/settings/server"]').first().evaluate((a) => a.click());
        await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-server');
        await page.goBack();
        await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-car-control');
        assert.equal(await secret.innerText(), shown, 'shown once, and not lost by looking at another page');
        // (the browser asks before it is lost for good)
        const asked = page.waitForEvent('dialog');
        page.reload().catch(() => {});
        const q = await asked;
        assert.equal(q.type(), 'beforeunload');
        await q.accept();
        await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-car-control');
      });
      await t.test('what is ticked waits while another page is looked at', async () => {
        await open(page, server, 'car-control', '?car=c1');
        await page.locator('[name="group-media"]').click();
        await page.locator('.cc-unsaved').waitFor();
        await page.locator('a.nav-link[href$="/settings/server"]').first().evaluate((a) => a.click());
        await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-server');
        await page.locator('.flash-note', { hasText: /Not saved yet/ }).waitFor();
        await page.goBack();
        await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-car-control');
        assert.ok(await page.locator('[name="group-media"]').isChecked());
        await page.getByRole('button', { name: 'Undo changes' }).click();
        assert.equal(await page.locator('.cc-unsaved').count(), 0);
      });
      await t.test('turning the broker off names the cars that are paired through it', async () => {
        await page.goto(`${server.origin}/settings/integrations?conn=mqtt_broker`);
        await page.locator('.mb-actions').getByRole('button', { name: 'Turn off' }).click();
        const dialog = page.locator('dialog[open]');
        assert.match(await dialog.innerText(), /Car control stops working for /);
        await dialog.getByRole('button', { name: 'Cancel' }).click();
        await page.locator('.mb-actions').getByRole('button', { name: 'Remove' }).click();
        assert.match(await dialog.innerText(), /Car control ends for .*paired again from the start/);
        await dialog.getByRole('button', { name: 'Cancel' }).click();
      });
      await t.test('the finder, the menu and the phone’s tabs lead to it', async () => {
        await page.goto(`${server.origin}/cars/c1/controls`);
        await page.waitForFunction(() => document.documentElement.dataset.ready === 'controls');
        await page.keyboard.press('/');
        const find = page.getByRole('combobox', { name: 'Find a page' }), found = page.locator('#menu-list [role="option"]');
        for (const [words, want] of [['charge limit', /Controls/], ['defrost', /Controls/], ['tonneau', /Controls/], ['broker', /Integrations/], ['2fa', /Server and access/], ['two-step', /Server and access/]]) {
          await find.fill(words);
          assert.match((await found.allInnerTexts()).join('\n'), want, words);
        }
        await page.keyboard.press('Escape');
        // a low window: the open page's entry is in sight, and the page itself was not scrolled for it
        await page.setViewportSize({ width: 1280, height: 520 });
        await open(page, server, 'car-control', '?car=c1');
        const [inSight, top] = await page.evaluate(() => { const n = document.querySelector('.nav').getBoundingClientRect(), r = document.querySelector('.nav [aria-current="page"]').getBoundingClientRect(); return [r.top >= n.top && r.bottom <= n.bottom, scrollY]; });
        assert.deepEqual([inSight, top], [true, 0]);
        await page.setViewportSize({ width: 1280, height: 900 });
        const phone = await browser.newPage({ viewport: { width: 360, height: 780 }, hasTouch: true, isMobile: true });
        await phone.goto(`${server.origin}/cars/c1`);
        await phone.waitForFunction(() => document.documentElement.dataset.ready === 'car');
        const tab = phone.locator('.tab[data-page="controls"]');
        await tab.waitFor();
        for (const el of await phone.locator('.tab:visible .tab-label').all()) assert.ok(await el.evaluate((e) => e.scrollWidth <= e.clientWidth), `${await el.innerText()} is not cut off`);
        await tab.click();
        await phone.waitForFunction(() => document.documentElement.dataset.ready === 'controls');
        assert.equal(await tab.getAttribute('aria-current'), 'page');
        await phone.close();
      });
      await t.test('a pairing cancelled leaves the one before', async () => {
        await page.evaluate(async (confirm_password) => {
          const r = await fetch('/api/v1/cars/c1/control/pairing', { method: 'POST', headers: { 'Content-Type': 'application/json', 'X-Sentry-Mate': '1' }, body: JSON.stringify({ confirm_password }) });
          if (!r.ok) throw new Error(await r.text());
        }, PASSWORD);
        await open(page, server, 'car-control', '?car=c1');
        await page.getByRole('button', { name: 'Cancel the new pairing' }).click();
        const dialog = page.locator('dialog[open]');
        assert.match(await dialog.innerText(), /The pairing this car has stays as it is/);
        await dialog.locator('input[name="password"]').fill(PASSWORD);
        await dialog.getByRole('button', { name: 'Cancel the pairing' }).click();
        await page.getByRole('button', { name: 'Cancel the new pairing' }).waitFor({ state: 'detached' });
        const p = await page.evaluate(async () => (await fetch('/api/v1/cars/c1/control/pairing')).json());
        assert.deepEqual([p.state, p.started], ['verified', null]);
      });
      await t.test('what is changed elsewhere shows without a reload, and what is ticked stays', async () => {
        await change(page, 'settings/car-control', { enabled: true, cars: { c1: { enabled: true, groups: ['access'] } } });
        await open(page, server, 'car-control', '?car=c1');
        await page.locator('[name="min-password"]').click();
        await page.locator('.cc-unsaved').waitFor();
        await page.evaluate(async (confirm_password) => {
          const r = await fetch('/api/v1/cars/c1/control/off', { method: 'POST', headers: { 'Content-Type': 'application/json', 'X-Sentry-Mate': '1' }, body: JSON.stringify({ confirm_password }) });
          if (!r.ok) throw new Error(await r.text());
        }, PASSWORD);
        await page.locator('.cc-one').getByRole('button', { name: 'Turn on for this car' }).waitFor({ timeout: 15000 });
        assert.equal(await page.locator('.cc-unsaved').count(), 1);
      });
      await t.test('commands the car has no parts for are not listed, and stay as they were set', async () => {
        await change(page, 'settings/car-control', { enabled: true, cars: { c1: { groups: ['access', 'security'], verbs_off: ['homelink', 'sunroof'] } } });
        await open(page, server, 'car-control', '?car=c1');
        const group = page.locator('.cc-group[data-group="access"]'), verbs = await group.locator('.cc-verbs li').allTextContents();
        assert.deepEqual(verbs.filter((x) => /a door|Sunroof|Bed cover/.test(x)), []);
        assert.equal(await group.locator('summary').innerText(), `${verbs.length - 1} of ${verbs.length} commands`);
        await group.locator('summary').click();
        await group.getByRole('checkbox', { name: 'Open the windows a little' }).click();
        await page.getByRole('button', { name: 'Save changes' }).click();
        await page.locator('dialog[open] [name="password"]').fill(PASSWORD);
        await page.locator('dialog[open]').getByRole('button', { name: 'Save', exact: true }).click();
        await page.locator('.cc-unsaved').waitFor({ state: 'detached' });
        const set = await page.evaluate(async () => (await (await fetch('/api/v1/settings/car-control')).json()).cars.find((c) => c.car === 'c1').verbs_off);
        assert.deepEqual([...set].sort(), ['homelink', 'sunroof', 'windows-vent']);
        await change(page, 'settings/car-control', { cars: { c1: { verbs_off: [] } } });
      });
      await t.test("one's own steps", async () => {
        await change(page, 'settings/car-control', { enabled: true, cars: { c1: { enabled: true, groups: ['access'] } } });
        await open(page, server, 'server');
        const password = step(page, 'cc-own-password');
        assert.match(await password.innerText(), /Off: /);
        assert.equal(await step(page, 'cc-own-code').count(), 0, 'no 2FA code without two-step sign-in');
        // asked for by an admin on every car: ticked, and not to be taken off here
        const cars = await page.evaluate(async () => (await (await fetch('/api/v1/settings/car-control')).json()).cars.map((c) => c.car));
        await change(page, 'settings/car-control', { cars: Object.fromEntries(cars.map((c) => [c, { min: { password: true } }])) });
        // (turned on with two-step sign-in on, which was turned off since)
        await page.route('**/api/v1/account/car-control', async (route) => {
          const headers = { ...route.request().headers() };
          delete headers['if-none-match'];   // (a 304 has no body to change)
          const r = await route.fetch({ headers });
          const own = await r.json();
          await route.fulfill({ response: r, json: { ...own, steps: { ...own.steps, code: true } } });
        });
        await open(page, server, 'server');
        const box = password.locator('input');
        assert.deepEqual([await box.isChecked(), await box.isDisabled()], [true, true]);
        assert.match(await password.innerText(), /Required by an admin\./);
        assert.doesNotMatch(await password.innerText(), /Off: /);
        // the step that can't be met now: there to be turned off
        const code = step(page, 'cc-own-code').locator('input');
        assert.deepEqual([await code.isChecked(), await code.isDisabled()], [true, false]);
        assert.match(await page.locator('#car-commands').innerText(), /refused until you set up two-step sign-in, or turn this off/);
      });
      await t.test('what an account may do: its dialog goes with the page while it is saved', async () => {
        const dialog = page.locator('dialog[open]');
        await page.goto(`${server.origin}/settings/car-control`);
        await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-car-control');
        await page.locator('a.nav-link[href$="/settings/server"]:visible').first().click();
        await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-server');
        let asked;
        const came = new Promise((r) => { asked = r; });
        await page.route('**/accounts/*/car-control', async (route) => {
          if (route.request().method() === 'PUT') asked(); else await route.continue();   // (the PUT gets no answer)
        });
        const role = page.locator('.cc-dialog .cc-role select').first();
        // (the first account with a role to choose: an admin's dialog has none)
        for (const b of await page.getByRole('button', { name: /^Car control/ }).all()) {
          await b.click();
          await dialog.waitFor();
          if (await role.count()) break;
          await dialog.getByRole('button', { name: 'Close' }).first().click();
          await dialog.waitFor({ state: 'detached' });
        }
        // a risky command allowed by name, without "Risky commands too": said, with the way out
        const was = await role.inputValue();
        await role.selectOption('driver');
        const form = dialog.locator('.cc-car-form').first();
        if (await form.locator('[name="t2"]').isChecked()) await form.locator('[name="t2"]').click();
        await form.getByText('Single commands').click();
        await form.getByRole('combobox', { name: 'Unlock the car' }).selectOption('allow');
        assert.match(await form.locator('.cc-idle').innerText(), /still off: Unlock the car/);
        await form.getByRole('button', { name: 'Allow risky commands' }).click();
        assert.ok(await form.locator('[name="t2"]').isChecked());
        assert.equal(await form.locator('.cc-idle').innerText(), '');
        // a day that is over: said at the field, before any password
        await form.locator('[name="expires"]').fill('2001-02-03');
        await dialog.getByRole('button', { name: 'Save', exact: true }).click();
        assert.match(await form.innerText(), /That day is over/);
        assert.equal(await dialog.count(), 1);
        // closing it asks first, and keeps what was set
        await page.keyboard.press('Escape');
        await dialog.last().getByRole('button', { name: 'Cancel' }).click();
        assert.equal(await dialog.count(), 1);
        assert.ok(await form.locator('[name="t2"]').isChecked());
        await form.locator('[name="expires"]').fill('');
        await role.selectOption(was === 'viewer' ? 'none' : 'viewer');
        await dialog.getByRole('button', { name: 'Save', exact: true }).click();
        await dialog.locator('[name="password"]').fill(PASSWORD);
        await dialog.last().getByRole('button', { name: 'Save', exact: true }).click();
        await came;
        await page.goBack();
        await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-car-control');
        await page.locator('.flash-note', { hasText: /you left the page .* may have been saved/ }).waitFor();
        assert.equal(await dialog.count(), 0);
        await page.unrouteAll({ behavior: 'ignoreErrors' });
      });
      assert.deepEqual(errors, []);
    } finally {
      await page.close();
      await fresh.stop();
      await server.stop();
    }
    const watch = await devServer(pack, ['--carlink-login', '--role', 'watch']);
    try {
      await t.test('a watch-only account', async () => {
        const p = await browser.newPage({ viewport: { width: 1280, height: 900 } });
        await open(p, watch, 'server');
        assert.equal(await p.locator('a.nav-link[href$="/settings/car-control"]:not([hidden])').count(), 0);
        assert.equal(await p.locator('#car-commands').count(), 0);
        await open(p, watch, 'car-control');
        assert.match(await p.locator('main').innerText(), /Only an admin can see and change car control/);
      });
    } finally {
      await watch.stop();
      await browser.close();
    }
  });
}
