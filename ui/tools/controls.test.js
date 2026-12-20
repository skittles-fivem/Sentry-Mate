// A car's Controls tab (docs/car-control.md, H and K.4), in Chromium on the dev API server:
//   - Unlock is in another panel than Lock, and the last row of it;
//   - a T0 command is sent at once and confirmed under its button; a T1 and a T2 one ask first, naming the car and
//     with only the steps that are on, and nothing is sent before the answer;
//   - the words of the car are text, never markup;
//   - a row shows the last value anybody said, or none, and one line says that some show none; what the car lacks is not there;
//   - what was chosen and unfolded stays when the car's logs say late what it has;
//   - Schedules stands right under Controls in the menu, for an admin with its group off too, and says where to turn it on;
//   - offline and not in Park have their banner and turn the buttons off;
//   - a slider that nobody said a value for shows no number and sends none; what was chosen stays until the car took it;
//   - only the row of a running command waits for it; what else is pressed waits its turn on the server;
//   - each warning has its way out and its own "I have checked it"; a server that is gone is not a Sentry USB that is offline;
//   - an account that can't answer a step is told so before it types anything;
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

function devServer(...args) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'), '--port', '0', '--control', 'ok', ...args], { cwd: path.dirname(UI_DIR), stdio: ['ignore', 'pipe', 'pipe'] });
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
    const button = (row, text) => page.locator(`[data-row="${row}"] button`).filter({ hasText: new RegExp(`^${text}$`) });
    const said = (row, state) => page.waitForSelector(`[data-row="${row}"] [data-state="${state}"]`, { timeout: 20000 });
    const dialog = page.locator('dialog[open]');
    // (a question takes no yes in its first moment: that is the second half of a double press)
    const yes = async () => { await dialog.waitFor(); await page.waitForTimeout(450); await dialog.locator('button[type="submit"]').click(); };
    const ready = () => page.waitForFunction(() => document.documentElement.dataset.ready === 'controls');

    await t.test('unlock stands apart', async () => {
      await open('ok');
      const panels = await page.evaluate(() => ['lock', 'unlock'].map((r) => [...document.querySelectorAll('.ct-panel')].indexOf(document.querySelector(`[data-row="${r}"]`).closest('.ct-panel'))));
      assert.ok(panels[0] >= 0 && panels[1] >= 0 && panels[0] !== panels[1], String(panels));
    });

    await t.test('the last values of the logs, and no row that says it is not known', async () => {
      await open('never-heard');
      const row = (id) => page.locator(`[data-row="${id}"]`);
      await page.evaluate(() => document.querySelectorAll('details.ct-more').forEach((d) => { d.open = true; }));
      // (where a value is from and its age: on the value, not in a line of every row)
      await page.waitForFunction(() => /^Car log · .* ago$/.test(document.querySelector('[data-row="p2d"] .ct-val').title));
      assert.doesNotMatch(await page.locator('.ct-grid:not(.ct-logs)').innerText(), /Car log|Live CAN|Bluetooth/);
      assert.equal(await row('speed-limit').locator('.ct-val').innerText(), '137 km/h');
      assert.equal(await row('temp').locator('.ct-val').innerText() !== '', true);
      assert.deepEqual([await row('low-power').locator('.ct-val').innerText(), await row('low-power').locator('.ct-val').isVisible()], ['', false]);
      assert.doesNotMatch(await page.locator('.ct-page').innerText(), /not known/i);
      await page.locator('.ct-unsaid', { hasText: /Some rows show no value/ }).waitFor();
      // (a Model Y: no powered doors, sunroof or bed cover, and no third row to heat)
      for (const id of ['door', 'auto-secure', 'sunroof', 'tonneau']) assert.equal(await row(id).count(), 0, id);
      assert.deepEqual([await row('seat-cool').count(), await row('seat-heat').locator('option').count(), await row('homelink').count()], [1, 5, 1]);
    });

    await t.test('what comes late of the logs takes nothing away that was chosen', async () => {
      let release, n = 0;
      const held = new Promise((r) => { release = r; });
      await page.route('**/control/last-known', async (route) => { n += 1; await held; const r = await route.fetch(); await route.fulfill({ json: { ...(await r.json()), fitted: { homelink: false, rear_seat_heat: false } } }); });
      await open('ok');
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'controls');   // (the page does not wait for it)
      await page.locator('#ct-admin summary').click();
      await page.locator('[data-row="keeper"] select').selectOption('camp');
      await page.locator('[data-row="temp"] input').fill('255');
      await page.locator('[data-row="seat-heat"] select').selectOption('fr');
      await page.locator('[data-row="temp"] input').focus();
      release();
      await page.locator('[data-row="homelink"]').waitFor({ state: 'detached' });
      assert.deepEqual(await page.evaluate(() => ({
        open: [...document.querySelectorAll('details.ct-more[open]')].map((d) => d.closest('.ct-panel').id), focus: document.activeElement.closest('[data-row]')?.dataset.row,
        values: ['keeper select', 'temp input', 'seat-heat select'].map((x) => { const [r, el] = x.split(' '); return document.querySelector(`[data-row="${r}"] ${el}`).value; }),
        seats: document.querySelectorAll('[data-row="seat-heat"] option').length,
      })), { open: ['ct-admin'], focus: 'temp', values: ['camp', '255', 'fr'], seats: 2 });
      assert.equal(n, 1);
      await page.unroute('**/control/last-known');
      // a server that can't read the logs now: the page stands all the same
      await page.route('**/control/last-known', (route) => route.fulfill({ status: 503, contentType: 'application/json', body: JSON.stringify({ error: { code: 'starting', message: 'Not now.' } }) }));
      await open('ok');
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'controls');
      await page.waitForTimeout(500);
      assert.deepEqual([await page.locator('.flash-note').count(), await page.locator('[data-row="homelink"]').count()], [0, 1]);
      await page.unroute('**/control/last-known');
    });

    await t.test('Schedules is under Controls for an admin, and says where to turn it on', async () => {
      const menu = (p) => p.evaluate(() => [...document.querySelectorAll('a.nav-link')].filter((a) => !a.hidden).map((a) => new URL(a.href).pathname));
      await open('ok');
      await page.waitForFunction(() => document.querySelector('a.nav-link[href$="/cars/c1/schedules"]:not([hidden])'));
      const list = await menu(page);
      assert.equal(list[list.indexOf('/cars/c1/controls') + 1], '/cars/c1/schedules', String(list));
      assert.equal(await page.locator('#ct-climate a:has-text("Schedules and battery warm-up")').count(), 1);
      await page.goto(`${server.origin}/cars/c1/schedules`);
      await page.getByRole('link', { name: 'Open Car control' }).click();
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-car-control');
      assert.match(page.url(), /\/settings\/car-control\?car=c1$/);
      // a car that nobody set up for control has no Schedules, and Controls only for the admin who can set it up there
      await page.goto(`${server.origin}/cars/c2`);
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'car');
      assert.deepEqual((await menu(page)).filter((x) => /controls|schedules/.test(x)), ['/cars/c2/controls']);
      // nor has an account that may not see the schedules, where an admin has both
      const watch = await devServer('--role', 'watch');
      try {
        const p = await (await browser.newContext()).newPage();
        await p.goto(`${watch.origin}/cars/c1/controls`);
        await p.waitForFunction(() => document.documentElement.dataset.ready === 'controls');
        assert.deepEqual((await menu(p)).filter((x) => /controls|schedules/.test(x)), ['/cars/c1/controls']);
        assert.equal(await p.locator('a:has-text("Schedules and battery warm-up")').count(), 0);
      } finally { await watch.stop(); }
    });

    await t.test('T0 goes at once; T2 asks first', async () => {
      await open('ok');
      await button('climate', 'On').click();
      assert.equal(await dialog.count(), 0);
      await said('climate', 'confirmed');
      assert.deepEqual(sent.map((b) => b.verb), ['climate-on']);
      await button('unlock', 'Unlock').click();
      await dialog.waitFor();
      assert.match(await dialog.innerText(), /Unlock Comet\?/);
      assert.equal(await dialog.locator('input:visible').count(), 0, 'a confirm only');
      assert.equal(sent.length, 1);
      await yes();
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

    await t.test('away from home the password is asked for, with why', async () => {
      await open('outside');
      await button('unlock', 'Unlock').click();
      await dialog.waitFor();
      assert.equal(await dialog.locator('input:visible').count(), 1);
      assert.match(await dialog.innerText(), /not on your home network/);
      await dialog.locator('[name="password"]').fill('sentry-mate-dev');
      await yes();
      await said('unlock', 'reported');
      assert.deepEqual(sent.map((b) => [b.verb, b.confirm]), [['unlock', { password: 'sentry-mate-dev' }]]);
      // the phone left home with the page open: the server asks, and the field comes in the same question
      await open('ok');
      await ready();
      await button('unlock', 'Unlock').click();
      await dialog.waitFor();
      let asked = false;
      const ask = async (route) => {
        if (asked || route.request().method() !== 'POST') { await route.continue(); return; }
        asked = true;
        await route.fulfill({ status: 403, contentType: 'application/json', body: JSON.stringify({ error: { code: 'step_needed', message: 'This command asks for more before it is sent.', needs: ['password'] } }) });
      };
      await page.route('**/cars/c1/commands', ask);
      await yes();
      await dialog.locator('[name="password"]').waitFor();
      await page.unroute('**/cars/c1/commands', ask);
      await page.keyboard.press('Escape');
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
        await yes();
        if (text) await dialog.locator('.form-error', { hasText: text }).waitFor();
        assert.equal(await dialog.count(), 1, row);
        await page.keyboard.press('Escape');
      }
      assert.equal(sent.length, 0);
      await button('rename', 'Rename').click();
      await dialog.locator('[name="name"]').fill(' Comet Two ');
      await yes();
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
      await page.waitForSelector('.ct-banner[data-code="pi_offline"]');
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
      await yes();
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

    await t.test('a slider without a value shows no number and sends none', async () => {
      const row = page.locator('[data-row="temp"]');
      // (nobody says the temperature: not the Sentry USB, the Overview or a log)
      await page.route('**/cars/c1/now', async (route) => { const a = await route.fetch(); const d = await a.json(); for (const k of ['setpoint_left_c', 'setpoint_right_c']) d[k] = null; await route.fulfill({ json: d }); });
      await page.route('**/cars/c1/control', async (route) => { if (route.request().method() !== 'GET') { await route.continue(); return; } const a = await route.fetch(); const d = await a.json(); delete d.car_state.set_dc; await route.fulfill({ json: d }); });
      await page.route('**/control/last-known', async (route) => { const a = await route.fetch(); const d = await a.json(); delete d.state.set_dc; await route.fulfill({ json: d }); });
      await page.addInitScript(() => { window.EventSource = undefined; });
      await open('ok');
      await ready();
      assert.equal(await row.locator('.ct-out').innerText(), '–');
      assert.deepEqual([await button('temp', 'Set').getAttribute('aria-disabled'), await button('temp', 'Set').getAttribute('title')], ['true', 'Choose a value first.']);
      await row.locator('input').fill('215');
      assert.equal(await row.locator('.ct-out').innerText(), '21.5 °C');
      await button('temp', 'Set').click();
      await page.waitForFunction(() => document.querySelector('[data-row="temp"] .ct-state')?.dataset.state);
      assert.deepEqual(sent.map((b) => b.args), [{ driver_dc: 215, passenger_dc: 215 }]);
      for (const x of ['**/cars/c1/now', '**/cars/c1/control', '**/control/last-known']) await page.unroute(x);
    });

    await t.test('what was chosen stays after the car refused it', async () => {
      await open('refused');
      await page.locator('[data-row="limit"] input').fill('65');
      await button('limit', 'Set').click();
      await said('limit', 'failed');
      await page.waitForTimeout(1500);
      assert.equal(await page.locator('[data-row="limit"] input').inputValue(), '65');
    });

    await t.test('only the row of a running command waits for it', async () => {
      await open('ok');
      await button('charge', 'Start').click();
      assert.equal(await button('charge', 'Stop').getAttribute('aria-disabled'), 'true');
      assert.equal(await button('lock', 'Lock').getAttribute('aria-disabled'), null);
      await button('climate', 'On').click();
      await page.locator('[data-row="climate"] [data-state="waiting"]', { hasText: 'Waiting for the command before it' }).waitFor();
      await said('climate', 'confirmed');
      await open('ok');
      for (let i = 0; i < 3; i++) await button('volume', 'Louder').click();
      for (let i = 0; i < 100 && sent.length < 3; i++) await page.waitForTimeout(50);
      assert.deepEqual(sent.map((b) => b.args), [{ delta: 1 }, { delta: 1 }, { delta: 1 }]);
    });

    await t.test('a double press is no yes', async () => {
      await open('ok');
      await button('unlock', 'Unlock').click();
      await dialog.waitFor();
      await dialog.locator('button[type="submit"]').evaluate((b) => b.click());
      assert.equal(await dialog.count(), 1);
      assert.equal(sent.length, 0);
      assert.equal(await page.evaluate(() => document.activeElement.textContent), 'Cancel', 'a risky one does not start on its yes');
      // the no stands before the yes, for the eye and for the Tab key
      await page.keyboard.press('Tab');
      assert.equal(await page.evaluate(() => document.activeElement.type), 'submit');
      const [no, ok] = await dialog.locator('.form-actions > .btn').evaluateAll((l) => l.map((b) => b.getBoundingClientRect().left));
      assert.ok(no < ok, `${no} ${ok}`);
    });

    await t.test('"Show older" reads on over what the server left out', async () => {
      await open('sparse-history');
      await ready();
      const before = [];
      const listen = (r) => { const u = new URL(r.url()); if (u.pathname.endsWith('/cars/c1/commands') && u.searchParams.has('before')) before.push(u.searchParams.get('before')); };
      page.on('request', listen);
      const rows = page.locator('.ct-logs .ct-col:first-child .ct-entry'), n = await rows.count();
      await page.locator('.ct-logs .ct-col:first-child').getByRole('button', { name: 'Show older' }).click();
      await page.waitForFunction((x) => document.querySelectorAll('.ct-logs .ct-col:first-child .ct-entry').length > x, n, { timeout: 10000 });
      page.off('request', listen);
      assert.ok(before.length > 1, 'one press, several reads');
      assert.equal(new Set(before).size, before.length, String(before));
    });

    await t.test('why there is no Bluetooth link, what waited, and an end nobody knows', async () => {
      const banner = (code) => page.locator(`.ct-banner[data-code="${code}"]`);
      for (const [scenario, text] of [['ble-off', /Bluetooth car data/], ['ble-no-answer', /has not answered/], ['ble-repair', /key card/], ['ble-paused', /keep the car awake/], ['ble-lost', /connecting again by itself/]]) {
        await open(scenario);
        await banner('ble_down').filter({ hasText: text }).waitFor();
        assert.equal(await button('lock', 'Lock').getAttribute('aria-disabled'), 'true', scenario);
      }
      await open('no-zone');
      await banner('sched_off').filter({ hasText: /time zone/ }).waitFor();
      assert.equal(await button('lock', 'Lock').getAttribute('aria-disabled'), null);
      await open('maybe-refused');
      await button('climate', 'On').click();
      await page.locator('[data-row="climate"] .ct-state', { hasText: /It may have happened\. Look at the car/ }).waitFor({ timeout: 20000 });
      await open('server-restarted');
      await button('climate', 'On').click();
      await button('charge', 'Start').click();
      await page.locator('[data-row="charge"] .ct-state', { hasText: /This server was restarted, so it was not sent/ }).waitFor({ timeout: 20000 });
      assert.equal(await page.locator('[data-row="precond"]').innerText().then((x) => /Battery preconditioning/.test(x)), true);
      await page.locator('.ct-page', { hasText: 'Entries that do not match Recent commands are marked.' }).waitFor();
    });

    await t.test('every link to a part of a page has that part', async () => {
      const js = require('node:fs').readFileSync(path.join(UI_DIR, 'packs', 'instrument', 'web', 'pages', 'controls.js'), 'utf8') + require('node:fs').readFileSync(path.join(UI_DIR, 'shared', 'carcommands.js'), 'utf8');
      const links = [...new Set([...js.matchAll(/['`](\/settings[a-z/-]*)#([a-z-]+)/g)].map((m) => `${m[1]} ${m[2]}`))];
      assert.ok(links.includes('/settings/server car-commands'), String(links));
      await open('ok');
      for (const l of links) {
        const [at, id] = l.split(' ');
        await page.goto(`${server.origin}${at}#${id}`);
        await page.locator(`#${id}`).waitFor({ timeout: 20000 }).catch(() => assert.fail(`no part ${l}`));
      }
    });

    await t.test('an account that opens nothing is told of no risks', async () => {
      const watch = await devServer('--role', 'watch');
      try {
        const p = await (await browser.newContext()).newPage();
        for (const [scenario, none] of [['ok', false], ['comfort-only', true]]) {
          await p.request.post(`${watch.origin}/__dev/control`, { data: { scenario } });
          await p.goto(`${watch.origin}/cars/c1/controls`);
          await p.waitForFunction(() => document.documentElement.dataset.ready === 'controls');
          assert.equal(/Your account can’t send commands that open the car\./.test(await p.locator('.ct-page').innerText()), none, scenario);
          if (none) assert.equal(await p.locator('.ct-page a[href$="#car-commands"]').count(), 0);
        }
      } finally { await watch.stop(); }
    });

    await t.test('a PIN is hidden until it is asked for', async () => {
      await open('ok');
      await button('p2d', 'On').click();
      const pin = dialog.locator('[name="pin"]'), dots = () => pin.evaluate((e) => getComputedStyle(e).webkitTextSecurity);
      assert.equal(await dots(), 'disc');
      await dialog.getByRole('button', { name: 'Show' }).click();
      assert.equal(await dots(), 'none');
    });

    await t.test('each warning has its way out and is put away on its own', async () => {
      const what = [];
      const listen = (q) => { if (q.method() === 'POST' && q.url().endsWith('/acknowledge')) what.push(q.postDataJSON().what); };
      page.on('request', listen);
      for (const [scenario, code, ack, links] of [['bad-signature', 'bad_signature', 'bad_signature', ['Open the audit log', 'Pair it again']], ['takeover', 'takeover', 'takeover', ['Car control settings']], ['relock-failed', 'relock_failed', 'relock', []], ['ok', 'not_in_history', 'pi_log', ['Car control settings']]]) {
        await open(scenario);
        const b = page.locator(`.ct-banner[data-code="${code}"]`);
        await b.waitFor();
        assert.deepEqual(await b.locator('a').allInnerTexts(), links, code);
        await b.locator('button').last().click();
        await b.waitFor({ state: 'detached' });
        if (scenario !== 'ok') assert.equal(await page.locator('.ct-banner[data-code="not_in_history"]').count(), 1, 'the other one stays');
        assert.equal(what.at(-1), ack);
      }
      page.off('request', listen);
      await open('relock-failed');
      await page.locator('.ct-banner[data-code="relock_failed"]').getByRole('button', { name: 'Lock the car' }).click();
      await page.locator('.ct-banner[data-code="relock_failed"]').waitFor({ state: 'detached', timeout: 20000 });
      assert.deepEqual(sent.map((b) => b.verb), ['lock']);
    });

    await t.test('a server that is gone is not a Sentry USB that is offline', async () => {
      await open('ok');
      await ready();
      await page.route('**/api/v1/**', (route) => route.abort());
      await button('climate', 'On').click();
      await page.locator('.ct-banner[data-code="server_lost"]').waitFor({ timeout: 20000 });
      assert.equal(await page.locator('.ct-banner[data-code="pi_offline"]').count(), 0);
      assert.equal(await button('lock', 'Lock').getAttribute('aria-disabled'), 'true');
      await page.unroute('**/api/v1/**');
      await page.locator('.ct-banner[data-code="server_lost"]').waitFor({ state: 'detached', timeout: 20000 });
      await page.locator('[data-row="climate"] .ct-state', { hasText: /most likely not sent/ }).waitFor({ timeout: 20000 });
    });

    await t.test('an account that can\'t answer a step is told before it types', async () => {
      for (const [scenario, text] of [['no-2fa', /no authenticator app yet/], ['no-car-code', /asks for a car code/]]) {
        await open(scenario);
        await button('unlock', 'Unlock').click();
        await dialog.locator('.ct-ask-text', { hasText: text }).waitFor();
        assert.equal(await dialog.locator('input').count(), 0, scenario);
        assert.equal(await dialog.locator('a.btn').count(), 1, scenario);
        await page.keyboard.press('Escape');
      }
    });

    await t.test('a permission that ends while the page is open', async () => {
      await open('ok');
      await ready();
      await page.route('**/cars/c1/control', (route) => route.fulfill({ status: 404, contentType: 'application/json', body: JSON.stringify({ error: { code: 'no_such_car', message: 'No such car.' } }) }));
      await page.evaluate(() => { window.dispatchEvent(new Event('offline')); });
      await button('climate', 'On').click();   // (its end reads the state again)
      await page.getByText('You can’t control this car').waitFor({ timeout: 20000 });
      assert.equal(await page.locator('[data-row]').count(), 0);
      await page.unroute('**/cars/c1/control');
    });

    await t.test('a history that could not be read can be read again, and is no reason for no buttons', async () => {
      await page.route(/\/cars\/c1\/(commands|control\/pi-log)\?/, (route) => route.fulfill({ status: 503, contentType: 'application/json', body: JSON.stringify({ error: { code: 'starting', message: 'Not now.' } }) }));
      await open('ok');
      assert.equal(await page.locator('.ct-none', { hasText: 'could not be read' }).count(), 2);
      assert.equal(await button('lock', 'Lock').count(), 1);
      await page.unroute(/\/cars\/c1\/(commands|control\/pi-log)\?/);
      await page.getByRole('button', { name: 'Try again' }).first().click();
      await page.locator('.ct-logs .ct-entry').first().waitFor();
      assert.equal(await page.locator('.ct-none').count(), 0);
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
      await yes();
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
      for (const s of ['ok', 'takeover', 'bad-signature', 'unpaired', 'off', 'never-heard', 'relock-failed', 'pi-no-groups', 'no-groups', 'charging', 'open-door']) {
        await open(s);
        const [w, iw] = await page.evaluate(() => [document.documentElement.scrollWidth, window.innerWidth]);
        assert.ok(w <= iw, `${s}: ${w} > ${iw}`);
      }
      // a thumb needs the height of a button
      await open('ok');
      const [range, tap] = await page.evaluate(() => {
        const x = document.createElement('div');
        x.style.height = 'var(--tap)';
        document.body.append(x);
        return [document.querySelector('[data-row="temp"] input[type="range"]').getBoundingClientRect().height, x.getBoundingClientRect().height];
      });
      assert.ok(range >= tap && tap > 30, `${range} ${tap}`);
    });
    assert.deepEqual(faults, []);
  } finally {
    await browser.close();
    await server.stop();
  }
});
