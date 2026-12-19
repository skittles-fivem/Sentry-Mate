// The Schedules tab (docs/car-control.md, S.6) in Chromium on the dev API server (`--schedules ready`): its sections and
// rows, a name from the car shown as text only, nothing sent by opening it or by the Pi's news (no echo), turning one off
// asks first, an edit kept and done again after "changed on the Pi" with nothing of the other change undone, commands that
// wait for each other, what is off and why, what is typed and not saved, the warm-up's heating and its held text, the states
// that stop an edit, and no sideways scroll on a computer and a phone in both themes.
// Run: node --test ui/tools/schedules.test.js. Skipped without Playwright.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

function devServer() {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'),
      '--port', '0', '--schedules', 'ready'], { stdio: ['ignore', 'pipe', 'pipe'] });
    let out = '', err = '';
    const timer = setTimeout(() => { child.kill('SIGKILL'); reject(new Error(`no dev server in 60 s: ${err}`)); }, 60000);
    child.stderr.on('data', (d) => { err = (err + d).slice(-5000); });
    child.stdout.on('data', (d) => {
      out += d;
      const m = /listening on (http:\/\/\S+?)\/?\s/.exec(out);
      if (m) { clearTimeout(timer); resolve({ origin: m[1], stop: () => new Promise((r) => { child.once('exit', r); child.kill('SIGTERM'); }) }); }
    });
    child.once('exit', (code) => { clearTimeout(timer); reject(new Error(`the dev server stopped (${code}): ${err}`)); });
  });
}

const skip = !playwright && 'Playwright is not installed';

test('the Schedules tab', { skip, timeout: 240000 }, async (t) => {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  const dev = (body) => fetch(`${server.origin}/__dev/schedules`, { method: 'POST', body: JSON.stringify(body) }).then((r) => assert.ok(r.ok));
  /** A fresh page on a fresh scene: { page, sent } (sent: the commands posted). */
  const open = async (context, scene = 'ready') => {
    await dev({ scene, step_ms: 100 });
    const page = await context.newPage(), sent = [], errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    page.on('request', (r) => { if (r.method() === 'POST' && r.url().endsWith('/schedules/commands')) sent.push(r.postDataJSON()); });
    await page.goto(`${server.origin}/cars/c1/schedules`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'schedules', null, { timeout: 30000 });
    return { page, sent, errors, says: (re, sel = '.sc-page') => page.locator(sel).filter({ hasText: re }).first().waitFor() };
  };
  try {
    const desk = await browser.newContext({ viewport: { width: 1440, height: 900 } });

    await t.test('rows, text from the car, and no echo', async () => {
      const { page, sent, errors, says } = await open(desk);
      assert.equal(await page.locator('.sc-page [data-item]').count(), 6);
      await says(/<img src=x onerror=alert\(1\)>/);
      assert.equal(await page.locator('.sc-page img').count(), 0);
      await dev({ edit: { id: 'ch-1765300000', fields: { enabled: false } } });
      await page.waitForFunction(() => document.querySelector('[data-toggle="ch-1765300000"]').checked === false);
      await dev({ edit: { id: 'wu', fields: { on: false } } });
      await page.waitForFunction(() => document.querySelector('.sc-warm input[name="on"]').checked === false);
      assert.deepEqual([sent, errors], [[], []]);
      await page.close();
    });

    await t.test('turning one off asks first', async () => {
      const { page, sent, says } = await open(desk);
      const toggle = page.locator('[data-toggle="bh-1765380000"]'), click = () => toggle.evaluate((e) => e.click());
      await click();
      await page.locator('dialog[open] button:has-text("Cancel")').click();
      await page.locator('dialog').waitFor({ state: 'detached' });   // (a press before it is gone does nothing)
      assert.deepEqual([sent.length, await toggle.isChecked()], [0, true]);
      await click();
      await page.locator('dialog[open] button:has-text("Turn off")').click();
      await says(/Saved\./);
      assert.deepEqual([sent.length, sent[0].verb, sent[0].args.enabled, sent[0].args.base_version], [1, 'sched-edit', false, 412]);
      await page.close();
    });

    await t.test('changed on the Pi: the edit is kept and done again', async () => {
      const { page, sent, says } = await open(desk);
      await page.locator('[data-item="ch-1765300000"] button:has-text("Edit")').click();
      await page.locator('dialog[open] [name="start"]').fill('01:30');
      await dev({ edit: { id: 'ch-1765300000', fields: { end: 420 } } });
      await page.locator('dialog[open] button:has-text("Save")').click();
      await says(/Your change was not applied/, 'dialog[open]');
      await page.locator('dialog[open] button:has-text("Apply my change again")').click();
      await says(/Saved\./);
      assert.deepEqual(sent.map((s) => [s.args.start, s.args.end, s.args.base_version]), [[90, 360, 412], [90, 420, 413]]);
      await page.close();
    });

    await t.test('changed on the Pi: only what was changed here is shown and sent again', async () => {
      const { page, sent, says } = await open(desk);
      await page.locator('.sc-warm [name="how"]').selectOption('climate');
      await dev({ edit: { id: 'wu', fields: { on: false, high_dc: 250 } } });
      await says(/These settings changed on the Sentry USB/, '.sc-warm');
      await page.locator('.sc-warm button[type="submit"]').click();
      await page.locator('dialog[open] .sc-diff').waitFor();
      assert.deepEqual(await page.locator('.sc-diff tbody th').allTextContents(), ['How to heat']);
      await page.locator('dialog[open] button:has-text("Apply my change again")').click();
      await says(/Saved\./, '.sc-warm');
      assert.deepEqual(sent.map((s) => [s.args.on, s.args.high_dc, s.args.how]), [[true, 211, 'climate'], [false, 250, 'climate']]);
      await page.close();
    });

    await t.test('the warm-up is switched at once, and what is typed stays', async () => {
      const { page, sent, errors, says } = await open(desk);
      const on = page.locator('.sc-warm input[name="on"]'), press = () => on.evaluate((e) => e.click());
      await page.locator('.sc-warm [name="how"]').selectOption('max');
      await says(/Not saved yet/, '.sc-warm');
      await press();
      await page.locator('dialog[open] button:has-text("Cancel")').click();
      await page.locator('dialog').waitFor({ state: 'detached' });
      assert.deepEqual([sent.length, await on.isChecked()], [0, true]);
      await press();
      await page.locator('dialog[open] button:has-text("Turn off")').click();
      await says(/Saved\./, '.sc-onbox');
      assert.deepEqual([sent.length, sent[0].args.on, sent[0].args.how], [1, false, 'manual']);
      assert.equal(await on.isChecked(), false);
      // it is still there after another page, and after the list was away for a moment
      await page.locator('a[href$="/cars/c1/timeline"]').first().click();
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'timeline');
      await page.goBack();
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'schedules');
      const typed = () => page.locator('.sc-warm [name="how"]').inputValue();
      assert.deepEqual([await typed(), await on.isChecked()], ['max', false]);
      await page.evaluate(() => document.querySelector('.sc-warm [name="start"]').focus());
      const list = '**/api/v1/cars/c1/schedules';
      await page.route(list, async (r) => { const a = await r.fetch({ headers: { ...r.request().headers(), 'if-none-match': '' } }); await r.fulfill({ json: { ...(await a.json()), shared: false, items: [], warmup: { settings: null, status: null, status_age_ms: 5 } } }); });
      await dev({ gear: 'P' });
      await says(/doesn't share its schedules/);
      await page.unroute(list);
      await dev({ gear: 'P' });
      await page.locator('.sc-warm').waitFor();
      assert.equal(await typed(), 'max');
      await page.locator('.sc-warm button[type="submit"]').click();
      await page.waitForFunction(() => document.querySelector('.sc-unsaved').textContent === '');
      for (let i = 0; i < 100 && sent.length < 2; i++) await page.waitForTimeout(50);
      assert.deepEqual([sent[1].args.on, sent[1].args.how], [false, 'max']);
      assert.deepEqual(errors, []);
      await page.close();
    });

    await t.test('a change waits for the one before it, and other rows stay free', async () => {
      const { page, sent, says } = await open(desk);
      await dev({ step_ms: 400 });
      const flip = (id) => page.locator(`[data-toggle="${id}"]`).evaluate((e) => e.click()), row = (id) => page.locator(`[data-item="${id}"]`);
      await flip('ch-1765300200');
      await row('ch-1765300200').locator('.sc-job').waitFor();
      assert.equal(await page.locator('[data-toggle="ch-1765300200"]').getAttribute('aria-disabled'), 'true');
      assert.equal(await page.locator('[data-toggle="pc-1765300500"]').getAttribute('aria-disabled'), null);
      await flip('pc-1765300500');
      await page.locator('dialog[open] button:has-text("Turn off")').click();
      await says(/Waiting for the command before it/, '[data-item="pc-1765300500"]');
      await says(/Saved\./, '[data-item="pc-1765300500"]');
      assert.equal(sent.length, 2);
      await page.close();
    });

    await t.test('what is off says why, to a press too', async () => {
      const { page, sent, says } = await open(desk);
      await dev({ verbs_off: ['sched-add', 'sched-delete'] });
      await says(/Turned off for this car in Settings › Car control: adding schedules, deleting schedules\./, '.sc-banner');
      const add = page.locator('.sc-charge button:has-text("Add")');
      await page.waitForFunction(() => document.querySelector('.sc-charge .panel-head button, .sc-charge button')?.getAttribute('aria-disabled') === 'true');
      await add.evaluate((e) => e.click());   // (Playwright itself would wait for it to be on)
      await page.locator('.flash-note', { hasText: /An admin turned this off for this car/ }).waitFor();
      assert.equal(await add.evaluate((e) => document.getElementById(e.getAttribute('aria-describedby')).textContent), 'An admin turned this off for this car (Settings › Car control).');
      assert.equal(await page.locator('[data-item="ch-1765300000"] button:has-text("Edit")').getAttribute('aria-disabled'), null);
      await dev({ verbs_off: ['sched-add', 'sched-edit', 'sched-delete', 'warmup-set'] });
      await says(/An admin turned off changing schedules for this car/, '.sc-banner');
      await dev({ verbs_off: [], unknown: ['sched-add', 'sched-edit', 'sched-delete', 'warmup-set'] });
      await says(/This Sentry USB can't change schedules yet\. Update it\./, '.sc-banner');
      assert.deepEqual([sent.length, await page.locator('dialog[open]').count()], [0, 0]);
      await page.close();
    });

    await t.test('the most battery heat schedules the Pi keeps are written in the section', async () => {
      const { page, says } = await open(desk);
      for (let i = 0; i < 18; i++) await dev({ add: { id: `bh-${1765390000 + i}`, type: 'battery_heat', days: 127, start: i * 10, one_time: false, enabled: false } });
      await says(/at most 20 of these\. Delete one to add another/, '.sc-heat .sc-full');
      await page.close();
    });

    await t.test('run once sends no other day\'s time', async () => {
      const { page, sent } = await open(desk);
      await page.locator('[data-item="bh-1765380000"] button:has-text("Edit")').click();
      await page.locator('dialog[open] [name="one_time"]').click();
      await page.locator('dialog[open] [name="start"]').fill('22:00');
      await page.locator('dialog[open] button[type="submit"]').click();
      await page.locator('dialog').waitFor({ state: 'detached' });
      assert.deepEqual([sent[0].args.start, sent[0].args.one_time, 'times' in sent[0].args], [1320, true, false]);
      await page.close();
    });

    await t.test('an end nobody knows is not called "not saved", and holds nothing', async () => {
      const { page, says } = await open(desk);
      const flip = (id) => page.locator(`[data-toggle="${id}"]`).evaluate((e) => e.click());
      await dev({ next: { status: 'failed', code: 'internal', msg: 'Pi restarted during the command; it may have happened' } });
      await flip('ch-1765300200');
      const row = '[data-item="ch-1765300200"]';
      await says(/We can't tell if it was saved: the Sentry USB restarted meanwhile/, row);
      assert.deepEqual([await page.locator(`${row} button:has-text("Try again")`).count(), await page.locator(`${row} button:has-text("Read the list again")`).count()], [0, 1]);
      const ended = await page.evaluate(() => fetch('/api/v1/cars/c1/schedules').then((r) => r.json()).then((d) => d.pending[0].at_ms));   // (by the server's clock, which is not this one)
      await dev({ car_read: { ok_ms: ended + 800 } });
      await says(/Not saved: the newest list does not show it/, row);
      assert.equal(await page.locator(`${row} button:has-text("Try again")`).count(), 1);
      // sent, and not read back from a sleeping car
      await page.waitForTimeout(1000);
      await dev({ next: { read_back: false } });
      await flip('pc-1765300900');
      await page.locator('dialog[open] button:has-text("Turn off")').click();
      await says(/Sent to the car\. The list shows it once/, '[data-item="pc-1765300900"]');
      assert.equal(await page.locator('[data-item="pc-1765300900"] button:has-text("Edit")').getAttribute('aria-disabled'), null);
      await page.locator('[data-item="pc-1765300900"] [aria-label="Put this note away"]').click();
      await page.close();
    });

    await t.test('the reader\'s own time is named, and follows what is typed', async () => {
      const far = await browser.newContext({ viewport: { width: 1440, height: 900 }, timezoneId: 'America/New_York' });
      const { page, says } = await open(far);
      const zoned = await page.locator('.sc-warm').innerText().then((x) => /In Eastern Time: 8:00\sAM to 11:00\sAM\./.test(x));
      if (zoned) {   // (an account with a zone of its own has no other one)
        await says(/Starts 5:00\sAM \(8:00\sAM Eastern Time\) · heats up to/, '[data-item="bh-1765380000"]');
        await page.locator('.sc-warm [name="start"]').fill('23:00');
        await page.locator('.sc-warm [name="end"]').fill('02:00');
        assert.match(await page.locator('.sc-warm').innerText(), /In Eastern Time: 2:00\sAM to 5:00\sAM the next day\./);
      } else assert.fail('no own time');
      assert.equal(await page.locator('.sc-warm .sc-nextday').isVisible(), true);
      await far.close();
    });

    await t.test('a form with something in it asks before it closes', async () => {
      const { page, sent } = await open(desk);
      const add = () => page.locator('.sc-heat button:has-text("Add")').click(), dialog = page.locator('dialog[open]');
      await add();
      await page.keyboard.press('Escape');
      await page.locator('dialog').waitFor({ state: 'detached' });   // (nothing was entered)
      await add();
      await dialog.locator('[name="name"]').fill('Early');
      for (const close of [() => page.keyboard.press('Escape'), () => dialog.locator('.dialog-head button').click(), () => dialog.locator('.form-actions button:has-text("Cancel")').click()]) {
        await close();
        await page.locator('dialog[open]:has-text("Close without saving?") button:has-text("Keep editing")').click();
        await page.waitForFunction(() => document.querySelectorAll('dialog[open]').length === 1);
        assert.equal(await dialog.locator('[name="name"]').inputValue(), 'Early');
      }
      // Cancel comes first, on the screen and for the Tab key
      assert.deepEqual(await dialog.locator('.form-actions button').allTextContents(), ['Cancel', 'Add']);
      await dialog.locator('.form-actions button:has-text("Cancel")').click();
      await page.locator('dialog[open] button:has-text("Close without saving")').last().click();
      await page.waitForFunction(() => !document.querySelector('dialog'));
      assert.equal(sent.length, 0);
      await page.close();
    });

    await t.test('a new schedule\'s place, and a wrong latitude', async () => {
      const { page, sent, says } = await open(desk);
      await page.locator('.sc-charge button:has-text("Add")').click();
      const where = page.locator('dialog[open] select[name="lat"]');
      assert.doesNotMatch((await where.locator('option').allTextContents()).join('|'), /as it is now/);
      await where.selectOption('pin');
      await page.locator('dialog[open] [name="pin_lat"]').fill('95');
      await page.locator('dialog[open] [name="pin_lon"]').fill('-122.4°');
      await page.locator('dialog[open] button[type="submit"]').click();
      await says(/Use a latitude from -90 to 90/, 'dialog[open] .sc-pin');
      assert.equal(await page.evaluate(() => document.activeElement.name), 'pin_lat');
      assert.equal(sent.length, 0);
      await page.close();
    });

    await t.test('the car drives off while a dialog is open', async () => {
      const { page, says } = await open(desk);
      await page.locator('[data-item="ch-1765300000"] button:has-text("Edit")').click();
      await page.locator('dialog[open] [name="start"]').fill('01:30');
      await dev({ gear: 'D' });
      await page.locator('dialog[open] button[type="submit"]').click();
      await says(/Leave this open and press Save again once it is parked/, 'dialog[open]');
      await page.close();
    });

    await t.test('a lost answer is no failure, and saving again adds nothing twice', async () => {
      const { page, says } = await open(desk);
      const keys = [];
      let lose = true;
      await page.route('**/schedules/commands', async (route) => {
        keys.push(route.request().headers()['idempotency-key']);
        if (!lose) { await route.continue(); return; }
        await route.fetch();
        await route.abort();
      });
      await page.locator('.sc-charge button:has-text("Add")').click();
      await page.locator('dialog[open] [name="start"]').fill('02:10');
      await page.locator('dialog[open] button[type="submit"]').click();
      await says(/It may have been saved/, 'dialog[open]');
      lose = false;
      await page.locator('dialog[open] button[type="submit"]').click();
      await page.waitForFunction(() => document.querySelectorAll('.sc-page [data-item]').length === 7);
      assert.equal(new Set(keys).size, 1);
      await page.close();
    });

    await t.test('with nowhere else to choose, the map is there from the start', async () => {
      const { page, sent, says } = await open(desk);
      await page.route('**/api/v1/places*', (r) => r.fulfill({ json: { items: [], more: false } }));
      await page.route('**/api/v1/cars/c1/now', async (r) => { const a = await r.fetch(); await r.fulfill({ json: { ...(await a.json()), location: null } }); });
      await page.reload();
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'schedules');
      await page.locator('.sc-charge button:has-text("Add")').click();
      await page.locator('dialog[open] .sc-pin').waitFor();
      await page.locator('dialog[open] [name="start"]').fill('02:10');
      await page.locator('dialog[open] button[type="submit"]').click();
      await says(/Choose where this schedule applies/, 'dialog[open]');
      assert.equal(sent.length, 0);
      await page.close();
    });

    await t.test('a day time typed half is said', async () => {
      const { page, sent, says } = await open(desk);
      await page.locator('.sc-heat button:has-text("Add")').click();
      await page.locator('dialog[open] [name="start"]').fill('05:00');
      await page.locator('dialog[open] .sc-fold summary').click();
      await page.locator('dialog[open] .sc-daytime input').first().focus();
      await page.keyboard.press('1');
      await page.locator('dialog[open] button[type="submit"]').click();
      await says(/is not a whole time/, 'dialog[open]');
      assert.equal(sent.length, 0);
      // (run once takes no other days' times: what is half typed there, and not shown, stops nothing)
      await page.locator('dialog[open] [name="one_time"]').click();
      await page.locator('dialog[open] button[type="submit"]').click();
      await page.locator('dialog').waitFor({ state: 'detached' });
      assert.deepEqual([sent.length, sent[0].args.one_time], [1, true]);
      await page.close();
    });

    await t.test('no start while the car is surely not plugged in', async () => {
      const { page, says } = await open(desk);
      const start = page.locator('button:has-text("Start heating")');
      await dev({ warmup: { state: 'unplugged', plugged_in: false } });
      await says(/Plug in the car first/, '.sc-live');
      assert.equal(await start.getAttribute('aria-disabled'), 'true');
      await dev({ warmup: { state: 'no_data', plugged_in: null } });
      await says(/No battery temperature yet/, '.sc-live');
      assert.equal(await start.getAttribute('aria-disabled'), null);
      await page.close();
    });

    await t.test('heating by hand', async () => {
      const { page, says } = await open(desk);
      await page.locator('button:has-text("Start heating")').click();
      await says(/Started by hand/, '.sc-live');
      await page.locator('button:has-text("Stop heating")').click();
      await says(/Stopped by hand\. It starts by itself again in the next set hours\./, '.sc-live');
      assert.doesNotMatch(await page.locator('.sc-live').innerText(), /watching the battery temperature|The car accepted it\. Heating starts now/);
      await page.close();
    });

    await t.test('a lost Stop, then Start, then Stop: each one is sent', async () => {
      const { page, says } = await open(desk);
      const keys = [], press = (text) => page.locator(`.sc-heat-btns button:has-text("${text}")`).click();
      let lose = false;
      await page.route('**/schedules/commands', async (route) => {
        keys.push([route.request().postDataJSON().verb, route.request().headers()['idempotency-key']]);
        if (!lose) { await route.continue(); return; }
        await route.fetch();
        await route.abort();
      });
      await press('Start heating');
      await says(/Started by hand/, '.sc-live');
      lose = true;
      await press('Stop heating');
      await says(/Stopped by hand/, '.sc-live');
      await says(/The car accepted the stop\./, '.sc-live');
      assert.equal(await page.locator('.sc-live').filter({ hasText: /No answer from the server/ }).count(), 0, 'it was found in the list');
      lose = false;
      await press('Start heating');
      await says(/Started by hand/, '.sc-live');
      await press('Stop heating');
      const stops = () => new Set(keys.filter(([v]) => v === 'warmup-test-stop').map(([, k]) => k)).size;
      for (let i = 0; i < 100 && stops() < 2; i++) await page.waitForTimeout(50);
      assert.equal(stops(), 2);
      await page.waitForFunction(() => !/Started by hand/.test(document.querySelector('.sc-live').textContent));
      await page.close();
    });

    await t.test('what went wrong after the page was left is said on the next one', async () => {
      const { page, sent } = await open(desk);
      /** Holds the next answer back until the page was left, then says no with `code`. */
      const leave = async (press, code) => {
        let asked, release;
        const came = new Promise((r) => { asked = r; }), held = new Promise((r) => { release = r; });
        await page.route('**/schedules/commands', async (route) => {
          asked();
          await held;
          await route.fulfill({ status: 409, contentType: 'application/json', body: JSON.stringify({ error: { code, message: 'No.' } }) });
        });
        await press();
        await came;
        await page.goBack();
        await page.waitForFunction(() => document.documentElement.dataset.ready === 'controls');
        release();
      };
      const again = async () => {
        await page.unroute('**/schedules/commands');
        await page.goForward();
        await page.waitForFunction(() => document.documentElement.dataset.ready === 'schedules');
      };
      await page.goto(`${server.origin}/cars/c1/controls`);
      await page.locator('.ct-panel--climate a:has-text("Schedules and battery warm-up")').click();
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'schedules');
      await leave(() => page.locator('.sc-heat-btns button:has-text("Start heating")').click(), 'pi_offline');
      await page.locator('.flash-note', { hasText: /Start heating: not done\. The Sentry USB is offline/ }).waitFor();
      await again();
      await leave(async () => {
        await page.locator('[data-item="ch-1765300000"] button:has-text("Edit")').click();
        await page.locator('dialog[open] [name="start"]').fill('01:30');
        await page.locator('dialog[open] button:has-text("Save")').click();
      }, 'changed_on_pi');
      await page.locator('.flash-note', { hasText: /not saved\. It changed on the Sentry USB or in the car first/ }).waitFor();
      assert.deepEqual([await page.locator('dialog[open]').count(), sent.length], [0, 2]);
      await page.close();
    });

    await t.test('the same press again after a lost answer is told as the one before', async () => {
      const { page, says } = await open(desk);
      const keys = [], list = '**/api/v1/cars/c1/schedules';
      let lose = true;
      await page.route('**/schedules/commands', async (route) => {
        keys.push(route.request().headers()['idempotency-key']);
        if (!lose) { await route.continue(); return; }
        // (it arrives, and a proxy answers for the server)
        await route.fetch();
        await route.fulfill({ status: 502, contentType: 'text/html', body: '<h1>Bad gateway</h1>' });
      });
      await page.route(list, (route) => route.abort());
      await page.locator('.sc-heat-btns button:has-text("Start heating")').click();
      await says(/No answer from the server\. It may have happened/, '.sc-live');
      // (its own news is over: nothing reads the list any more before the next press)
      await says(/Started by hand/, '.sc-live');
      await page.waitForTimeout(1000);
      lose = false;
      await page.unroute(list);
      await page.locator('.sc-live .sc-job button:has-text("Try again")').click();
      await says(/Nothing new was sent: your press of .* had arrived\. The car accepted it then\. Press again/, '.sc-live');
      assert.equal(new Set(keys).size, 1);
      await page.close();
    });

    await t.test('the way here from the Controls tab', async () => {
      const { page } = await open(desk);
      await page.goto(`${server.origin}/cars/c1/controls`);
      await page.locator('.ct-panel--climate a:has-text("Schedules and battery warm-up")').click();
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'schedules');
      assert.match(page.url(), /\/cars\/c1\/schedules$/);
      await page.close();
    });

    await t.test('a Start that waits is not sent after a Stop', async () => {
      const { page, says } = await open(desk);
      // (the change before it stays under way for the whole test, however slow the machine: the Start never has its turn)
      await dev({ step_ms: 60000 });
      await page.locator('[data-toggle="ch-1765300200"]').evaluate((e) => e.click());
      // (each press is made once the server has the one before: two sent at once may arrive the other way round)
      await says(/Saving…|hasn't answered yet/, '[data-item="ch-1765300200"]');
      await page.locator('.sc-heat-btns button:has-text("Start heating")').click();
      await says(/Start heating: Waiting for the command before it/, '.sc-live');
      // the server says what became of the Start before it answers the Stop: the answer comes after that news here, and
      // must not take the note away
      let letGo = null;
      const told = new Promise((r) => { letGo = r; });
      await page.route('**/schedules/commands', async (route) => {
        const response = await route.fetch();
        await told;
        await route.fulfill({ response });
      });
      await page.locator('.sc-heat-btns button:has-text("Stop")').first().click();
      await says(/Not sent: you pressed Stop after it\./, '.sc-live');
      letGo();
      // (the list has the Stop before its answer comes: the answer is in once nothing says "Sending" any more)
      await page.locator('.sc-live .sc-job', { hasText: /Sending/ }).waitFor({ state: 'detached' });
      await says(/Stop heating: Waiting for the command before it/, '.sc-live');
      assert.equal(await page.locator('.sc-live .sc-job', { hasText: /Not sent: you pressed Stop after it\./ }).count(), 1);
      assert.equal(await page.locator('.sc-live button:has-text("Try again")').count(), 0);
      await page.close();
    });

    await t.test('a Sentry USB without a time zone', async () => {
      const { page, says, errors } = await open(desk, 'no-zone');
      await says(/time zone/);
      await says(/It does that again by itself once its time zone is set/);
      assert.equal(await page.locator('.sc-page').filter({ hasText: /Open Car control/ }).count(), 0, 'nothing is turned off here');
      assert.deepEqual(errors, []);
      await page.close();
    });

    await t.test('what stops an edit', async () => {
      for (const [scene, text, pi] of [['offline', /The Sentry USB is offline/, true], ['driving', /not in Park/, false], ['no-ble', /Bluetooth/, false], ['pi-off', /Control is off on the Sentry USB/, true]]) {
        const { page, says } = await open(desk, scene);
        await says(text);
        const off = (id) => page.locator(`[data-toggle="${id}"]`).getAttribute('aria-disabled').then((x) => x === 'true');
        assert.equal(await off('ch-1765300000'), true, scene);
        assert.equal(await off('bh-1765380000'), pi, scene);
        await page.close();
      }
    });

    await t.test('it fits', async () => {
      for (const opts of [{ viewport: { width: 1440, height: 900 } }, { ...playwright.devices['iPhone 13'], viewport: { width: 375, height: 812 } }]) {
        for (const colorScheme of ['dark', 'light']) {
          const context = await browser.newContext({ ...opts, colorScheme });
          for (const scene of ['ready', 'older', 'trouble', 'offline', 'waiting', 'sharing-off']) {
            const { page, errors } = await open(context, scene);
            assert.equal(await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth), 0, `${scene} ${opts.viewport.width}`);
            assert.deepEqual(errors, []);
            await page.close();
          }
          await context.close();
        }
      }
    });
  } finally {
    await browser.close();
    await server.stop();
  }
});
