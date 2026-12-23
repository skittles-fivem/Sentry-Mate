// Settings: Integrations, a connection's own page (?conn=<id>) for an admin who sees every car, in Chromium on the dev
// API server (Instrument): its status with what to do and a fix button, its settings (led by their row of actions, Pause
// and a danger Remove in it) with Test and Save, its cars, the folds and a closed Activity that reads no feed, log or
// broker log until it is opened, in that order, with Clear counters inside it. Save asks the admin's password (the MQTT
// broker's Save asks none); with TLS off the TeslaMate form offers "Allow unencrypted" and its warning; Pause and
// Remove are in the row of actions, Remove apart from the form, and Remove is only there: no row of the list of
// connections (the Overview's, All settings') offers it; removed on its page, a connection is gone from the Overview the
// page goes back to; the saved
// password goes only by its own button, outside the form and never a tick (a Save sends no `password: null`, not even
// for the database part folded away). Each fix button goes to its field or presses its control. A phone has no
// sideways scroll; an admin of some cars is offered no change and keeps the read-only sections with their row of links;
// the old links (?tab=details, the section hashes, typed on the page or followed from an Overview problem) land on the
// page of their connection, in All settings when several are meant, or on the page to add one when none is; an
// account added elsewhere (its live event) is not undone by the prefetched read of the page when an old link lands.
// Every host, name and password here is made up.
// Run: node --test ui/tools/conn-settings.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

const skip = !playwright && 'Playwright is not installed';
const H = { 'X-Sentry-Mate': '1' };
const PW = 'sentry-mate-dev';
const SECRET = 'made-up-broker-secret';
const PAGES = ['tesla:ta1', 'teslafi:fa1', 'teslamate_mqtt', 'teslamate_db', 'wall_connector:wc1', 'mqtt'];

function devServer(args = []) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'),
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

async function open(context, url, wait = '#si-conn .cd-status') {
  const page = await context.newPage();
  const errors = [];
  const feeds = [];
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('request', (r) => { if (/\/feed\b|\/logs\b|\/audit\b/.test(new URL(r.url()).pathname)) feeds.push(r.url()); });
  await page.goto(url);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-integrations', null, { timeout: 30000 });
  if (wait) await page.waitForSelector(wait, { state: 'attached', timeout: 20000 });
  return { page, errors, feeds };
}

// the parts of the page, in order, by their class
const order = (page) => page.$$eval('#si-conn .cd-wrap > :not([hidden])', (els) => els.map((e) => {
  for (const c of ['cd-head', 'cd-status', 'cd-config', 'cd-cars', 'cd-published', 'cd-shared', 'cd-remove', 'cd-activity']) if (e.classList.contains(c)) return c;
  return e.id === 'si-ha' || e.querySelector('#si-ha') ? 'ha' : 'other';
}));
const sideways = (page) => page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);

async function cancelDialog(page) {
  await page.locator('dialog[open] button:has-text("Cancel")').click();
  await page.locator('dialog[open]').waitFor({ state: 'detached', timeout: 5000 });
}

test('a connection\'s own page: status, its settings, its cars, then a closed Activity; Save, Test, TLS, Pause, Remove', { skip, timeout: 300000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  try {
    const every = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const errors = [];
    for (const id of PAGES) {
      const { page, errors: e, feeds } = await open(every, `${server.origin}/settings/integrations?conn=${encodeURIComponent(id)}`, '#si-conn .cd-config > *');
      await page.waitForTimeout(500);
      const o = await order(page);
      const at = (c) => o.indexOf(c);
      assert.equal(o[0], 'cd-head', `${id}: the head first: ${o}`);
      assert.ok(at('cd-status') === 1 && at('cd-config') === 2, `${id}: the status, then its settings: ${o}`);
      if (at('cd-cars') >= 0) assert.equal(at('cd-cars'), 3, `${id}: its cars right after its settings: ${o}`);
      assert.equal(o[o.length - 1], 'cd-activity', `${id}: Activity last: ${o}`);
      // Remove is no strip at the bottom any more: it is a danger button in the settings' row of actions, seen at once
      assert.equal(at('cd-remove'), -1, `${id}: no Remove strip at the bottom: ${o}`);
      if (id !== 'mqtt') {
        const rm = page.locator('#si-conn .cd-config .cd-actions button.btn--danger:has-text("Remove")');
        assert.equal(await rm.count(), 1, `${id}: one Remove, in the row of actions`);
        assert.ok(await rm.isVisible(), `${id}: Remove is seen without scrolling down to it`);
      }
      assert.equal(await page.$eval('.cd-activity', (d) => d.open), false, `${id}: Activity starts closed`);
      assert.deepEqual(feeds, [], `${id}: no feed, log or broker log read while Activity is closed`);
      // the state is said once, in the Status card; Clear counters is in Activity, not over the status
      assert.equal(await page.$('#si-conn .cd-head .cd-st, #si-conn .cd-head .cd-clear'), null, `${id}: no state or Clear counters in the head`);
      assert.equal(await page.locator('#si-conn .cd-activity .cd-clear').count(), 1, `${id}: Clear counters in Activity`);
      // the page head names no other connection's state (MQTT publishing's pill)
      assert.equal(await page.$eval('.si-head-status', (e) => !!e.offsetParent), false, `${id}: no MQTT publishing pill over its page`);
      // opening it reads the feed then
      await page.locator('.cd-activity > summary').click();
      await page.waitForFunction(() => document.querySelector('.cd-activity .cd-act-body')?.children.length > 1, null, { timeout: 15000 });
      if (id === 'mqtt') await page.waitForFunction(() => document.querySelector('.cd-activity .si-log')?.textContent.length > 0, null, { timeout: 15000 });
      assert.equal(await page.$('#si-conn .cd-settings:not([hidden]), #si-conn a:has-text("Its settings")'), null, `${id}: no link away to its settings: they are here`);
      // the title says the name once ("TeslaFi", not "TeslaFi: TeslaFi")
      const title = await page.locator('#si-conn .cd-title').innerText();
      assert.doesNotMatch(title, /^(.+): \1$/, `${id}: the title says its name once: ${title}`);
      errors.push(...e);
      await page.close();
    }

    // the local TeslaMate: TLS, Test, Save asks the password, Pause and Remove (in the row of actions, apart from the form)
    {
      const { page, errors: e } = await open(every, `${server.origin}/settings/integrations?conn=teslamate_mqtt`, '#si-conn #teslamate-mqtt form');
      const mq = page.locator('#teslamate-mqtt');
      const plain = mq.locator('input[name="allow_unencrypted"]');
      const warn = () => mq.evaluate((el) => [...el.querySelectorAll('.warn, [role="alert"]')].some((w) => !w.hidden && w.offsetParent && /unencrypted|plain/i.test(w.textContent || '')));
      assert.ok(await plain.isVisible(), 'TLS off: "Allow unencrypted" is offered');
      assert.ok(await warn(), 'TLS off: the warning is shown');
      await mq.locator('input[name="tls"]').check();
      assert.ok(!(await plain.isVisible()), 'TLS on: no "Allow unencrypted"');
      assert.ok(!(await warn()), 'TLS on: no warning');
      assert.equal(await mq.locator('input[name="port"]').inputValue(), '8883', 'TLS on moves the port');
      await mq.locator('input[name="tls"]').uncheck();
      await mq.locator('button:has-text("Test")').click();
      await mq.locator('.si-test .si-test-line').waitFor({ timeout: 15000 });
      await mq.locator('button[type="submit"]').click();
      await page.locator('dialog[open] input[type="password"]').waitFor({ timeout: 5000 });
      await cancelDialog(page);
      const conn = page.locator('#si-conn');
      assert.ok(await conn.locator('.cd-actions button:has-text("Pause")').count(), 'Pause');
      assert.ok(await conn.locator('.cd-actions button.btn--danger:has-text("Remove")').count(), 'Remove, beside Pause');
      assert.equal(await conn.locator('form .cd-actions, .cd-actions form, form button:has-text("Remove the local")').count(), 0, 'Remove is apart from the form');
      // its confirm says the history stays, and asks the password; Cancel removes nothing
      await conn.locator('.cd-actions button:has-text("Remove")').click();
      await page.locator('dialog[open] input[type="password"]').waitFor({ timeout: 5000 });
      assert.match(await page.locator('dialog[open]').innerText(), /history already stored from it stays/, 'the confirm says the history stays');
      await cancelDialog(page);
      errors.push(...e);
      await page.close();
    }

    // a saved password: removed only by its own button, never by a Save (the database fold included)
    const base = `${server.origin}/api/v1`;
    const t = await (await every.request.get(`${base}/integrations/teslamate`, { headers: H })).json();
    const put = await every.request.put(`${base}/integrations/teslamate`, { headers: H, data: {
      version: t.version, confirm_password: PW,
      mqtt: { host: '192.0.2.10', port: 1883, tls: false, prefix: 'teslamate', allow_unencrypted: true, password: SECRET },
      database: { enabled: true, host: '192.0.2.10', port: 5432, database: 'teslamate', username: 'teslamate', tls: false, allow_unencrypted: true, interval_s: 300, password: SECRET },
    } });
    assert.equal(put.status(), 200, await put.text());
    {
      const { page, errors: e } = await open(every, `${server.origin}/settings/integrations?conn=teslamate_mqtt`, '#si-conn #teslamate-mqtt form');
      const sent = [];
      await page.route((u) => u.pathname === '/api/v1/integrations/teslamate', async (route) => {
        if (route.request().method() === 'PUT') sent.push(route.request().postDataJSON());
        await route.continue();
      });
      assert.equal(await page.$('#si-conn input[name="password_remove"]'), null, 'no tick to remove a password');
      assert.deepEqual(await page.$$eval('#si-conn form input[type="checkbox"]:checked', (xs) => xs.map((x) => x.name)).then((n) => n.filter((x) => /remove/i.test(x))), [], 'nothing pre-ticked');
      const rm = page.locator('#teslamate-mqtt .tm-remove-pw');
      assert.equal(await rm.count(), 1, 'the MQTT part has its button');
      assert.equal(await rm.evaluate((b) => !!b.closest('form')), false, 'the button is outside the form');
      assert.equal(await page.locator('#teslamate-database .tm-remove-pw').count(), 1, 'so has the database part, in its fold');
      // a Save of the MQTT form: no null for either part
      await page.locator('#teslamate-mqtt button[type="submit"]').click();
      await page.locator('dialog[open] input[type="password"]').fill(PW);
      await page.locator('dialog[open] button[type="submit"]').click();
      await page.locator('dialog[open]').waitFor({ state: 'detached', timeout: 15000 });
      assert.equal(sent.length, 1);
      assert.ok(!('password' in sent[0].mqtt) || sent[0].mqtt.password !== null, `a Save sends no null for MQTT: ${JSON.stringify(sent[0].mqtt)}`);
      assert.ok(!sent[0].database || !('password' in sent[0].database) || sent[0].database.password !== null, 'a Save sends no null for the database');
      // the database's own button: a danger dialog, then null for that part alone (on the MQTT page the catch-up is
      // folded under the MQTT form, closed)
      assert.equal(await page.$eval('.tm-db-fold', (d) => d.open), false, 'the catch-up starts folded on the MQTT page');
      await page.locator('.tm-db-fold > summary').click();
      await page.locator('#teslamate-database .tm-remove-pw').waitFor();
      await page.locator('#teslamate-database .tm-remove-pw').click();
      await page.locator('dialog[open] input[type="password"]').fill(PW);
      await page.locator('dialog[open] button[type="submit"]').click();
      await page.locator('dialog[open]').waitFor({ state: 'detached', timeout: 15000 });
      assert.equal(sent.length, 2);
      assert.equal(sent[1].database.password, null, 'the database password removed');
      assert.equal(sent[1].database.host, '192.0.2.10', 'its other settings as saved');
      assert.ok(!sent[1].mqtt || !('password' in sent[1].mqtt), 'MQTT\'s kept');
      const after = await (await every.request.get(`${base}/integrations/teslamate`, { headers: H })).json();
      assert.deepEqual([after.mqtt.password_set, after.database.password_set], [true, false]);
      errors.push(...e);
      await page.close();
    }

    // the broker (MQTT out): Save asks no password for a change that publishes no more, and asks it for another broker;
    // a Tesla account's and a TeslaFi account's Save ask it always
    {
      const { page, errors: e } = await open(every, `${server.origin}/settings/integrations?conn=mqtt`, '#si-conn #si-broker form');
      const sent = [];
      await page.route((u) => u.pathname === '/api/v1/settings/mqtt', async (route) => {
        if (route.request().method() === 'PUT') sent.push(route.request().postDataJSON());
        await route.continue();
      });
      const host = page.locator('#si-broker input[name="host"]');
      await host.evaluate((el) => { el.dataset.before = ''; });
      await page.locator('#si-broker input[name="namespace"]').fill('madeup/one');
      await page.locator('#si-broker form button[type="submit"]').click();
      await page.waitForFunction(() => /Connection saved/.test(document.body.textContent || ''), null, { timeout: 15000 });
      assert.equal(await page.$('dialog[open]'), null, 'the broker\'s Save asks no password');
      assert.equal(sent.length, 1);
      assert.equal(sent[0].namespace, 'madeup/one');
      assert.equal(sent[0].confirm_password, undefined);
      // another broker: asked, and sent with it; what is typed stays when the question is closed
      await page.waitForSelector('#si-broker input[name="host"]:not([data-before])', { timeout: 15000 }); // drawn again as saved
      await host.fill('broker2.example');
      await page.locator('#si-broker form button[type="submit"]').click();
      await page.locator('dialog[open] input[type="password"]').waitFor({ timeout: 5000 });
      await cancelDialog(page);
      assert.equal(await host.inputValue(), 'broker2.example', 'the typed host stays');
      await page.locator('#si-broker form button[type="submit"]').click();
      await page.locator('dialog[open] input[type="password"]').fill('sentry-mate-dev');
      await page.locator('dialog[open] button[type="submit"]').click();
      await page.locator('dialog[open]').waitFor({ state: 'detached', timeout: 5000 });
      assert.equal(sent.at(-1).confirm_password, 'sentry-mate-dev');
      assert.equal((await (await every.request.get(`${base}/settings/mqtt`, { headers: H })).json()).host, 'broker2.example');
      errors.push(...e);
      await page.close();
    }
    for (const [id, name] of [['tesla:ta1', 'label'], ['teslafi:fa1', 'label']]) {
      const { page, errors: e } = await open(every, `${server.origin}/settings/integrations?conn=${id}`, '#si-conn .cd-config form');
      await page.locator(`#si-conn .cd-config input[name="${name}"]`).fill('Made-up account');
      await page.locator('#si-conn .cd-config form button[type="submit"]').first().click();
      await page.locator('dialog[open] input[type="password"]').waitFor({ timeout: 5000 });
      await cancelDialog(page);
      errors.push(...e);
      await page.close();
    }

    // a fix button goes to its field: a Gen 2 Wall Connector's to its address
    {
      const { page, errors: e } = await open(every, `${server.origin}/settings/integrations?conn=wall_connector:wc3`, '#si-conn .cd-fix:not([hidden]) button');
      await page.locator('#si-conn .cd-fix button:has-text("Go to its address")').click();
      assert.equal(await page.evaluate(() => document.activeElement?.getAttribute('name')), 'host', 'the fix focuses the address');
      errors.push(...e);
      await page.close();
    }
    assert.deepEqual(errors, []);

    // the old links
    for (const [from, want, also] of [
      ['?tab=details', /tab=details/, '#si-list .si-list-row'],
      ['#teslafi', /conn=teslafi(:|%3A)fa1/, '#si-conn .cd-status'],
      // three Wall Connectors: the list, at them
      ['#wall-connector', /tab=details/, '#si-list #wall-connector .si-list-row'],
      ['#teslamate-database', /conn=teslamate_db/, '#si-conn .cd-status'],
      ['#si-values', /conn=mqtt/, '#si-conn .cd-published[open]'],
      ['#stream-deck', /tab=details/, '#stream-deck'],
      ['?conn=no-such:x', /conn=no-such/, '#si-conn .cd-gone'],
    ]) {
      const { page, errors: e } = await open(every, `${server.origin}/settings/integrations${from}`, also);
      assert.match(await page.evaluate(() => location.search), want, `${from} lands at ${want}`);
      assert.deepEqual(e, [], from);
      await page.close();
    }
    // typed while the page is open (hashchange), and Back
    {
      const { page, errors: e } = await open(every, `${server.origin}/settings/integrations?tab=details`, '#si-list .si-list-row');
      await page.evaluate(() => { location.hash = 'teslamate-database'; });
      await page.waitForFunction(() => /conn=teslamate_db/.test(location.search), null, { timeout: 10000 });
      await page.locator('#si-conn .cd-status').waitFor();
      await page.locator('#si-conn .cd-back').click();
      await page.waitForFunction(() => !/conn=/.test(location.search), null, { timeout: 10000 });
      await page.goBack();
      await page.waitForFunction(() => /conn=teslamate_db/.test(location.search) && !document.querySelector('#si-conn')?.hidden, null, { timeout: 10000 });
      // a link to what is published opens its fold for that opening only
      await page.evaluate(() => { location.hash = 'si-values'; });
      await page.locator('#si-conn .cd-published[open]').waitFor({ timeout: 10000 });
      await page.locator('#si-conn .cd-back').click();
      await page.locator('#si-overview .co-row').first().waitFor();
      await page.locator('#si-overview .co-row[href*="conn=mqtt"]').click();
      await page.locator('#si-conn .cd-published').waitFor({ state: 'attached' });
      assert.equal(await page.$eval('#si-conn .cd-published', (d) => d.open), false, 'What is published starts closed on the next opening');
      assert.deepEqual(e, [], 'hashchange and Back');
      await page.close();
    }
    // an Overview problem of one of several Wall Connectors opens that one's page, not the list
    {
      const { page, errors: e } = await open(every, `${server.origin}/settings/integrations`, '#si-overview .co-prob');
      const prob = page.locator('#si-overview .co-prob .co-p-conn', { hasText: 'Wall Connector' }).first();
      await prob.click();
      await page.waitForFunction(() => /conn=wall_connector(:|%3A)/.test(location.search), null, { timeout: 10000 });
      await page.locator('#si-conn .cd-status').waitFor();
      assert.deepEqual(e, [], 'a problem\'s link');
      await page.close();
    }
    // no Tesla account: #tesla lands on the page to add one
    {
      const list = await (await every.request.get(`${base}/integrations/tesla/accounts`, { headers: H })).json();
      for (const a of list.items) {
        const del = await every.request.delete(`${base}/integrations/tesla/accounts/${a.id}`, { headers: H, data: { confirm_password: PW } });
        assert.ok(del.ok(), await del.text());
      }
      const { page, errors: e } = await open(every, `${server.origin}/settings/integrations#tesla`, '#si-conn .ta-add');
      assert.match(await page.evaluate(() => location.search), /add=tesla/);
      assert.deepEqual(e, [], '#tesla with no account');
      await page.close();
    }
    await every.close();

    // a phone: no sideways scroll on any of them
    const phone = await browser.newContext({ ...playwright.devices['iPhone 13'] });
    for (const id of [...PAGES, 'add=tesla', 'add=teslafi', 'add=wall_connector']) {
      const q = id.includes('=') ? id : `conn=${encodeURIComponent(id)}`;
      const { page, errors: e } = await open(phone, `${server.origin}/settings/integrations?${q}`);
      await page.waitForTimeout(400);
      assert.equal(await sideways(page), 0, `phone, ${id}: no sideways scroll`);
      assert.deepEqual(e, [], `phone, ${id}`);
      await page.close();
    }
    await phone.close();
  } finally {
    await server.stop();
    await browser.close();
  }
});

test('an admin of some cars is offered no change of a connection, and a trouble says what to do', { skip, timeout: 240000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer(['--teslamate-trouble', 'catchup_failed']);
  try {
    const every = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    // the catch-up failed: the status says so, with the last error and what to do
    {
      const { page, errors } = await open(every, `${server.origin}/settings/integrations?conn=teslamate_db`, '#si-conn .cd-fix:not([hidden])');
      const status = await page.locator('#si-conn .cd-status').innerText();
      assert.match(status, /What to do/, status);
      assert.ok(await page.$('#si-conn .cd-fix.is-warn'), 'a problem is told as one');
      // the database's page leads (under "Pull now") with the catch-up's form, MQTT folded under it
      const first = await page.$eval('#si-conn .cd-config .tm-part > .panel:not(.tm-pull), #si-conn .cd-config .tm-part > details', (el) => el.id || el.className);
      assert.equal(first, 'teslamate-database', `the catch-up's form first: ${first}`);
      assert.equal(await page.$eval('.tm-mqtt-fold', (d) => d.open), false, 'MQTT folded under it');
      // the error is said once in the status card (its own words, one full stop)
      const status2 = await page.locator('#si-conn .cd-status').innerText();
      assert.equal((status2.match(/A query on the database failed/g) || []).length, 1, status2);
      assert.doesNotMatch(status2, /\.\s*,/, 'no ". ," in the last error');
      // its fix goes to the catch-up's host
      await page.locator('#si-conn .cd-fix button:has-text("Go to the catch-up")').click();
      assert.equal(await page.evaluate(() => document.activeElement?.closest('#teslamate-database') && document.activeElement.getAttribute('name')), 'host', 'the fix focuses the catch-up\'s host');
      assert.deepEqual(errors, []);
      await page.close();
    }
    const base = `${server.origin}/api/v1`;
    const made = await every.request.post(`${base}/accounts`, { headers: H,
      data: { name: 'fleet', password: 'made-up-pass-9', role: 'admin', cars: ['c1'], confirm_password: PW } });
    assert.equal(made.status(), 201, await made.text());
    const some = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const signed = await some.request.post(`${base}/session`, { headers: H, data: { name: 'fleet', password: 'made-up-pass-9' } });
    assert.equal(signed.status(), 200, await signed.text());
    for (const q of ['conn=teslamate_mqtt', 'conn=mqtt', 'tab=details']) {
      const { page, errors } = await open(some, `${server.origin}/settings/integrations?${q}`, null);
      await page.waitForTimeout(800);
      assert.equal(await page.$('#si-conn .cd-config form, #si-conn .tm-remove-pw, #si-conn .ta-remove, #si-conn button.btn--danger'), null, `some cars, ${q}: no form, no removal`);
      assert.equal(await page.$('#si-list'), null, `some cars, ${q}: no list of every connection's settings`);
      // no Remove anywhere on the page: none on a row of the Overview, and no connection page (the server answers 403)
      assert.equal(await page.locator('#si-overview button:has-text("Remove"), #si-conn button:has-text("Remove"), [data-remove]').count(), 0, `some cars, ${q}: no Remove`);
      // no connection page of those inputs (the Overview opens none for them): the read-only sections instead
      assert.equal(await page.$eval('#si-conn', (el) => el.hidden || !el.children.length), true, `some cars, ${q}: no connection page`);
      if (q === 'tab=details') {
        for (const sel of ['#tesla', '#teslafi', '#teslamate', '#wall-connector', '#si-broker']) assert.ok(await page.$(`#si-details ${sel}`), `some cars: the read-only section ${sel}`);
        const jumps = await page.$$eval('#si-details .si-jump button', (bs) => bs.map((b) => b.textContent.trim()));
        for (const j of ['Tesla account', 'TeslaFi', 'Local TeslaMate', 'Wall Connector', 'Broker', 'Works with']) assert.ok(jumps.includes(j), `some cars: a link to ${j}: ${jumps}`);
        await page.locator('#si-details .si-jump button:has-text("Works with")').click();
        await page.waitForFunction(() => { const r = document.getElementById('si-works').getBoundingClientRect(); return r.top < innerHeight && r.bottom > 0; }, null, { timeout: 5000 });
      }
      assert.deepEqual(errors, [], q);
      await page.close();
    }
    await some.close();
    await every.close();
  } finally {
    await server.stop();
    await browser.close();
  }
});

test('old links land by the connections as they are now: after one is added or removed, and with the overview unread', { skip, timeout: 240000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  const base = `${server.origin}/api/v1`;
  const passwordIn = (page) => page.locator('dialog[open] input[type="password"]:not([name="token"])');
  try {
    const every = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    // no TeslaFi account: add one on the page, go back, then #teslafi lands on its page (not on the page to add one)
    {
      const del = await every.request.delete(`${base}/integrations/teslafi/accounts/fa1`, { headers: H, data: { confirm_password: PW } });
      assert.ok(del.ok(), await del.text());
      const { page, errors: e } = await open(every, `${server.origin}/settings/integrations#teslafi`, '#si-conn .ta-add');
      assert.match(await page.evaluate(() => location.search), /add=teslafi/, 'no TeslaFi account: #teslafi is the page to add one');
      await page.locator('#si-conn .ta-add button:has-text("Add a TeslaFi token")').click();
      await page.locator('dialog[open] input[name="token"]').fill('made-up-teslafi-token');
      await passwordIn(page).fill(PW);
      await page.locator('dialog[open] button[type="submit"]').click();
      await page.locator('dialog[open]').waitFor({ state: 'detached', timeout: 30000 });
      await page.waitForFunction(() => /conn=teslafi(:|%3A)fa2/.test(location.search), null, { timeout: 10000 });
      await page.locator('#si-conn .cd-back').click();
      await page.waitForFunction(() => !/conn=|add=/.test(location.search), null, { timeout: 10000 });
      await page.evaluate(() => { location.hash = 'teslafi'; });
      await page.waitForFunction(() => /conn=teslafi(:|%3A)fa2/.test(location.search) || /add=/.test(location.search), null, { timeout: 10000 });
      assert.match(await page.evaluate(() => location.search), /conn=teslafi(:|%3A)fa2/, '#teslafi after adding one: its page');
      await page.locator('#si-conn .cd-status').waitFor();
      assert.equal(await page.locator('#si-conn .cd-gone:not([hidden])').count(), 0, 'not the "not here any more" page');
      assert.deepEqual(e, [], 'added, then #teslafi');
      await page.close();
    }
    // the only Tesla account removed on its page: #tesla then lands on the page to add one (not on the removed one's)
    {
      const list = await (await every.request.get(`${base}/integrations/tesla/accounts`, { headers: H })).json();
      assert.equal(list.items.length, 1, 'one Tesla account to start with');
      const id = list.items[0].id;
      const { page, errors: e } = await open(every, `${server.origin}/settings/integrations?conn=tesla:${id}`, '#si-conn .cd-actions .ta-remove');
      await page.locator('#si-conn .cd-actions button.ta-remove:has-text("Remove")').click();
      await passwordIn(page).fill(PW);
      await page.locator('dialog[open] button[type="submit"]').click();
      await page.locator('dialog[open]').waitFor({ state: 'detached', timeout: 15000 });
      await page.waitForFunction(() => !/conn=/.test(location.search), null, { timeout: 10000 });
      await page.evaluate(() => { location.hash = 'tesla'; });
      await page.waitForFunction(() => /add=tesla|conn=tesla/.test(location.search), null, { timeout: 10000 });
      assert.match(await page.evaluate(() => location.search), /add=tesla/, '#tesla after the only account is removed: the page to add one');
      await page.locator('#si-conn .ta-add').waitFor();
      assert.deepEqual(e, [], 'removed, then #tesla');
      await page.close();
    }
    await every.close();

    // the overview cannot be read: All settings still lists every connection and every add page, and old links land
    const unread = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    let asked = 0;
    // (the live stream's `connections` events carry the overview too, the dev server's first about 0.5 s after a page
    // opens: with one in, the states are known and the list rightly shows them. So the stream is shut here)
    await unread.route((u) => u.pathname === '/api/v1/events', (route) => route.abort());
    await unread.route((u) => u.pathname === '/api/v1/integrations/overview', (route) => {
      asked += 1;
      return route.fulfill({ status: 503, contentType: 'application/json', body: JSON.stringify({ error: { code: 'unavailable', message: 'Made-up outage.' } }) });
    });
    {
      const { page, errors: e } = await open(unread, `${server.origin}/settings/integrations?tab=details`, '#si-list .si-list-row');
      assert.ok(asked > 0, 'the overview was asked for');
      const rows = await page.$$eval('#si-list .si-list-row', (as) => as.map((a) => a.dataset.conn));
      for (const want of ['teslafi:fa2', 'teslamate_mqtt', 'teslamate_db', 'wall_connector:wc1', 'mqtt']) assert.ok(rows.includes(want), `overview unread: a row for ${want}: ${rows}`);
      assert.ok(!rows.some((r) => r.startsWith('tesla:')), 'the removed Tesla account is not listed');
      const adds = await page.$$eval('#si-list [data-add]', (as) => as.map((a) => a.dataset.add));
      assert.deepEqual(adds.sort(), ['mqtt_broker', 'tesla', 'teslafi', 'wall_connector'], 'every add page');
      assert.match(await page.locator('#si-list').innerText(), /could not be read/i, 'it says the states could not be read');
      await page.locator('#si-list .si-list-row[data-conn="teslafi:fa2"]').click();
      await page.waitForFunction(() => /conn=teslafi(:|%3A)fa2/.test(location.search), null, { timeout: 10000 });
      await page.locator('#si-conn .cd-status').waitFor();
      assert.deepEqual(e, [], 'overview unread, All settings');
      await page.close();
    }
    for (const [from, want, also] of [
      ['#teslafi', /conn=teslafi(:|%3A)fa2/, '#si-conn .cd-status'],
      ['#tesla', /add=tesla/, '#si-conn .ta-add'],
      ['#wall-connector', /tab=details/, '#si-list #wall-connector .si-list-row'],
      ['#teslamate-database', /conn=teslamate_db/, '#si-conn .cd-status'],
    ]) {
      const { page, errors: e } = await open(unread, `${server.origin}/settings/integrations${from}`, also);
      assert.match(await page.evaluate(() => location.search), want, `overview unread: ${from} lands at ${want}`);
      assert.deepEqual(e, [], `overview unread: ${from}`);
      await page.close();
    }
    await unread.close();
  } finally {
    await server.stop();
    await browser.close();
  }
});

test('an account added elsewhere: its live event is not undone by a kept read, and #teslafi lands on its page', { skip, timeout: 120000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  const base = `${server.origin}/api/v1`;
  try {
    const every = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const del = await every.request.delete(`${base}/integrations/teslafi/accounts/fa1`, { headers: H, data: { confirm_password: PW } });
    assert.ok(del.ok(), await del.text());
    // the page is loaded with no TeslaFi account from a link under the pointer (its reads prefetched, so kept warm for
    // 10 s), then one is added through the API
    const page = await every.newPage();
    const errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    await page.goto(`${server.origin}/settings/display`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-display', null, { timeout: 30000 });
    const link = page.locator('a[href="/settings/integrations"]').first();
    const loaded = Date.now();
    const warmed = page.waitForResponse((r) => new URL(r.url()).pathname === '/api/v1/integrations/overview', { timeout: 10000 });
    await link.hover();
    await warmed;
    await link.click();
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-integrations', null, { timeout: 30000 });
    await page.waitForSelector('#si-overview .co-row', { state: 'attached', timeout: 20000 });
    const add = await every.request.post(`${base}/integrations/teslafi/accounts`, { headers: H, data: { label: 'Made-up garage', token: 'made-up-teslafi-token', confirm_password: PW } });
    assert.ok(add.ok(), await add.text());
    const { id } = await add.json();
    // its live event: the Overview lists it
    await page.waitForFunction(() => /Made-up garage/.test(document.querySelector('#si-overview')?.textContent || ''), null, { timeout: 8000 });
    // past the few seconds the list is taken as it is (the link reads it again first), still within the 10 s
    await page.waitForTimeout(5500);
    assert.ok(Date.now() - loaded < 10000, `followed within 10 s of the page's reads (${Date.now() - loaded} ms)`);
    await page.evaluate(() => { location.hash = 'teslafi'; });
    await page.waitForFunction(() => /conn=|add=|tab=/.test(location.search), null, { timeout: 10000 });
    assert.match(await page.evaluate(() => location.search), new RegExp(`conn=teslafi(:|%3A)${id}`), '#teslafi: the account added since, on its page');
    await page.locator('#si-conn .cd-status').waitFor({ timeout: 10000 });
    assert.equal(await page.locator('#si-conn .cd-gone:not([hidden])').count(), 0, 'not the "not here any more" page');
    assert.deepEqual(errors, [], 'added elsewhere, then #teslafi');
    await page.close();
    await every.close();
  } finally {
    await server.stop();
    await browser.close();
  }
});

test('Remove is only inside a connection\'s own page: none on the Overview or All settings, the same confirm, back to the Overview', { skip, timeout: 240000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  const base = `${server.origin}/api/v1`;
  const passwordIn = (page) => page.locator('dialog[open] input[type="password"]');
  // any Remove on a list of connections (a button, or the old row markers)
  const listRemove = '#si-overview button:has-text("Remove"), #si-list button:has-text("Remove"), #si-overview [data-remove], #si-list [data-remove], .co-remove, .si-list-remove';
  // the Overview's row of a connection (its link carries ?conn=<id>)
  const rowOf = (page, id) => page.$$eval('#si-overview .co-row', (as, want) => as.findIndex((a) => new URL(a.href, location.href).searchParams.get('conn') === want), id);
  try {
    const every = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    // the Overview and All settings: no Remove on any row, no room kept for it, no word of it in the note
    {
      const { page, errors: e } = await open(every, `${server.origin}/settings/integrations`, '#si-overview .co-row');
      for (const id of ['tesla:ta1', 'teslafi:fa1', 'teslamate_mqtt', 'wall_connector:wc1']) assert.ok(await rowOf(page, id) >= 0, `the Overview lists ${id}`);
      assert.equal(await page.locator(listRemove).count(), 0, 'the Overview: no Remove on a row');
      assert.equal(await page.$('#si-overview .co-table--acts, #si-overview .co-acts'), null, 'the Overview: no room kept for Remove');
      assert.doesNotMatch(await page.locator('#si-overview .co-note').innerText(), /Remove/, 'the Overview\'s note says nothing of Remove');
      // the heading says what the share is, once, not every row under it: "0 %" over "Not in a problem" said the opposite of a problem row
      const up = await page.locator('#si-overview .co-row .co-up .co-s').allTextContents();
      assert.ok(up.length && up.every((t) => /^(Off all week)?$/.test(t)), up.join(' | '));
      assert.match(await page.locator('#si-overview .co-headrow').textContent(), /Time without a problem, 24 h \/ 7 d/);
      assert.doesNotMatch(await page.locator('#si-overview').innerText(), /in 0.s\b/, 'due now, never in 0 s');
      // a CAN Bridge in trouble: its own page gives the reason in the row's words
      const why = await page.$$eval('#si-overview .co-row[data-status="problem"]', (as) => as.map((a) => [new URL(a.href, location.href).searchParams.get('conn'), a.querySelector('.co-reason').textContent]).find(([id]) => id?.startsWith('smo:')));
      assert.ok(why?.[1], `a CAN Bridge with a problem, with its reason: ${why}`);
      const own = await open(every, `${server.origin}/settings/integrations?conn=${encodeURIComponent(why[0])}`, '#si-conn .cd-head .cd-reason');
      await own.page.waitForFunction((want) => document.querySelector('#si-conn .cd-head .cd-reason').textContent.includes(want), why[1], { timeout: 10000 });
      assert.deepEqual(own.errors, [], 'its page');
      await own.page.close();
      await page.locator('#si-tab-details').click();
      await page.locator('#si-list .si-list-row').first().waitFor({ timeout: 10000 });
      assert.equal(await page.locator(listRemove).count(), 0, 'All settings: no Remove on a row');
      assert.deepEqual(e, [], 'the lists');
      await page.close();
    }
    // each connection that can be removed: opened from its Overview row, Remove in its row of actions with its confirm
    // (the password asked, what stays said); Cancel removes nothing, then removed it is gone from the Overview
    const KINDS = [
      ['wall_connector:wc1', /charges already stored stay/, async () => (await every.request.get(`${base}/integrations/wall-connectors/wc1`, { headers: H })).status() === 404],
      ['teslafi:fa1', /history already stored from it stays/, async () => !(await (await every.request.get(`${base}/integrations/teslafi/accounts`, { headers: H })).json()).items.some((a) => a.id === 'fa1')],
      ['tesla:ta1', /history already stored from it stays/, async () => !(await (await every.request.get(`${base}/integrations/tesla/accounts`, { headers: H })).json()).items.some((a) => a.id === 'ta1')],
      ['teslamate_mqtt', /history already stored from it stays/, async () => (await (await every.request.get(`${base}/integrations/teslamate`, { headers: H })).json()).enabled === false],
    ];
    for (const [id, stays, removed] of KINDS) {
      const { page, errors: e } = await open(every, `${server.origin}/settings/integrations`, '#si-overview .co-row');
      const i = await rowOf(page, id);
      assert.ok(i >= 0, `${id}: its row on the Overview`);
      await page.locator('#si-overview .co-row').nth(i).click();
      await page.waitForFunction((want) => new URLSearchParams(location.search).get('conn') === want, id, { timeout: 10000 });
      const rm = page.locator('#si-conn .cd-config .cd-actions button.btn--danger:has-text("Remove")');
      await rm.waitFor({ timeout: 15000 });
      assert.equal(await rm.count(), 1, `${id}: one Remove, in its row of actions`);
      assert.ok(await page.locator('#si-conn .cd-config .cd-actions button:has-text("Pause"), #si-conn .cd-config .cd-actions button:has-text("Resume")').count(), `${id}: Remove beside Pause`);
      await rm.click();
      await passwordIn(page).waitFor({ timeout: 10000 });
      assert.match(await page.locator('dialog[open]').innerText(), stays, `${id}: the confirm says what stays`);
      await cancelDialog(page);
      assert.equal(await removed(), false, `${id}: Cancel removes nothing`);
      await rm.click();
      await passwordIn(page).fill(PW);
      await page.locator('dialog[open] button[type="submit"]').click();
      await page.locator('dialog[open]').waitFor({ state: 'detached', timeout: 15000 });
      assert.equal(await removed(), true, `${id}: removed`);
      if (id === 'teslamate_mqtt') {
        // one TeslaMate is one setting: its page now shows how to add it again, with no Remove; its rows stay, as not added
        await page.waitForFunction(() => !document.querySelector('#si-conn .cd-actions .ta-remove'), null, { timeout: 10000 });
        await page.locator('#si-conn').getByText('Nothing is read before that').waitFor({ timeout: 10000 });
        await page.locator('#si-conn .cd-back').click();
        await page.waitForFunction(() => !/conn=/.test(location.search), null, { timeout: 10000 });
        // the Overview was read again on the Remove (not left to its next poll): both rows say not set up at once
        await page.waitForFunction(() => ['teslamate_mqtt', 'teslamate_db'].every((want) => [...document.querySelectorAll('#si-overview .co-row')]
          .some((a) => new URL(a.href, location.href).searchParams.get('conn') === want && /Not set up/.test(a.textContent))), null, { timeout: 4000 });
      } else {
        // back on the Overview by itself, the row gone at once
        await page.waitForFunction(() => !/conn=/.test(location.search), null, { timeout: 10000 });
        await page.locator('#si-overview').waitFor({ state: 'visible', timeout: 10000 });
        await page.waitForFunction((want) => ![...document.querySelectorAll('#si-overview .co-row')].some((a) => new URL(a.href, location.href).searchParams.get('conn') === want), id, { timeout: 10000 });
      }
      assert.equal(await page.locator(listRemove).count(), 0, `${id}: still no Remove on the Overview`);
      assert.deepEqual(e, [], `${id}: removed on its page`);
      await page.close();
    }
    // a phone: no Remove on the Overview and no sideways scroll; on a connection's page Remove is in its row of actions
    const phone = await browser.newContext({ ...playwright.devices['iPhone 13'] });
    {
      const { page, errors: e } = await open(phone, `${server.origin}/settings/integrations`, '#si-overview .co-row');
      assert.equal(await page.locator(listRemove).count(), 0, 'phone, the Overview: no Remove on a row');
      assert.equal(await sideways(page), 0, 'phone, the Overview: no sideways scroll');
      assert.deepEqual(e, [], 'phone, the Overview');
      await page.close();
    }
    {
      // the other Wall Connector (the first was removed above)
      const { page, errors: e } = await open(phone, `${server.origin}/settings/integrations?conn=${encodeURIComponent('wall_connector:wc2')}`, '#si-conn .cd-actions .ta-remove');
      assert.ok(await page.locator('#si-conn .cd-actions button.btn--danger:has-text("Remove")').isVisible(), 'phone: Remove in the row of actions');
      assert.equal(await sideways(page), 0, 'phone, a connection\'s page: no sideways scroll');
      assert.deepEqual(e, [], 'phone, a connection\'s page');
      await page.close();
    }
    await phone.close();
    await every.close();
  } finally {
    await server.stop();
    await browser.close();
  }
});

// Before the page's own scripts: a stream that opens at once and sends only what window.__send is given.
function fakeStream() {
  const open = new Set();
  window.EventSource = class extends EventTarget {
    constructor(url) {
      super();
      this.url = String(url);
      this.readyState = 0;
      setTimeout(() => {
        if (this.readyState === 2) return;
        this.readyState = 1;
        open.add(this);
        this.dispatchEvent(new Event('open'));
      }, 0);
    }
    close() { this.readyState = 2; open.delete(this); }
  };
  window.__send = (type, data) => {
    for (const es of open) es.dispatchEvent(new MessageEvent(type, { data: JSON.stringify(data) }));
    return open.size;
  };
}
// the answer of GET `pathname` as `change(body, url)` leaves it (whole each time, never a 304)
async function answered(page, pathname, change) {
  await page.route((u) => u.pathname === pathname, async (route) => {
    if (route.request().method() !== 'GET') { await route.fallback(); return; }
    const { 'if-none-match': _, ...headers } = route.request().headers();
    const res = await route.fetch({ headers });
    const body = await res.json();
    change(body, new URL(route.request().url()));
    const { etag: __, ...out } = res.headers();
    await route.fulfill({ status: 200, headers: out, json: body }).catch(() => {}); // (the page may have left it)
  });
}
async function livePage(browser, { clock = false } = {}) {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: 'block' });
  await context.addInitScript(fakeStream);
  const page = await context.newPage();
  if (clock) await page.clock.install();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  return { context, page, errors };
}
const goConn = async (page, server, conn, wait) => {
  await page.goto(`${server.origin}/settings/integrations?conn=${encodeURIComponent(conn)}`);
  await page.waitForSelector(wait, { state: 'attached', timeout: 30000 });
};

test('Supercharger invoices: a job event keeps the month picked, and the sessions not matched follow the counts', { skip, timeout: 120000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  try {
    const { context, page, errors } = await livePage(browser);
    let sites = ['Alphaville'];
    await answered(page, '/api/v1/integrations/invoices', (b) => {
      const one = { id: 's0', site: '', start_ms: 1780000000000, total: 12.5, currency: 'USD', fees: [], charge: null };
      b.items = sites.map((site, i) => ({ ...one, id: `s${i}`, site }));
    });
    await goConn(page, server, 'tesla:ta1', '#tesla-invoices .inv-list li');
    const list = () => page.$$eval('#tesla-invoices .inv-list li', (els) => els.map((e) => e.firstElementChild.textContent));
    assert.deepEqual(await list(), ['Alphaville']);
    const picked = await page.$eval('#tesla-invoices select', (s) => { s.value = s.options[3].value; s.dispatchEvent(new Event('change', { bubbles: true })); return s.value; });
    const link = () => page.$eval('#tesla-invoices .inv-month a', (a) => a.getAttribute('href'));
    const href = await link();
    const status = (await page.evaluate(() => fetch('/api/v1/integrations/tesla', { headers: { 'X-Sentry-Mate': '1' } }).then((r) => r.json()))).invoices;
    // the same counts: only the time of the check
    await page.evaluate((d) => window.__send('job', d), { kind: 'invoices', id: 'tesla', status: { ...status, requests_today: 7 } });
    await page.waitForFunction(() => /7 requests today/.test(document.querySelector('#tesla-invoices')?.textContent || ''), null, { timeout: 10000 });
    assert.equal(await page.$eval('#tesla-invoices select', (s) => s.value), picked, 'the month picked stays');
    assert.equal(await link(), href, 'and the link is still of it');
    // invoices Tesla does not give are said, and not called downloaded
    await page.evaluate((d) => window.__send('job', d), { kind: 'invoices', id: 'tesla', status: { ...status, pdfs_waiting: 0, pdfs_unavailable: 2 } });
    await page.waitForFunction(() => {
      const t = document.querySelector('#tesla-invoices')?.textContent || '';
      return /2 not available: Tesla did not give them/.test(t) && !/All downloaded/.test(t);
    }, null, { timeout: 10000 });
    // how far Tesla's history was read, and that some may be missing
    await page.evaluate((d) => window.__send('job', d), { kind: 'invoices', id: 'tesla', status: { ...status, backfill: 'done', end: 'same_page' } });
    await page.waitForFunction(() => /bills read, the oldest from .*Tesla kept giving the same page/.test(document.querySelector('#tesla-invoices .inv-history')?.textContent || ''), null, { timeout: 10000 });
    // a session more
    sites = ['Alphaville', 'Betatown'];
    await page.evaluate((d) => window.__send('job', d), { kind: 'invoices', id: 'tesla', status: { ...status, sessions: status.sessions + 1, unmatched: status.unmatched + 1 } });
    await page.waitForFunction(() => document.querySelectorAll('#tesla-invoices .inv-list li').length === 2, null, { timeout: 10000 });
    assert.deepEqual(await list(), ['Alphaville', 'Betatown']);
    assert.equal(await link(), href, 'the link is still of the month picked');
    assert.deepEqual(errors, []);
    await context.close();
  } finally {
    await server.stop();
    await browser.close();
  }
});

// one page, what it is read with changed under it; `run({ page, server })`
async function withPage(run, args = []) {
  const browser = await playwright.chromium.launch();
  const server = await devServer(args);
  try {
    const { context, page, errors } = await livePage(browser);
    await run({ page, server });
    assert.deepEqual(errors, []);
    await context.close();
  } finally {
    await server.stop();
    await browser.close();
  }
}
const says = (page, sel, re, timeout = 25000) => page.waitForFunction(([s, src]) => [...document.querySelectorAll(s)].some((e) => new RegExp(src).test(e.textContent || '')), [sel, re.source], { timeout });

test('All settings: a read of the states that fails does not take away the states the page has while the stream is open', { skip, timeout: 120000 }, async () => {
  await withPage(async ({ page, server }) => {
    let down = false;
    await page.route((u) => u.pathname === '/api/v1/integrations/overview', (route) => (down
      ? route.fulfill({ status: 503, contentType: 'application/json', body: JSON.stringify({ error: { code: 'unavailable', message: 'Made-up outage.' } }) })
      : route.fallback()));
    await page.goto(`${server.origin}/settings/integrations`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-integrations', null, { timeout: 30000 });
    await page.waitForFunction(() => window.__send('none', {}) === 1, null, { timeout: 10000 });
    const row = () => page.locator('#si-list .si-list-row[data-conn="mqtt"]').textContent();
    const before = await row();
    assert.match(before, /·/, 'its state');
    down = true;
    const failed = page.waitForResponse((r) => new URL(r.url()).pathname === '/api/v1/integrations/overview' && r.status() === 503, { timeout: 15000 });
    await page.locator('#si-tab-details').click();
    await failed;
    // (time for the reads of each kind, which would take its place)
    await page.waitForTimeout(1500);
    assert.equal(await row(), before);
    assert.doesNotMatch(await page.locator('#si-list').innerText(), /could not be read/i);
  });
});

test('MQTT publishing: the broker status follows the connection without a press of Refresh', { skip, timeout: 120000 }, async () => {
  await withPage(async ({ page, server }) => {
    let up = false;
    await answered(page, '/api/v1/settings/mqtt/status', (b) => { Object.assign(b, { enabled: true, connected: up, broker: '192.0.2.5' }); });
    await goConn(page, server, 'mqtt', '#si-conn .si-status-top');
    await says(page, '.si-status-top', /Not connected/);
    up = true;
    await says(page, '.si-status-top', /^Connected/);
  });
});

test('a Tesla account that could not be read is not called removed, and can be read again', { skip, timeout: 120000 }, async () => {
  for (const [conn, base] of [['tesla:ta1', 'tesla'], ['teslafi:fa1', 'teslafi']]) {
    await withPage(async ({ page, server }) => {
      let down = true;
      const status = (route) => (down && route.request().method() === 'GET'
        ? route.fulfill({ status: 403, json: { error: { code: 'made_up', message: 'Not now.' } } }) : route.fallback());
      await page.route((u) => u.pathname === `/api/v1/integrations/${base}/accounts`, status);
      await goConn(page, server, conn, '#si-conn .cd-status');
      await says(page, '#si-conn .cd-status', /could not be read/);
      assert.equal(await page.locator('#si-conn .cd-gone').isVisible(), false, `${conn}: not called removed`);
      assert.doesNotMatch(await page.locator('#si-conn').innerText(), /not here any more/);
      down = false;
      // (the page reads it again by itself too: the button may be gone by then)
      await page.locator('#si-conn .cd-status button:has-text("Try again")').click({ timeout: 3000 }).catch(() => {});
      await page.waitForSelector('#si-conn .cd-config .cd-actions', { timeout: 25000 });
      await page.waitForFunction(() => !/could not be read/.test(document.querySelector('#si-conn .cd-status')?.textContent || ''), null, { timeout: 5000 });
    });
  }
});

test('an account\'s page follows what is read of it, and keeps what is being typed', { skip, timeout: 180000 }, async () => {
  for (const [conn, base, form] of [['tesla:ta1', 'tesla', '.ta-name-form'], ['teslafi:fa1', 'teslafi', '.tf-name-form']]) {
    await withPage(async ({ page, server }) => {
      let later = false;
      await answered(page, `/api/v1/integrations/${base}/accounts`, (b) => {
        if (later) for (const a of b.items) Object.assign(a, { rate_limited_until_ms: Date.now() + 3600000, version: a.version + 1, label: 'Changed elsewhere' });
      });
      await goConn(page, server, conn, `#si-conn ${form}`);
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-integrations', null, { timeout: 30000 });
      const name = page.locator(`${form} input[name="label"]`);
      const was = await name.inputValue();
      await name.fill('Half typed');
      const lists = [];
      page.on('request', (r) => { if (new URL(r.url()).pathname === '/api/v1/integrations/invoices') lists.push(r.url()); });
      later = true;
      await page.waitForSelector('#si-conn .cd-status .ta-limited', { timeout: 25000 });
      assert.equal(await name.inputValue(), 'Half typed', `${conn}: the name being typed stays`);
      // left as it was: the settings changed elsewhere are drawn
      await name.fill(was);
      await name.blur();
      await page.waitForFunction((s) => document.querySelector(`${s} input[name="label"]`)?.value === 'Changed elsewhere', form, { timeout: 25000 });
      assert.deepEqual(lists, [], `${conn}: the invoices not matched are not read again while their counts stay`);
    });
  }
});

test('a new token that is another Tesla account\'s is refused in words, in the dialog', { skip, timeout: 120000 }, async () => {
  await withPage(async ({ page, server }) => {
    await page.route((u) => u.pathname === '/api/v1/integrations/tesla/accounts/ta1', (route) => (route.request().method() === 'PATCH'
      ? route.fulfill({ status: 409, json: { error: { code: 'other_account', message: 'Made up.' } } }) : route.fallback()));
    await goConn(page, server, 'tesla:ta1', '#si-conn .cd-actions button');
    await page.locator('#si-conn button', { hasText: 'Replace token' }).first().click();
    await page.fill('dialog[open] textarea[name=refresh_token]', 'made-up-token');
    await page.fill('dialog[open] input[name=password]', PW);
    await page.locator('dialog[open] button[type="submit"]').click();
    // (as a change made elsewhere it would close the dialog)
    await says(page, 'dialog[open]', /This token is of another Tesla account/);
  });
});

test('How often Tesla is asked: a change made elsewhere while the dialog is open is not written over', { skip, timeout: 120000 }, async () => {
  await withPage(async ({ page, server }) => {
    const base = '/api/v1/integrations/tesla';
    let later = false, reads = 0, version = null;
    await answered(page, base, (b) => {
      if (!later) { version = b.version; return; }
      reads++;
      b.version += 1;
    });
    const sent = [];
    await page.route((u) => u.pathname === base, async (route) => {
      if (route.request().method() !== 'PATCH') { await route.fallback(); return; }
      sent.push(route.request().postDataJSON().version);
      await route.fulfill({ status: 409, json: { error: { code: 'stale_version', message: 'Changed meanwhile.' } } });
    });
    await goConn(page, server, 'tesla:ta1', '#si-conn .ta-pace button');
    await page.$eval('#si-conn .ta-pace button', (b) => b.click());
    await page.locator('dialog[open] input[type="password"]').fill(PW);
    later = true;
    // the second read begins once the first is taken in
    for (let i = 0; i < 160 && reads < 2; i++) await page.waitForTimeout(250);
    assert.ok(reads >= 2, 'the page read the settings again under the dialog');
    await page.locator('dialog[open] button[type="submit"]').click();
    for (let i = 0; i < 40 && !sent.length; i++) await page.waitForTimeout(250);
    assert.deepEqual(sent, [version], 'the version the dialog was opened with');
  });
});

test('TeslaFi: a time zone the browser knows by another name than its list is taken', { skip, timeout: 120000 }, async () => {
  await withPage(async ({ page, server }) => {
    await goConn(page, server, 'teslafi:fa1', '#si-conn .tf-name-form');
    const zone = page.locator('.tf-name-form input[name="time_zone"]');
    const both = await page.evaluate(() => {
      const list = Intl.supportedValuesOf('timeZone');
      return ['Asia/Kolkata', 'Asia/Calcutta', 'Europe/Kyiv', 'Europe/Kiev'].filter((z) => !list.includes(z));
    });
    assert.ok(both.length, 'names the list leaves out');
    await zone.fill('Nowhere/Nothing');
    await page.locator('.tf-name-form button[type="submit"]').click();
    await says(page, '.tf-name-form', /Nowhere\/Nothing is not a time zone/, 5000);
    await zone.fill(both[0]);
    await page.locator('.tf-name-form button[type="submit"]').click();
    await page.locator('dialog[open] input[type="password"]').waitFor({ timeout: 5000 });
    await cancelDialog(page);
  });
});

test('the MQTT broker\'s page follows who is connected and which car publishes, and keeps a prefix being typed', { skip, timeout: 120000 }, async () => {
  await withPage(async ({ page, server }) => {
    let live = false;
    await answered(page, '/api/v1/integrations/mqtt-broker', (b) => {
      b.topics = { enabled: true, cars: [{ car: 'c1', prefix: 'sentrymate/made-up', live, stream_on: true }] };
      for (const l of b.logins) l.connected = live ? 1 : 0;
    });
    await goConn(page, server, 'mqtt_broker', '#mqtt-broker-topics .mb-car');
    await says(page, '.mb-car', /waiting for frames/);
    await says(page, '.mb-login', /not connected/);
    const prefix = page.locator('.mb-car input').first();
    await prefix.fill('sentrymate/half');
    live = true;
    await says(page, '.mb-car', /Publishing/);
    await page.waitForFunction(() => ![...document.querySelectorAll('.mb-login')].some((e) => /not connected/.test(e.textContent)), null, { timeout: 5000 });
    assert.equal(await prefix.inputValue(), 'sentrymate/half');
  }, ['--carlink-login']);
});

test('a Wall Connector\'s page: its readings follow, and those of one that does not answer are not called now', { skip, timeout: 120000 }, async () => {
  await withPage(async ({ page, server }) => {
    let up = false;
    await answered(page, '/api/v1/integrations/wall-connectors', (b) => {
      const c = b.items.find((x) => x.id === 'wc1');
      c.paused = false;
      c.status.state = up ? 'ok' : 'unreachable';
      c.vitals = { ...c.vitals, at_ms: c.added_ms, contactor_closed: true, vehicle_connected: true, current_a: 12, phases: 1 };
    });
    await goConn(page, server, 'wall_connector:wc1', '#si-conn .wc-now');
    const label = () => page.$eval('#si-conn .wc-now > .metric-label', (e) => e.textContent);
    assert.match(await label(), /^Last read/);
    const name = page.locator('#si-conn .cd-config input[name="name"]');
    await name.fill('Half typed');
    up = true;
    await says(page, '#si-conn .wc-now > .metric-label', /^Charging now$/);
    assert.equal(await name.inputValue(), 'Half typed');
  });
});
