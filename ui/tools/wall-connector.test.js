// The Tesla Wall Connector (Gen 3) in the UI, in Chromium on the dev API server, every built-in pack: Settings: Integrations
// has a Wall Connector section (#wall-connector) with its connectors, status, lifetime totals, alerts, the plain-HTTP note
// and a Test that explains a Gen 2 (`no_api`) and shows a Gen 3's firmware, part and serial number; Pause asks the password
// again and sends it; the car's Charging now card shows the connector's amps, volts, phases and "Added from the wall"
// with "Data from the Wall Connector"; a charge's page shows the energy from the wall, the efficiency, the losses and the
// cost; the Connections overview has the connectors' rows; the connector notices show in the bar of Data health. The
// section and the card are also pixel checked (ui/tools/pixel.js) on a computer and on a phone, and nothing is wider than
// the window. Run: node --test ui/tools/wall-connector.test.js. `PACKS=a,b` runs only those. Skipped without Playwright.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const { BUILTIN_PACKS } = require('./builtin-packs');
const { pixelChecks } = require('./pixel');
const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

const PACKS = (process.env.PACKS || BUILTIN_PACKS.join(',')).split(',').filter(Boolean);
const PW = 'sentry-mate-dev';
const PIXEL = { tol: 0.5, near: 3, fracTol: 0.05, maxFindings: 300 };

function devServer(pack, extra = []) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', pack),
      '--port', '0', '--freeze-clock', ...extra], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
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

async function open(context, origin, url, ready, answers = {}) {
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  for (const [pathname, f] of Object.entries(answers)) {
    await page.route((u) => u.pathname === pathname, async (route) => {
      const res = await route.fetch();
      const body = await res.json();
      f(body);
      await route.fulfill({ response: res, json: body });
    });
  }
  await page.goto(origin + url);
  await page.waitForFunction((p) => document.documentElement.dataset.ready === p, ready, { timeout: 30000 });
  return { page, errors };
}

/** Pixel findings that lie inside the element `selector`. */
async function pixelIn(page, selector) {
  const res = await page.evaluate(pixelChecks, PIXEL);
  const box = await page.evaluate((s) => { const r = document.querySelector(s).getBoundingClientRect(); return { x: r.left + scrollX, y: r.top + scrollY, w: r.width, h: r.height }; }, selector);
  return res.findings.filter((f) => f.box.x >= box.x - 1 && f.box.y >= box.y - 1 && f.box.x + f.box.w <= box.x + box.w + 1 && f.box.y + f.box.h <= box.y + box.h + 1)
    .filter((f) => !(f.kind === 'hidden' && /header#topbar/.test(f.what))) // the sticky top bar over text scrolled under it
    .map((f) => `${f.kind} ${f.selector}: ${f.what}`);
}
const sideways = (page) => page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);

for (const pack of PACKS) {
  test(`${pack}: the Wall Connector section, its test, pause, alerts and sizes`, { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      for (const [name, opts] of [['computer', { viewport: { width: 1440, height: 900 } }], ['phone', { ...playwright.devices['iPhone 13'] }]]) {
        const context = await browser.newContext(opts);
        const alerts = (b) => { b.items[0].alerts = ['Wi-Fi connection lost']; b.items[0].lifetime.thermal_foldbacks = 2; };
        const { page, errors } = await open(context, server.origin, '/settings/integrations?tab=details#wall-connector', 'settings-integrations', name === 'computer' ? { '/api/v1/integrations/wall-connectors': alerts } : {});
        const sec = page.locator('#wall-connector');
        assert.match(await sec.locator('.ta-head-pill').innerText(), name === 'computer' ? /Reading 2/ : /Reading one/, `${name}: head (the computer run paused one)`);
        assert.equal(await sec.locator('.wc-conn').count(), 3, `${name}: three connectors`);
        const text = await sec.innerText();
        assert.match(text, /plain HTTP/);
        assert.match(text, /no password and no token/);
        assert.match(text, /four GET requests/);
        assert.match(text, /GET \/api\/1\/vitals/);
        assert.match(text, /Gen 2 Wall Connector has no API/, `${name}: the Gen 2 connector says why`);
        assert.match(text, /WC-TEST-0001/);
        assert.match(text, /Thermal foldbacks/);
        assert.match(text, /Lifetime/);
        if (name === 'computer') assert.match(await sec.locator('.wc-alert').first().innerText(), /Wi-Fi connection lost/, 'an alert is shown in the section');
        // the place's hint: without one, the cars' charges and power still tell
        const PLACE_HINT = /With a place, a car charging somewhere else at the same time is never taken for the one on it; without one, the cars' charges and power still tell, when they can\./;
        assert.match(await sec.locator('.wc-add').innerText(), PLACE_HINT, `${name}: the add form's place hint`);
        assert.equal(await sec.locator('.wc-add select[name="place"] option[value=""]').innerText(), 'No place');
        assert.match(await sec.locator('#wall-connector-wc3').innerText(), /none: its sessions are matched by time and power only/, `${name}: a connector without a place says so`);
        if (name === 'computer') {
          await sec.locator('#wall-connector-wc1 button:has-text("Change")').click();
          const dlg = page.locator('dialog[open]');
          await dlg.locator('select[name="place"]').waitFor();
          assert.match(await dlg.innerText(), PLACE_HINT, 'the change form\'s place hint');
          await dlg.locator('button:has-text("Cancel")').click();
          await dlg.waitFor({ state: 'detached' }).catch(() => {});
        }
        // the Test button: a Gen 2, then a Gen 3
        const host = sec.locator('.wc-add input[name="host"]');
        await host.fill('192.0.2.99');
        await sec.locator('.wc-add button:has-text("Test")').click();
        await sec.locator('.wc-test-gen2').waitFor();
        assert.match(await sec.locator('.wc-test-gen2').innerText(), /no Wall Connector API.*Gen 2/s);
        await host.fill('192.0.2.77');
        await sec.locator('.wc-add button:has-text("Test")').click();
        await sec.locator('.wc-test-line.ok').waitFor();
        const ok = await sec.locator('.wc-test-line.ok').innerText();
        assert.match(ok, /24\.12\.3/);
        assert.match(ok, /1529455-02-D/);
        assert.match(ok, /WC-TEST-\d+/);
        // a bad address is said under its field and nothing is sent
        await host.fill('http://192.0.2.77');
        await sec.locator('.wc-add button:has-text("Test")').click();
        assert.match(await sec.locator('.wc-add .form-error:not([hidden])').first().innerText(), /without http/);
        await host.fill('');
        assert.equal(await sideways(page), 0, `${name}: no sideways scroll`);
        const bad = await pixelIn(page, '#wall-connector');
        assert.deepEqual(bad, [], `${name}: pixel problems in the section:\n${bad.join('\n')}`);
        // Pause asks the password again and sends it
        if (name === 'computer') {
          let sent = null;
          await page.route((u) => u.pathname === '/api/v1/integrations/wall-connectors/wc2', async (route) => {
            if (route.request().method() === 'PATCH') sent = route.request().postDataJSON();
            await route.continue();
          });
          await sec.locator('#wall-connector-wc2 button:has-text("Pause")').click();
          await page.locator('dialog input[type="password"]').fill(PW);
          await page.locator('dialog button[type="submit"]').click();
          await page.waitForFunction(() => document.querySelector('#wall-connector-wc2')?.dataset.state === 'paused', null, { timeout: 15000 });
          assert.equal(sent.paused, true);
          assert.equal(sent.confirm_password, PW);
          assert.equal(typeof sent.version, 'number');
        }
        assert.deepEqual(errors, [], `${name}: page errors`);
        await context.close();
      }
    } finally { await browser.close(); await server.stop(); }
  });

  test(`${pack}: Charging now, the charge page, the overview rows and the notices of the Wall Connector`, { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      for (const [name, opts] of [['computer', { viewport: { width: 1440, height: 900 } }], ['phone', { ...playwright.devices['iPhone 13'] }]]) {
        const context = await browser.newContext(opts);
        // the car that charges at the connector
        let r = await open(context, server.origin, '/cars/c2', 'car');
        const live = r.page.locator('.wc-live');
        await live.waitFor();
        const t = await live.innerText();
        assert.match(t, /Data from the Wall Connector/);
        assert.match(t, /Amps at the wall/);
        assert.match(t, /Volts at the wall/);
        assert.match(t, /Added from the wall/);
        assert.match(t, /phase/);
        assert.equal(await sideways(r.page), 0, `${name}: car page not wider than the window`);
        let bad = await pixelIn(r.page, '.wc-live');
        assert.deepEqual(bad, [], `${name}: pixel problems in the card block:\n${bad.join('\n')}`);
        // a car that is not charging at a connector has no such block
        const none = await open(context, server.origin, '/cars/c1', 'car');
        assert.equal(await none.page.locator('.wc-live').count(), 0);
        await none.page.close();
        // the charge page of the charge under way
        const id = await r.page.evaluate(async () => (await (await fetch('/api/v1/cars/c2/now')).json()).charge.charge_id);
        await r.page.close();
        r = await open(context, server.origin, `/cars/c2/charges/${id}`, 'charge');
        const panel = r.page.locator('.wc-charge');
        const pt = await panel.innerText();
        assert.match(pt, /Energy from the wall/);
        assert.match(pt, /Charging efficiency/);
        assert.match(pt, /9\d(\.\d)? ?%/, 'efficiency as a percent');
        assert.match(pt, /Lost on the way/);
        assert.match(pt, /Cost of the wall energy/);
        assert.match(pt, /Data from the Wall Connector/);
        assert.equal(await sideways(r.page), 0, `${name}: charge page not wider than the window`);
        bad = await pixelIn(r.page, '.wc-charge');
        assert.deepEqual(bad, [], `${name}: pixel problems in the wall panel:\n${bad.join('\n')}`);
        await r.page.close();
        // the overview rows
        r = await open(context, server.origin, '/settings/integrations', 'settings-integrations');
        const rows = r.page.locator('.co-row', { hasText: 'Wall Connector' });
        await rows.first().waitFor();
        assert.equal(await rows.count(), 3);
        const rt = await rows.first().innerText();
        assert.match(rt, /Wall Connector Garage/);
        assert.match(rt, /Live/);
        assert.match(rt, /charging/i);
        assert.match(rt, /\d+\s%\s\/\s\d+\s%/, 'worked % over 24 h and 7 d');
        assert.match(await rows.nth(2).innerText(), /Gen 2 Wall Connector/);
        assert.equal(await sideways(r.page), 0);
        await r.page.close();
        // the notices show on Data health
        const notices = (b) => {
          const d = (code, message, detail) => ({ code, level: 'warning', message, since_ms: null, fix_link: '/settings/integrations#wall-connector', detail });
          b.items.push(d('wall_connector_thermal_foldback', 'The Wall Connector Garage slowed charging for heat 2 times since it was added (a thermal foldback).', { connector: 'wc1', kind: 'thermal_foldback', value: '2' }),
            d('wall_connector_handle_hot', 'The Wall Connector Garage\'s handle reached 61 °C (over 55 °C).', { connector: 'wc1', kind: 'handle_hot', value: '61' }));
        };
        r = await open(context, server.origin, '/cars/c1/health', 'health', { '/api/v1/notices': notices });
        await r.page.locator('.notice[data-code="wall_connector_handle_hot"]').waitFor();
        assert.equal(await r.page.locator('.notice[data-code="wall_connector_thermal_foldback"]').count(), 1);
        const fix = await r.page.locator('.notice[data-code="wall_connector_handle_hot"] a').getAttribute('href');
        assert.equal(fix, '/settings/integrations#wall-connector');
        await r.page.close();
        await context.close();
      }
    } finally { await browser.close(); await server.stop(); }
  });

  test(`${pack}: Reports: Wall Connector for an admin and for a watch account`, { skip: !playwright && 'Playwright is not installed', timeout: 300000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    const watchServer = await devServer(pack, ['--role', 'watch']);
    try {
      for (const [name, opts] of [['computer', { viewport: { width: 1440, height: 900 } }], ['phone', { ...playwright.devices['iPhone 13'] }]]) {
        const context = await browser.newContext(opts);
        const { page, errors } = await open(context, server.origin, '/reports/wall-connector', 'wall-connector-report');
        const root = page.locator('.wcr-page');
        const text = await root.innerText();
        assert.match(text, /Energy from the wall/);
        assert.match(text, /Sessions/);
        assert.match(text, /Cost of that energy/);
        assert.match(text, /Charging efficiency/);
        assert.match(text, /Unknown car/, `${name}: the unknown car is a row`);
        // a car found without an admin is marked, an unknown one says why
        assert.ok(await page.locator('.wcr-page .tag:has-text("auto")').count() > 0, `${name}: a car found is marked auto`);
        assert.ok(await page.locator('.wcr-page .wcr-why').count() > 0, `${name}: an unknown car's session says why`);
        assert.match(text, /Data from the Wall Connector/);
        assert.match(text, /Lifetime|Energy, lifetime/);
        assert.match(text, /Thermal foldbacks/);
        assert.ok(await page.locator('.wcr-chart canvas').count() >= 2, `${name}: the energy and peak power charts are drawn`);
        assert.match(await page.locator('.page-actions a:has-text("Settings")').getAttribute('href'), /\/settings\/integrations#wall-connector$/);
        // no strip of its own under the title: the period is the top bar's, the controls sit in the panels they change
        assert.equal(await page.locator('.wcr-page > .panel:not(.tbl-panel):has(.filter-bar), .wcr-filters, .wcr-page .filter-bar').count(), 0, `${name}: no standalone toolbar box`);
        assert.equal(await page.locator('.wcr-page button.btn').filter({ hasText: /all time|days|24 h|this year|custom/i }).count(), 0, `${name}: no second period picker`);
        const barSeg = page.locator('.wcr-page [aria-label="One bar per"]');
        assert.equal(await barSeg.count(), 1);
        assert.equal(await barSeg.evaluate((e) => !!e.closest('.panel-head') && /^Energy per /.test(e.closest('.panel').querySelector('.panel-title').textContent)), true, `${name}: "One bar per" is in the energy panel's head`);
        const csv = page.locator('.wcr-page .csv-btn:has-text("Download sessions (CSV)")');
        assert.equal(await csv.count(), 1);
        assert.equal(await csv.evaluate((e) => e.closest('.tbl-panel')?.querySelector('.panel-title')?.textContent), 'Sessions', `${name}: the CSV is in the Sessions panel's head`);
        assert.equal(await csv.evaluate((e) => !!e.closest('.tbl-bar')), true);
        assert.equal(await page.locator('.page-actions select[aria-label="Which Wall Connector"]').count(), 1, `${name}: the connector picker is in the page head`);
        assert.match(await csv.getAttribute('href'), /wall-connector-report\?.*format=csv/);
        assert.ok(await page.locator('nav a[href="/reports/wall-connector"], .sidebar a[href="/reports/wall-connector"], a[href="/reports/wall-connector"]').count() > 0, `${name}: the menu links to the report`);
        assert.equal(await sideways(page), 0, `${name}: no sideways scroll`);
        const bad = await pixelIn(page, '.wcr-page');
        assert.deepEqual(bad, [], `${name}: pixel problems in the report:\n${bad.join('\n')}`);
        // a connector, then a week per bar
        await page.locator('select[aria-label="Which Wall Connector"]').selectOption('wc2');
        await page.waitForFunction(() => /wc2/.test(location.search) && document.querySelectorAll('.wcr-conn').length === 1, null, { timeout: 15000 });
        await page.locator('.seg-btn:has-text("Week")').click();
        await page.waitForFunction(() => /energy per week/i.test(document.body.innerText), null, { timeout: 15000 });
        // a link to one connector keeps the picker, with every connector in it
        if (name === 'computer') {
          const d = await open(context, server.origin, '/reports/wall-connector?connector=wc2', 'wall-connector-report');
          const pick = d.page.locator('select[aria-label="Which Wall Connector"]');
          assert.ok(await pick.isVisible(), 'a deep link keeps the picker');
          assert.equal(await pick.locator('option').count(), 4, 'all connectors and each of the three');
          assert.equal(await pick.inputValue(), 'wc2');
          await d.page.close();
        }
        // an admin says which car an unknown session was
        if (name === 'computer') {
          const sel = page.locator('.wcr-assign', { has: page.locator('option:has-text("Unknown car")') }).first();
          await sel.scrollIntoViewIfNeeded();
          const id = await sel.evaluate((e) => e.getAttribute('aria-label'));
          await sel.selectOption({ label: 'Atlas' });
          await page.waitForFunction((l) => ![...document.querySelectorAll('.wcr-assign')].some((x) => x.getAttribute('aria-label') === l && x.querySelector('option[value=""]')?.textContent === 'Unknown car'), id, { timeout: 15000 });
          assert.ok(await page.locator('.wcr-carpick .tag:has-text("by hand")').count() >= 1);
        }
        // the Integrations section links to the report
        const s = await open(context, server.origin, '/settings/integrations?tab=details#wall-connector', 'settings-integrations');
        assert.match(await s.page.locator('#wall-connector a:has-text("Open report")').getAttribute('href'), /\/reports\/wall-connector/);
        await s.page.close();
        assert.deepEqual(errors, [], `${name}: page errors`);
        await context.close();
        // a watch account: its own cars, nothing of the others, nothing to assign
        const wc = await browser.newContext(opts);
        const w = await open(wc, watchServer.origin, '/reports/wall-connector', 'wall-connector-report');
        const wt = await w.page.locator('.wcr-page').innerText();
        assert.doesNotMatch(wt, /Other cars/, `${name}: nothing of the other cars`);
        assert.doesNotMatch(wt, /Unknown car/);
        assert.equal(await w.page.locator('.wcr-assign').count(), 0, `${name}: nothing to assign`);
        assert.equal(await sideways(w.page), 0);
        assert.deepEqual(w.errors, []);
        await wc.close();
      }
    } finally { await browser.close(); await server.stop(); await watchServer.stop(); }
  });
}
