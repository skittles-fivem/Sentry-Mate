// Settings: Integrations, setting up Home Assistant, in Chromium on the dev API server (Instrument; the others are
// archived): the checklist at the top of the Home Assistant section follows what the page read (broker saved, the
// test of this visit, connected, discovery, the optional device link and position), each step goes to its field, a
// failed test says how to fix it, every test error code is explained, and the snippets (broker ACL, Home Assistant's
// steps, an automation) and the dashboard cards use the exact entity ids the server asks Home Assistant for, not ids
// guessed from names. An admin of some cars gets no checklist and no broker snippets, only their own car's ids.
// Run: node --test ui/tools/integrations-ha-setup.test.js. `PACKS=a,b` runs only those. Skipped when Playwright is
// not installed.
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
const CODES = ['no_host', 'invalid_settings', 'settings_unreadable', 'connection_refused', 'auth_failed', 'tls_failed', 'pin_mismatch', 'timeout'];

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

/** Each step of the checklist: its state. */
const steps = (page) => page.$$eval('#si-ha-setup li[data-step]', (ls) => Object.fromEntries(ls.map((l) => [l.dataset.step, l.dataset.state])));
const snippet = (page, key) => page.$eval(`#si-ha-setup [data-snippet="${key}"] pre`, (el) => el.textContent || '').catch(() => null);
const cardsText = (page) => page.$eval('.si-cards-wrap', (el) => el.textContent || '');

for (const pack of PACKS) {
  test(`${pack}: the Home Assistant checklist, its snippets and the exact-id cards`, { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const every = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const base = `${server.origin}/api/v1`;
      const get = async (u) => (await every.request.get(`${base}/${u}`, { headers: H })).json();
      const put = async (change) => {
        const cur = await get('settings/mqtt');
        // (the password: another host or the position is asked for it)
        const body = { ...cur, ...change, confirm_password: 'sentry-mate-dev' };
        delete body.password; delete body.password_set;
        const r = await every.request.put(`${base}/settings/mqtt`, { headers: H, data: body });
        assert.equal(r.status(), 200, await r.text());
      };
      const url = `${server.origin}/settings/integrations?conn=mqtt&car=c1`; // the broker's own page

      // the dev data: a broker saved, publishing and discovery on, no device link, no position
      {
        const { page, errors } = await open(every, url);
        assert.deepEqual(await steps(page), { broker: 'done', test: 'todo', connected: 'done', discovery: 'done', link: 'optional', position: 'optional' }, `${pack}: the first states`);
        // a step goes to its field
        await page.click('#si-ha-setup li[data-step="discovery"] button');
        assert.equal(await page.evaluate(() => document.activeElement?.id), 'si-ha-on', `${pack}: Discovery goes to its switch`);
        await page.click('#si-ha-setup li[data-step="broker"] button');
        assert.equal(await page.evaluate(() => document.activeElement?.getAttribute('name')), 'host', `${pack}: Broker goes to the host`);
        // the test of this visit passes the step
        await page.click('#si-test-btn');
        await page.waitForSelector('#si-ha-setup li[data-step="test"][data-state="done"]', { timeout: 20000 });
        assert.equal(await page.$eval('#si-ha-setup .si-setup-head [data-steps-done]', (el) => el.dataset.stepsDone), '4/4');
        // every error code, each with its fix
        const codes = await page.$$eval('#si-ha-setup .si-codes [data-code]', (ds) => ds.map((d) => d.dataset.code));
        assert.deepEqual(codes.sort(), [...CODES].sort(), `${pack}: every code`);
        // the snippets: the broker ACL on the real prefixes, Home Assistant's steps, the automation on the exact event id
        const acl = await snippet(page, 'acl');
        for (const line of ['topic write sentrymate/#', 'topic write homeassistant/#', 'topic read homeassistant/status', 'topic read sentrymate/#']) assert.ok(acl.includes(line), `${pack}: ACL has ${line}: ${acl}`);
        assert.ok((await snippet(page, 'ha-steps')).includes('Settings > Devices and services'), `${pack}: Home Assistant's steps`);
        const auto = await snippet(page, 'automation');
        assert.ok(auto.includes('entity_id: event.sentrymate_c1_event') && auto.includes("event_type == 'drive_ended'"), `${pack}: the automation: ${auto}`);
        assert.ok(/not_from:\n\s+- unavailable\n\s+- unknown/.test(auto), `${pack}: the entity coming back with its last event fires nothing: ${auto}`);
        // the dashboard cards: the server's entity ids, never ids made from the car's name
        const cards = await cardsText(page);
        for (const id of ['sensor.sentrymate_c1_soc', 'binary_sensor.sentrymate_c1_doors_open', 'sensor.sentrymate_c1_state']) assert.ok(cards.includes(id), `${pack}: the cards have ${id}`);
        const name = (await get('cars/c1')).name.toLowerCase().replace(/[^a-z0-9]+/g, '_');
        assert.ok(!cards.includes(`sensor.${name}_`), `${pack}: no id guessed from the name ${name}`);
        assert.ok(await page.$('.si-cards-wrap [data-ids-hint]'), `${pack}: the hint for ids made before this version`);
        await page.$$eval('.si-ents [data-show-all]', (bs) => bs.forEach((b) => b.click())); // (it starts with its first rows)
        const entIds = await page.$$eval('.si-ents table tbody', (bs) => bs.map((b) => b.textContent || '').join(' '));
        assert.ok(entIds.includes('sensor.sentrymate_c1_soc'), `${pack}: the entity list shows the entity id`);
        // saving the connection again: the test was of the connection before, so its step is to do
        await page.click('#si-broker button[type="submit"]');
        await page.waitForSelector('#si-ha-setup li[data-step="test"][data-state="todo"]', { timeout: 20000 });
        assert.deepEqual(errors, []);
        await page.close();
      }

      // a failed test: the step fails and says the fix; a device link and the position pass the optional steps;
      // discovery off leaves its step to do and the automation without an entity
      await put({ host: 'auth.example', publish_location: true, ha_discovery: { enabled: false, prefix: 'homeassistant', url: 'https://ha.example:8123' } });
      {
        const { page, errors } = await open(every, url);
        await page.click('#si-test-btn');
        await page.waitForSelector('#si-ha-setup li[data-step="test"][data-state="fail"]', { timeout: 20000 });
        const s = await steps(page);
        assert.deepEqual(s, { broker: 'done', test: 'fail', connected: 'todo', discovery: 'todo', link: 'done', position: 'done' }, `${pack}: after the changes`);
        const failed = await page.$eval('#si-ha-setup li[data-step="test"]', (el) => el.textContent || '');
        assert.ok(failed.includes('password'), `${pack}: auth_failed says to check the user and the password: ${failed}`);
        assert.ok((await page.$eval('#si-broker .si-test', (el) => el.textContent || '')).includes('password file'), `${pack}: the test answer says the fix too`);
        assert.equal(await snippet(page, 'automation'), null, `${pack}: no automation without discovery`);
        assert.deepEqual(errors, []);
        await page.close();
      }
      await put({ host: 'broker.local', publish_location: false, ha_discovery: { enabled: true, prefix: 'homeassistant', url: null } });

      // an admin of some cars: no checklist, no broker snippets; the automation on their own car only
      const made = await every.request.post(`${base}/accounts`, { headers: H,
        data: { name: 'fleet', password: 'made-up-pass-9', role: 'admin', cars: ['c1'], confirm_password: 'sentry-mate-dev' } });
      assert.equal(made.status(), 201, await made.text());
      const some = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const signed = await some.request.post(`${base}/session`, { headers: H, data: { name: 'fleet', password: 'made-up-pass-9' } });
      assert.equal(signed.status(), 200, await signed.text());
      {
        const { page, errors } = await open(some, `${server.origin}/settings/integrations?tab=details`);
        assert.deepEqual(await steps(page), {}, `${pack}: some cars: no checklist`);
        const text = await page.$eval('#si-ha-setup', (el) => el.textContent || '');
        assert.ok(text.includes('An admin who sees every car sets up the link to Home Assistant.'), `${pack}: some cars: says why`);
        assert.equal(await snippet(page, 'acl'), null, `${pack}: some cars: no ACL`);
        assert.equal(await snippet(page, 'ha-steps'), null, `${pack}: some cars: no broker steps`);
        assert.ok((await snippet(page, 'automation')).includes('event.sentrymate_c1_event'), `${pack}: some cars: their car's automation`);
        const all = await page.$eval('#si-details', (el) => el.textContent || '');
        assert.ok(!/sentrymate_c[02-9]/.test(all), `${pack}: some cars: no other car's ids`);
        assert.deepEqual(errors, []);
        await page.close();
      }
      await some.close();
      await every.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });
}
