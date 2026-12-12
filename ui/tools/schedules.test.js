// The Schedules tab (docs/car-control.md, S.6) in Chromium on the dev API server (`--schedules ready`): its sections and
// rows, a name from the car shown as text only, nothing sent by opening it or by the Pi's news (no echo), turning one off
// asks first, an edit kept and done again after "changed on the Pi", the warm-up's heating and its held text, the states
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
      assert.deepEqual(sent.map((s) => [s.args.start, s.args.base_version]), [[90, 412], [90, 413]]);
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

    await t.test('heating by hand', async () => {
      const { page, says } = await open(desk);
      await page.locator('button:has-text("Start heating")').click();
      await says(/Started by hand/, '.sc-live');
      await page.locator('button:has-text("Stop heating")').click();
      await says(/Stopped until the next window/, '.sc-live');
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
      await says(/Stopped until the next window/, '.sc-live');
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
