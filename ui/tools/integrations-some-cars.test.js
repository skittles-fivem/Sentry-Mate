// Settings: Integrations, the Tesla, TeslaFi and local TeslaMate sections for an admin of some cars, in Chromium on the
// dev API server (Instrument; the others are archived): they see the accounts of cars they see and those cars only,
// none of an account's activity (the server sends it as null: nothing is shown for it, not "0"), and are offered none
// of what the server would answer with 403 (adding, signing in, pause, rename, new token, remove, how often, re-dating,
// the TeslaMate forms) and no "A new car" in a match picker, with a short sentence saying why; the admin of every car
// still has all of it. And the Stream Deck section: of a link that reads a car they do not see, an admin of some cars sees
// their own cars alone, not when it was made, and no New link or Turn off (the server answers 403), with why; and no MQTT
// publishing figures (delivered, waiting, dropped, the last error: every car's), with why. The broker settings (the
// link publishes every car) are never asked for: the read-only view says why, and offers no change, test or "Send to
// Home Assistant again".
// Run: node --test ui/tools/integrations-some-cars.test.js. `PACKS=a,b` runs only those. Skipped when Playwright is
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
const SENTENCE = 'Only an admin who sees every car can change this.';
const SECTIONS = ['tesla', 'teslafi', 'teslamate'];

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

async function open(context, url, wait = '#tesla .ta-body > *') {
  const page = await context.newPage();
  const errors = [];
  const asked = [];
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('request', (r) => asked.push(new URL(r.url()).pathname));
  await page.goto(url);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-integrations', null, { timeout: 30000 });
  await page.waitForSelector(wait, { state: 'attached', timeout: 20000 });
  return { page, errors, asked };
}

/** What a section offers: its buttons, links and select options, and its text. */
const offers = (page, id) => page.$eval(`#${id}`, (el) => ({
  buttons: [...el.querySelectorAll('button, a.btn')].map((b) => (b.textContent || '').trim()),
  options: [...el.querySelectorAll('select option')].map((o) => (o.textContent || '').trim()),
  forms: el.querySelectorAll('form').length,
  text: el.textContent || '',
}));

for (const pack of PACKS) {
  test(`${pack}: an admin of some cars is offered none of the changes of the Tesla, TeslaFi and TeslaMate sections`, { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const every = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const base = `${server.origin}/api/v1`;
      // c1 is theirs: its Tesla vehicle (tv1) is matched already; match the TeslaFi car and a TeslaMate car to it too
      const get = async (u) => (await every.request.get(`${base}/${u}`, { headers: H })).json();
      const put = async (u, data) => { const r = await every.request.put(`${base}/${u}`, { headers: H, data }); assert.equal(r.status(), 200, await r.text()); };
      const fi = await get('integrations/teslafi/accounts/fa1/cars');
      await put('integrations/teslafi/accounts/fa1/cars', { version: fi.version, items: [{ vehicle: 'fv1', match: 'c1' }] });
      const tm = await get('integrations/teslamate/cars');
      await put('integrations/teslamate/cars', { version: tm.version, items: [{ teslamate_car: '1', match: 'c1' }] });
      const made = await every.request.post(`${base}/accounts`, { headers: H,
        data: { name: 'fleet', password: 'made-up-pass-9', role: 'admin', cars: ['c1'], confirm_password: 'sentry-mate-dev' } });
      assert.equal(made.status(), 201, await made.text());
      const some = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const signed = await some.request.post(`${base}/session`, { headers: H, data: { name: 'fleet', password: 'made-up-pass-9' } });
      assert.equal(signed.status(), 200, await signed.text());

      // the admin of every car: each integration's controls on its connection's own page, "A new car", the activity;
      // All settings is a short list of them
      {
        const at = (q, wait) => open(every, `${server.origin}/settings/integrations?${q}`, wait);
        const all = [];
        {
          const { page, errors } = await at('tab=details', '#si-list .si-list-row');
          const rows = await page.$$eval('#si-list .si-list-row', (as) => as.map((a) => a.dataset.conn));
          for (const id of ['tesla:ta1', 'teslafi:fa1', 'teslamate_mqtt', 'teslamate_db', 'wall_connector:wc1', 'wall_connector:wc2', 'wall_connector:wc3', 'mqtt']) assert.ok(rows.includes(id), `${pack}: every car: the list links ${id}: ${rows}`);
          // each row is a link to its page; each kind that can have several has a way to add one
          for (const id of rows) assert.match(await page.$eval(`#si-list .si-list-row[data-conn="${id}"]`, (a) => a.getAttribute('href')), /[?&]conn=/, `${pack}: ${id} links its page`);
          const adds = await page.$$eval('#si-list [data-add]', (as) => as.map((a) => [a.dataset.add, a.getAttribute('href')]));
          assert.deepEqual(adds.map(([k]) => k).sort(), ['mqtt_broker', 'tesla', 'teslafi', 'wall_connector'], `${pack}: the add links: ${adds}`);
          for (const [k, href] of adds) assert.match(href, new RegExp(`[?&]add=${k}`), `${pack}: add ${k} links its page`);
          assert.equal(await page.$('#si-details #si-broker'), null, `${pack}: every car: no broker form in the list`);
          all.push(...errors);
          await page.close();
        }
        {
          const { page, errors, asked } = await at('conn=mqtt', '#si-conn .cd-status');
          assert.ok(asked.includes('/api/v1/settings/mqtt'), `${pack}: every car: the broker settings are read`);
          assert.ok(await page.$('#si-broker #si-enabled'), `${pack}: every car: the broker form`);
          assert.ok((await page.$eval('.si-status', (el) => el.textContent || '')).includes('Delivered'), `${pack}: every car: the MQTT figures`);
          const ha = await offers(page, 'si-ha');
          assert.ok(ha.buttons.includes('Send to Home Assistant again'), `${pack}: every car: Home Assistant can be sent again: ${ha.buttons}`);
          all.push(...errors);
          await page.close();
        }
        {
          const { page, errors } = await at('conn=tesla:ta1', '#si-conn .cd-config .cd-actions');
          const t = await offers(page, 'si-conn');
          for (const b of ['Pause', 'Replace token', 'Save', 'Remove', 'Change']) assert.ok(t.buttons.some((x) => x.includes(b)), `${pack}: every car, Tesla: ${b} in ${t.buttons}`);
          assert.ok(t.options.includes('A new car'), `${pack}: every car: A new car`);
          assert.ok(/Requests today/.test(t.text), `${pack}: every car: the activity`);
          assert.ok(!t.text.includes(SENTENCE), `${pack}: every car: no sentence`);
          all.push(...errors);
          await page.close();
        }
        {
          const { page, errors } = await at('add=tesla', '#si-conn .ta-add');
          const t = await offers(page, 'si-conn');
          for (const b of ['Sign in at Tesla', 'Paste a refresh token']) assert.ok(t.buttons.some((x) => x.includes(b)), `${pack}: every car, adding Tesla: ${b} in ${t.buttons}`);
          all.push(...errors);
          await page.close();
        }
        {
          const { page, errors } = await at('conn=teslafi:fa1', '#si-conn .cd-config .cd-actions');
          const f = await offers(page, 'si-conn');
          for (const b of ['Pause', 'Replace token', 'Re-date stored data', 'Remove', 'Gentle', 'Save']) assert.ok(f.buttons.some((x) => x.includes(b)), `${pack}: every car, TeslaFi: ${b} in ${f.buttons}`);
          all.push(...errors);
          await page.close();
        }
        {
          const { page, errors } = await at('add=teslafi', '#si-conn .ta-add');
          assert.ok((await offers(page, 'si-conn')).buttons.some((x) => x.includes('Add a TeslaFi token')), `${pack}: every car: Add a TeslaFi token`);
          all.push(...errors);
          await page.close();
        }
        {
          const { page, errors } = await at('conn=teslamate_mqtt', '#si-conn #teslamate-mqtt');
          const m = await offers(page, 'si-conn');
          for (const b of ['Pause', 'Remove', 'Test']) assert.ok(m.buttons.some((x) => x.includes(b)), `${pack}: every car, TeslaMate: ${b} in ${m.buttons}`);
          all.push(...errors);
          await page.close();
        }
        assert.deepEqual(all, []);
      }

      // an admin of some cars
      {
        const { page, errors, asked } = await open(some, `${server.origin}/settings/integrations?tab=details`);
        await page.waitForSelector('#teslamate .ta-body > *', { state: 'attached', timeout: 20000 });
        // the broker settings are every car's: never asked for (the server would answer 403), read-only with why
        assert.ok(!asked.includes('/api/v1/settings/mqtt'), `${pack}: some cars: no broker settings request: ${asked}`);
        const broker = await offers(page, 'si-broker');
        assert.ok(broker.text.includes('Only an admin who sees every car can change this, because it publishes every car.'), `${pack}: some cars: the broker says why`);
        assert.ok(!broker.buttons.some((b) => /Save|Test/.test(b)), `${pack}: some cars: no broker change or test: ${broker.buttons}`);
        assert.equal(await page.$('#si-broker #si-enabled'), null, `${pack}: some cars: no publishing switch`);
        const ha = await offers(page, 'si-ha');
        assert.ok(!ha.buttons.some((b) => b.includes('again')), `${pack}: some cars: nothing to send again (the server answers 403): ${ha.buttons}`);
        const mine = ['Comet'];
        for (const id of SECTIONS) {
          const o = await offers(page, id);
          const where = `${pack}: some cars, ${id}`;
          assert.ok(o.text.includes(SENTENCE), `${where}: says why`);
          assert.ok(!o.options.includes('A new car'), `${where}: no new car in the picker`);
          // (a Tesla account's own cars may be read now: the server takes it for the cars they see)
          for (const b of o.buttons) assert.ok(/^(Save matches|Download|CSV of the month)/.test(b) || b === '' || (id === 'tesla' && /^(Pull now|Wake and read)$/.test(b)), `${where}: no change offered, found "${b}"`);
          assert.equal(o.forms, 0, `${where}: no form`);
          assert.ok(!/\bnull\b|undefined|NaN/.test(o.text), `${where}: no null in the text`);
          assert.ok(!/Requests today|Connections set up|Last good answer|Messages today|Caught up|Last sync/.test(o.text), `${where}: no activity shown`);
        }
        const t = await page.$eval('#tesla', (el) => el.textContent || '');
        assert.ok(t.includes(mine[0]), `${pack}: their vehicle is there`);
        assert.ok(!/Guest car|Maple/.test(t), `${pack}: no other vehicle: ${t.slice(0, 400)}`);
        // the pickers offer the cars of their fleet only
        const opts = await page.$$eval('#tesla select option, #teslafi select option, #teslamate select option', (os) => os.map((o) => (o.textContent || '').trim()));
        assert.ok(opts.length > 0 && !opts.some((x) => /^(Maple|Atlas)/.test(x)), `${pack}: only their cars in the pickers: ${opts}`);
        // the MQTT publisher's counters and last error are every car's: a sentence, no figures
        const mqtt = await page.$eval('.si-status', (el) => el.textContent || '');
        assert.ok(mqtt.includes('shown to an account that sees every car'), `${pack}: MQTT says why: ${mqtt}`);
        assert.ok(!/Delivered|Dropped|No error since/.test(mqtt), `${pack}: no MQTT figures: ${mqtt}`);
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

for (const pack of PACKS) {
  test(`${pack}: the Stream Deck link of an admin who sees every car shows an admin of some cars their own car alone, and no change`, { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const every = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const base = `${server.origin}/api/v1`;
      const cars = (await (await every.request.get(`${base}/cars?limit=200`, { headers: H })).json()).items;
      const other = cars.find((c) => c.id === 'c2');
      assert.ok(other, `${pack}: the dev server has a c2`);
      const link = await every.request.post(`${base}/integrations/stream-deck`, { headers: H, data: { cars: ['c1', 'c2'], confirm_password: 'sentry-mate-dev' } });
      assert.equal(link.status(), 201, await link.text());
      const made = await every.request.post(`${base}/accounts`, { headers: H,
        data: { name: 'fleet', password: 'made-up-pass-9', role: 'admin', cars: ['c1'], confirm_password: 'sentry-mate-dev' } });
      assert.equal(made.status(), 201, await made.text());
      const some = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const signed = await some.request.post(`${base}/session`, { headers: H, data: { name: 'fleet', password: 'made-up-pass-9' } });
      assert.equal(signed.status(), 200, await signed.text());

      const section = async (context) => {
        const { page, errors } = await open(context, `${server.origin}/settings/integrations?tab=details`, '#stream-deck .sd-panel');
        const o = await offers(page, 'stream-deck');
        await page.close();
        return { o, errors };
      };
      {
        const { o, errors } = await section(every);
        for (const b of ['New link', 'Turn off']) assert.ok(o.buttons.some((x) => x.includes(b)), `${pack}: every car: ${b} in ${o.buttons}`);
        assert.ok(o.text.includes(other.name), `${pack}: every car: the other car is on the link`);
        assert.deepEqual(errors, []);
      }
      {
        const { o, errors } = await section(some);
        const where = `${pack}: some cars, Stream Deck`;
        assert.ok(!o.buttons.some((x) => /New link|Turn off|Make a link/.test(x)), `${where}: no change offered: ${o.buttons}`);
        assert.ok(o.buttons.some((x) => x.includes('Download the plugin')), `${where}: the plugin still downloads`);
        assert.ok(o.text.includes('Only an admin who sees every car makes a new link'), `${where}: says why`);
        assert.ok(!o.text.includes(other.name) && !o.text.includes('Made'), `${where}: no other car, no time made: ${o.text.slice(0, 400)}`);
        assert.ok(!/\bnull\b|undefined|NaN/.test(o.text), `${where}: no null in the text`);
        assert.deepEqual(errors, []);
      }
      await some.close();
      await every.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });
}