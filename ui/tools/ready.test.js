// "Ready to drive" on the Schedules page (docs/car-control.md, J.10) in Chromium on the dev API server: a time added with
// its checks, the Heat battery button and the switch, a limit that stands above the everyday one, what is off and why, the
// panel where the Sentry USB shares no schedules, opening the page changes nothing, and no sideways scroll.
// Run: node --test ui/tools/ready.test.js. Skipped without Playwright.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const skip = !playwright && 'Playwright is not installed';

function devServer() {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'),
      '--port', '0', '--schedules', 'ready', '--control', 'ok'], { stdio: ['ignore', 'pipe', 'pipe'] });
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

test('Ready to drive', { skip, timeout: 120000 }, async (t) => {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  const dev = (body, to = 'ready') => fetch(`${server.origin}/__dev/${to}`, { method: 'POST', body: JSON.stringify(body) }).then((r) => assert.ok(r.ok));
  const open = async (context, scene) => {
    await dev({ clear: true, set_times: true, ...scene });
    const page = await context.newPage(), sent = [], errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    page.on('request', (r) => { if (r.method() !== 'GET' && /\/control\/ready|\/commands$/.test(r.url())) sent.push([r.method(), r.postDataJSON()]); });
    await page.goto(`${server.origin}/cars/c1/schedules`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'schedules', null, { timeout: 30000 });
    return { page, sent, errors, says: (re) => page.locator('.rd-panel').filter({ hasText: re }).first().waitFor({ timeout: 8000 }) };
  };
  try {
    const desk = await browser.newContext({ viewport: { width: 1440, height: 900 } });

    await t.test('a time is added, checked first, and deleted', async () => {
      const { page, sent, errors, says } = await open(desk, {});
      await page.getByRole('button', { name: 'Add a time to be ready' }).click();
      const dialog = page.locator('dialog[open]');
      await dialog.getByLabel('Everyday limit (%)').fill('95');
      await dialog.getByRole('button', { name: 'Add', exact: true }).click();
      await dialog.getByText('Must be lower than what it charges to.').waitFor();
      assert.deepEqual(sent, []);
      await dialog.getByLabel('Everyday limit (%)').fill('75');
      assert.equal(await dialog.getByLabel(/^Heat to/).isVisible(), false);
      await dialog.getByLabel('Heat the battery too').check();
      const to = dialog.getByLabel(/^Heat to/), f = (await dialog.locator('label', { hasText: 'Heat to (' }).textContent()).includes('F');
      assert.equal(await to.inputValue(), f ? '77' : '25.0');
      await to.fill('120');
      await dialog.getByRole('button', { name: 'Add', exact: true }).click();
      await dialog.getByText(/^From (50|10)/).waitFor();
      assert.deepEqual(sent, []);
      await to.fill(f ? '86' : '30');
      await dialog.getByRole('button', { name: 'Add', exact: true }).click();
      await says(/90% and warm by 7:00 AM/);
      assert.deepEqual(sent, [['POST', { on: true, once: false, days: 62, minute: 420, pct: 90, back_pct: 75, heat: true, heat_to_dc: 300 }]]);
      await page.getByRole('button', { name: 'Delete 90% and warm by 7:00 AM' }).click();
      await page.locator('dialog[open]').getByRole('button', { name: 'Delete' }).click();
      await says(/None/);
      assert.deepEqual(errors, []);
      await page.close();
    });

    await t.test('the Heat battery button and the switch', async () => {
      const { page, sent, says } = await open(desk, { add: {} });
      assert.deepEqual(sent, [], 'opening the page sends nothing');
      const heat = page.locator('.rd-heat');
      assert.equal(await heat.getAttribute('aria-pressed'), 'false');
      await heat.click();
      await says(/90% and warm by 7:00 AM/);
      assert.equal(await heat.getAttribute('aria-pressed'), 'true');
      await says(/Heats the battery to .* from 6:15 AM/);
      await page.locator('[data-ready-on]').uncheck({ force: true });
      await page.waitForFunction(() => document.querySelector('.rd-item.is-off'));
      assert.deepEqual(sent.map(([m, b]) => [m, b.heat, b.on]), [['PUT', true, true], ['PUT', true, false]]);
      await page.close();
    });

    await t.test('a limit above the everyday one is said, and set back at a press', async () => {
      const { page, sent, says } = await open(desk, { add: {}, car: { limit_pct: 90 } });
      await says(/limit is 90% now, so it charges past 80%/);
      await page.getByRole('button', { name: 'Set it to 80%' }).click();
      await page.waitForFunction(() => document.querySelector('.flash, [class*=flash]')?.textContent.includes('80%'));
      assert.deepEqual(sent, [['POST', { verb: 'set-charge-limit', args: { pct: 80 } }]]);
      await page.close();
    });

    await t.test('what is held up or off says why', async () => {
      const { page, says } = await open(desk, { add: { heat: true }, shown: { 1: { phase: 'starting', why: 'pi_offline', heat_why: 'car_refused' } } });
      await says(/the Sentry USB is offline\. It is tried again by itself/);
      await says(/The car refused to heat its battery/);
      await page.close();
      const b = await open(desk, { add: {}, set_times: false });
      await b.says(/“Commands at set times” is off for this car/);
      assert.equal(await b.page.locator('.rd-panel a[href^="/settings/car-control"]').count(), 1);
      await b.page.close();
    });

    await t.test('it stands also where the Sentry USB shares no schedules', async () => {
      await dev({ scene: 'sharing-off' }, 'schedules');
      const { page, says } = await open(desk, { add: {} });
      await says(/90% by 7:00 AM/);
      await page.close();
      await dev({ scene: 'ready' }, 'schedules');
    });

    await t.test('a phone: nothing is wider than the screen', async () => {
      const phone = await browser.newContext({ viewport: { width: 360, height: 780 }, isMobile: true, hasTouch: true });
      const { page } = await open(phone, { add: { heat: true }, car: { limit_pct: 90 } });
      assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
      await phone.close();
    });
  } finally { await browser.close(); await server.stop(); }
});
