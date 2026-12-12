// A car's Controls tab (docs/car-control.md, H and K.4), in Chromium on the dev API server:
//   - Unlock is in another panel than Lock, and the last row of it;
//   - a T0 command is sent at once and confirmed under its button; a T1 and a T2 one ask first, naming the car and
//     with only the steps that are on, and nothing is sent before the answer;
//   - the words of the car are text, never markup;
//   - offline and not in Park have their banner and turn the buttons off;
//   - no state makes the page wider than a phone.
// Run: node --test ui/tools/controls.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const SKIP = !playwright && 'Playwright is not installed';

function devServer() {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'), '--port', '0', '--control', 'ok'], { cwd: path.dirname(UI_DIR), stdio: ['ignore', 'pipe', 'pipe'] });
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

test('the Controls tab', { skip: SKIP, timeout: 180000 }, async (t) => {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  try {
    const page = await (await browser.newContext({ viewport: { width: 1440, height: 900 } })).newPage();
    const faults = [], sent = [];
    page.on('pageerror', (e) => faults.push(String(e)));
    page.on('dialog', (d) => { faults.push(`a dialog of the browser: ${d.message()}`); d.dismiss(); });
    page.on('request', (r) => { if (r.method() === 'POST' && r.url().endsWith('/commands')) sent.push(r.postDataJSON()); });
    const open = async (scenario) => {
      const r = await page.request.post(`${server.origin}/__dev/control`, { data: { scenario } });
      assert.equal(r.status(), 200, scenario);
      sent.length = 0;
      await page.goto(`${server.origin}/cars/c1/controls`);
      await page.waitForSelector('.ct-chip');
    };
    const button = (row, text) => page.locator(`[data-row="${row}"]`).getByRole('button', { name: text, exact: true });
    const said = (row, state) => page.waitForSelector(`[data-row="${row}"] [data-state="${state}"]`, { timeout: 20000 });
    const dialog = page.locator('dialog[open]');

    await t.test('unlock stands apart', async () => {
      await open('ok');
      const panels = await page.evaluate(() => ['lock', 'unlock'].map((r) => [...document.querySelectorAll('.ct-panel')].indexOf(document.querySelector(`[data-row="${r}"]`).closest('.ct-panel'))));
      assert.ok(panels[0] >= 0 && panels[1] >= 0 && panels[0] !== panels[1], String(panels));
    });

    await t.test('T0 goes at once; T2 asks first', async () => {
      await button('climate', 'On').click();
      assert.equal(await dialog.count(), 0);
      await said('climate', 'confirmed');
      assert.deepEqual(sent.map((b) => b.verb), ['climate-on']);
      await button('unlock', 'Unlock').click();
      await dialog.waitFor();
      assert.match(await dialog.innerText(), /Unlock Comet\?/);
      assert.equal(await dialog.locator('input:visible').count(), 0, 'a confirm only');
      assert.equal(sent.length, 1);
      await dialog.getByRole('button', { name: 'Unlock', exact: true }).click();
      await said('unlock', 'reported');
      assert.deepEqual(sent.map((b) => b.verb), ['climate-on', 'unlock']);
    });

    await t.test('the steps that are on, and no others', async () => {
      await open('steps');
      await button('unlock', 'Unlock').click();
      await dialog.waitFor();
      assert.equal(await dialog.locator('input:visible').count(), 3);
      await page.keyboard.press('Escape');
      await button('port', 'Close').click();
      await dialog.waitFor();
      assert.equal(await dialog.locator('input:visible').count(), 0, 'T1 never asks for more than a confirm');
      assert.equal(sent.length, 0);
    });

    await t.test('the words of the car are text', async () => {
      await open('refused');
      await button('climate', 'On').click();
      await said('climate', 'failed');
      assert.match(await page.locator('[data-row="climate"]').innerText(), /<img src=x onerror=/);
      assert.equal(await page.locator('.ct-page img').count(), 0);
    });

    await t.test('a PIN, a key and a name are checked before they are sent', async () => {
      await open('ok');
      await page.evaluate(() => document.querySelectorAll('details.ct-more').forEach((d) => { d.open = true; }));
      for (const [row, name, field, wrong, text] of [['valet', 'On', 'pin', '12', null], ['keys', 'Remove', 'pub', 'not a key', /not a public key/], ['rename', 'Rename', 'name', '   ', null]]) {
        await button(row, name).click();
        await dialog.waitFor();
        await dialog.locator(`[name="${field}"]`).fill(wrong);
        await dialog.locator('button[type="submit"]').click();
        if (text) await dialog.locator('.form-error', { hasText: text }).waitFor();
        assert.equal(await dialog.count(), 1, row);
        await page.keyboard.press('Escape');
      }
      assert.equal(sent.length, 0);
      await button('rename', 'Rename').click();
      await dialog.locator('[name="name"]').fill(' Comet Two ');
      await dialog.locator('button[type="submit"]').click();
      await said('rename', 'done');
      assert.deepEqual(sent.map((b) => b.args), [{ name: 'Comet Two' }]);
    });

    await t.test('a state that stops commands says so and turns the buttons off', async () => {
      for (const [scenario, code] of [['offline', 'pi_offline'], ['driving', 'not_in_park'], ['bad-signature', 'bad_signature']]) {
        await open(scenario);
        await page.waitForSelector(`.ct-banner[data-code="${code}"]`);
        // (off by aria-disabled: it keeps the focus, and the panel says why)
        assert.equal(await button('lock', 'Lock').getAttribute('aria-disabled'), 'true', scenario);
        assert.notEqual(await page.locator('#ct-security-why').textContent(), '', scenario);
        await button('lock', 'Lock').evaluate((e) => e.click());
      }
      assert.equal(sent.length, 0);
      await open('offline');
      const said = await page.locator('.ct-page > [role="status"]').textContent();
      assert.match(said, /offline/);
      assert.doesNotMatch(said, /ago/, 'what is read out loud does not count up');
      assert.equal(await page.locator('.ct-banners').getAttribute('aria-live'), null);
    });

    await t.test('asked again for a car code: what was chosen stays', async () => {
      await open('ok');
      await open('pi-car-code');
      await page.evaluate(() => document.querySelectorAll('details.ct-more').forEach((d) => { d.open = true; }));
      await button('keys', 'Add').click();
      await dialog.locator('[name="pub"]').fill(`B${'A'.repeat(86)}`);
      await dialog.locator('[name="role"]').selectOption('vehicle_monitor');
      await dialog.locator('button[type="submit"]').click();
      await dialog.locator('.form-message', { hasText: 'now asks for the car code' }).waitFor({ timeout: 20000 });
      assert.equal(await dialog.locator('[name="role"]').inputValue(), 'vehicle_monitor');
      await page.keyboard.press('Escape');
    });

    await t.test('a lost answer: the command is found, and no press sends it twice', async () => {
      await open('ok');
      const keys = [];
      let mode = 'lost';
      await page.route('**/cars/c1/commands', async (route) => {
        if (route.request().method() !== 'POST') { await route.continue(); return; }
        keys.push(route.request().headers()['idempotency-key']);
        if (mode === 'lost') await route.fetch();
        if (mode === 'ok') await route.continue(); else await route.abort();
      });
      await button('climate', 'On').click();
      await said('climate', 'confirmed');
      assert.equal(new Set(keys).size, 1);
      // it never arrived: the next press is the same one again
      mode = 'down'; keys.length = 0;
      await button('climate', 'Off').click();
      await said('climate', 'refused');
      mode = 'ok';
      await button('climate', 'Off').click();
      await said('climate', 'confirmed');
      assert.equal(new Set(keys).size, 1);
      await button('climate', 'On').click();
      await page.waitForFunction(() => document.querySelector('[data-row="climate"] .ct-state')?.dataset.state);
      assert.equal(new Set(keys).size, 2, 'and the one after it a new one');
      await page.unroute('**/cars/c1/commands');
    });

    await t.test('a question goes with its page', async () => {
      await open('ok');
      await page.evaluate(() => { const a = document.createElement('a'); a.href = '/cars/c1/battery'; a.id = 'away'; a.textContent = 'x'; document.querySelector('main').append(a); a.click(); });
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'battery');
      await page.goBack();
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'controls');
      await button('unlock', 'Unlock').click();
      await dialog.waitFor();
      await page.goForward();
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'battery');
      assert.equal(await dialog.count(), 0);
    });

    await t.test('a question goes with its page while its command is sent too', async () => {
      await page.goBack();
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'controls');
      let asked, release;
      const came = new Promise((r) => { asked = r; }), held = new Promise((r) => { release = r; });
      await page.route('**/cars/c1/commands', async (route) => {
        if (route.request().method() !== 'POST') { await route.continue(); return; }
        asked();
        await held;
        await route.abort().catch(() => {});   // (the page has given it up)
      });
      await button('unlock', 'Unlock').click();
      await dialog.getByRole('button', { name: 'Unlock', exact: true }).click();
      await came;
      await page.goForward();
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'battery');
      await page.locator('.flash-note', { hasText: /Unlock: you left the page .* may have been sent/ }).waitFor();
      assert.equal(await dialog.count(), 0);
      release();
      await page.unroute('**/cars/c1/commands');
    });

    await t.test('a lost On, then Off, then On: the second On is sent', async () => {
      await open('ok');
      const keys = [];
      let lose = true;
      const on = () => new Set(keys.filter(([v]) => v === 'climate-on').map(([, k]) => k)).size;
      await page.route('**/cars/c1/commands*', async (route) => {
        // (the history can't be read either, so nothing tells that the first one arrived)
        if (route.request().method() !== 'POST') { await route.abort(); return; }
        keys.push([route.request().postDataJSON().verb, route.request().headers()['idempotency-key']]);
        if (lose) { await route.fetch(); await route.abort(); } else await route.continue();
      });
      await button('climate', 'On').click();
      await said('climate', 'refused');
      lose = false;
      await button('climate', 'Off').click();
      await said('climate', 'confirmed');
      await button('climate', 'On').click();
      for (let i = 0; i < 100 && on() < 2; i++) await page.waitForTimeout(50);
      assert.equal(on(), 2);
      await said('climate', 'confirmed');
      assert.doesNotMatch(await page.locator('[data-row="climate"]').innerText(), /Nothing new was sent/);
      await page.unroute('**/cars/c1/commands*');
    });

    await t.test('a proxy that answers for the server leaves open what happened', async () => {
      await open('ok');
      const keys = [];
      let mode = 'proxy';
      await page.route('**/cars/c1/commands*', async (route) => {
        if (route.request().method() !== 'POST') { if (mode === 'ok') await route.continue(); else await route.abort(); return; }
        keys.push(route.request().headers()['idempotency-key']);
        if (mode === 'ok') { await route.continue(); return; }
        await route.fetch();
        await route.fulfill({ status: 502, contentType: 'text/html', body: '<h1>Bad gateway</h1>' });
      });
      await button('climate', 'On').click();
      await said('climate', 'refused');
      assert.match(await page.locator('[data-row="climate"] .ct-state').innerText(), /may have been sent/);
      await page.waitForTimeout(1000);   // (the reads of the history that its end brought are over)
      mode = 'ok';
      await button('climate', 'On').click();
      await page.locator('[data-row="climate"] .ct-state', { hasText: /Nothing new was sent: your press of/ }).waitFor();
      assert.equal(new Set(keys).size, 1);
      await page.unroute('**/cars/c1/commands*');
    });

    await t.test('no state is wider than a phone', async () => {
      await page.setViewportSize({ width: 375, height: 800 });
      for (const s of ['ok', 'takeover', 'bad-signature', 'unpaired', 'off', 'never-heard']) {
        await open(s);
        const [w, iw] = await page.evaluate(() => [document.documentElement.scrollWidth, window.innerWidth]);
        assert.ok(w <= iw, `${s}: ${w} > ${iw}`);
      }
    });
    assert.deepEqual(faults, []);
  } finally {
    await browser.close();
    await server.stop();
  }
});
