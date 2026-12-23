// The Tesla Wall Connector (Gen 3) in the UI, in Chromium on the dev API server, every built-in pack: Settings: Integrations
// gives each connector its own page (?conn=wall_connector:<id>) with its status, alerts, its settings (Test, Save with the
// password), the plain-HTTP note in a fold, the lifetime totals in Activity, and ?add=wall_connector with a Test that explains a Gen 2 (`no_api`) and shows a Gen 3's firmware, part and serial number; Pause asks the password
// again and sends it; the car's Charging now card shows the connector's amps, volts, phases and "Added from the wall"
// with "Data from the Wall Connector"; a charge's page shows the energy from the wall, the efficiency, the losses and the
// cost; the Connections overview has the connectors' rows; the connector notices show in the bar of Data health. The
// page and the card are also pixel checked (ui/tools/pixel.js) on a computer and on a phone, and nothing is wider than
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
  test(`${pack}: a Wall Connector's own page, adding one, its test, save, pause, alerts and sizes`, { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      for (const [name, opts] of [['computer', { viewport: { width: 1440, height: 900 } }], ['phone', { ...playwright.devices['iPhone 13'] }]]) {
        const context = await browser.newContext(opts);
        const alerts = (b) => { b.items[0].alerts = ['Wi-Fi connection lost']; b.items[0].lifetime.thermal_foldbacks = 2; };
        const answers = name === 'computer' ? { '/api/v1/integrations/wall-connectors': alerts } : {};
        const errors = [];
        // each connector has its own page: its status, its settings (Test, Save), how every one is read, its lifetime
        const at = async (q) => {
          const r = await open(context, server.origin, `/settings/integrations?${q}`, 'settings-integrations', answers);
          r.page.on('pageerror', (e) => errors.push(e.message));
          errors.push(...r.errors);
          await r.page.locator('#si-conn .cd-status').waitFor();
          return r.page;
        };
        let page = await at('conn=wall_connector:wc1');
        const conn = page.locator('#si-conn');
        await conn.locator('.wc-edit').waitFor();
        // how it reads, for every connector, in its fold (closed: its text is there all the same)
        const shared = await conn.locator('.cd-shared').evaluate((e) => e.textContent);
        assert.match(shared, /plain HTTP/);
        assert.match(shared, /no password and no token/);
        assert.match(shared, /four GET requests/);
        assert.match(shared, /GET \/api\/1\/vitals/);
        assert.equal(await conn.locator('.cd-shared').evaluate((e) => e.open), false, `${name}: the shared fold starts closed`);
        assert.match(await conn.locator('.cd-status').innerText(), /WC-TEST-0001/);
        if (name === 'computer') assert.match(await conn.locator('.wc-alert').first().innerText(), /Wi-Fi connection lost/, 'an alert is shown on its page');
        // the place's hint: without one, the cars' charges and power still tell
        const PLACE_HINT = /With a place, a car charging somewhere else at the same time is never taken for the one on it; without one, the cars' charges and power still tell, when they can\./;
        const edit = conn.locator('.wc-edit');
        assert.match(await edit.innerText(), PLACE_HINT, `${name}: the settings' place hint`);
        assert.equal(await sideways(page), 0, `${name}: no sideways scroll`);
        // the lifetime is in Activity, closed at first
        const act = conn.locator('.cd-activity');
        assert.equal(await act.evaluate((e) => e.open), false, `${name}: Activity starts closed`);
        await act.locator('summary').click();
        await act.locator('.wc-life').waitFor();
        assert.match(await act.innerText(), /Thermal foldbacks/);
        assert.match(await act.innerText(), /Lifetime/);
        // its own Test asks the address typed
        await edit.locator('button:has-text("Test")').click();
        await edit.locator('.wc-test-line.ok').waitFor();
        assert.match(await edit.locator('.wc-test-line.ok').innerText(), /24\.12\.3/);
        // the whole page pixel checked as it is used: Activity opened (its lifetime and what came in) and a Test said
        await act.locator('.cd-table .vl-box').waitFor();
        assert.equal(await sideways(page), 0, `${name}: no sideways scroll with Activity open`);
        let bad = await pixelIn(page, '#si-conn');
        assert.deepEqual(bad, [], `${name}: pixel problems on its page:\n${bad.join('\n')}`);
        if (name === 'computer') {
          // Save asks the password, sends only what changed, and "Nothing changed." when nothing did
          await edit.locator('button[type="submit"]').click();
          assert.match(await edit.innerText(), /Nothing changed\./);
          let sent = null;
          await page.route((u) => u.pathname === '/api/v1/integrations/wall-connectors/wc1', async (route) => {
            if (route.request().method() === 'PATCH') sent = route.request().postDataJSON();
            await route.continue();
          });
          await edit.locator('input[name="name"]').fill('Garage two');
          await edit.locator('button[type="submit"]').click();
          await page.locator('dialog input[type="password"]').fill(PW);
          await page.locator('dialog button[type="submit"]').click();
          await page.locator('dialog[open]').waitFor({ state: 'detached', timeout: 15000 });
          assert.equal(sent.name, 'Garage two');
          assert.equal(sent.confirm_password, PW);
          assert.equal(typeof sent.version, 'number');
          assert.equal(sent.host, undefined, 'only what changed is sent');
        }
        await page.close();
        // a connector without a place says so; a Gen 2 says why
        page = await at('conn=wall_connector:wc3');
        assert.match(await page.locator('#si-conn .cd-status').innerText(), /none: its sessions are matched by time and power only/, `${name}: a connector without a place says so`);
        assert.match(await page.locator('#si-conn').evaluate((e) => e.textContent), /Gen 2 Wall Connector has no API/, `${name}: the Gen 2 connector says why`);
        await page.close();
        // adding one: the place's hint, and the Test button: a Gen 2, then a Gen 3, then a bad address
        page = await at('add=wall_connector');
        const add = page.locator('#si-conn .wc-add');
        await add.waitFor();
        assert.match(await add.innerText(), PLACE_HINT, `${name}: the add form's place hint`);
        assert.equal(await add.locator('select[name="place"] option[value=""]').innerText(), 'No place');
        const host = add.locator('input[name="host"]');
        await host.fill('192.0.2.99');
        await add.locator('button:has-text("Test")').click();
        await add.locator('.wc-test-gen2').waitFor();
        assert.match(await add.locator('.wc-test-gen2').innerText(), /no Wall Connector API.*Gen 2/s);
        await host.fill('192.0.2.77');
        await add.locator('button:has-text("Test")').click();
        await add.locator('.wc-test-line.ok').waitFor();
        const ok = await add.locator('.wc-test-line.ok').innerText();
        assert.match(ok, /24\.12\.3/);
        assert.match(ok, /1529455-02-D/);
        assert.match(ok, /WC-TEST-\d+/);
        // a bad address is said under its field and nothing is sent
        await host.fill('http://192.0.2.77');
        await add.locator('button:has-text("Test")').click();
        assert.match(await add.locator('.form-error:not([hidden])').first().innerText(), /without http/);
        await host.fill('');
        assert.equal(await sideways(page), 0, `${name}: no sideways scroll`);
        bad = await pixelIn(page, '#si-conn');
        assert.deepEqual(bad, [], `${name}: pixel problems in the add page:\n${bad.join('\n')}`);
        await page.close();
        // Pause asks the password again and sends it
        if (name === 'computer') {
          page = await at('conn=wall_connector:wc2');
          let sent = null;
          await page.route((u) => u.pathname === '/api/v1/integrations/wall-connectors/wc2', async (route) => {
            if (route.request().method() === 'PATCH') sent = route.request().postDataJSON();
            await route.continue();
          });
          await page.locator('#si-conn .cd-actions button:has-text("Pause")').click();
          await page.locator('dialog input[type="password"]').fill(PW);
          await page.locator('dialog button[type="submit"]').click();
          await page.locator('#si-conn .cd-actions button:has-text("Resume")').waitFor({ timeout: 15000 });
          assert.equal(sent.paused, true);
          assert.equal(sent.confirm_password, PW);
          assert.equal(typeof sent.version, 'number');
          assert.ok(await page.locator('#si-conn .cd-actions button.btn--danger:has-text("Remove")').count(), 'Remove is a danger button in the row of actions, beside Pause');
          assert.equal(await page.locator('#si-conn form button:has-text("Remove")').count(), 0, 'Remove is apart from the form');
          await page.close();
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
        assert.match(rt, /\d+%\s\/\s\d+%/, 'worked % over 24 h and 7 d');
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
        if (name === 'phone') await r.page.locator('.notice-fold-btn').click(); // (folded into one line there)
        await r.page.locator('.notice[data-code="wall_connector_handle_hot"]').waitFor();
        assert.equal(await r.page.locator('.notice[data-code="wall_connector_thermal_foldback"]').count(), 1);
        const fix = await r.page.locator('.notice[data-code="wall_connector_handle_hot"] a').getAttribute('href');
        assert.equal(fix, '/settings/integrations#wall-connector');
        await r.page.close();
        await context.close();
      }
    } finally { await browser.close(); await server.stop(); }
  });

  test(`${pack}: Reports: Wall Connector says why a figure is missing, has all time, two currencies, and charts that did not load`, { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    const PATHNAME = '/api/v1/wall-connector-report';
    try {
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const totals = async (f) => {
        const r = await open(context, server.origin, '/reports/wall-connector', 'wall-connector-report', { [PATHNAME]: f });
        const text = await r.page.locator('.wcr-totals').innerText();
        assert.deepEqual(r.errors, []);
        await r.page.close();
        return text;
      };
      const none = await totals((b) => {
        Object.assign(b.totals, { cost: null, currency: null, cost_by_currency: [], efficiency: null });
        for (const c of b.cars) c.efficiency = null;
      });
      assert.match(none, /No price is known for these sessions/);
      assert.match(none, /The pack energy does not fit the wall energy/);
      assert.doesNotMatch(none, /No session in this period|Needs sessions matched/);
      const two = await totals((b) => Object.assign(b.totals, { cost: null, currency: null, cost_by_currency: [{ currency: 'CAD', amount: 3 }, { currency: 'USD', amount: 4.5 }] }));
      assert.match(two, /3\.00\s*CAD\s[\s\S]*4\.50\s*USD/);
      // all time asks without a start, by week, and has the sessions older than a month
      let r = await open(context, server.origin, '/reports/wall-connector?connector=wc2&preset=all', 'wall-connector-report');
      const asked = await r.page.evaluate((p) => performance.getEntriesByType('resource').map((e) => new URL(e.name)).filter((u) => u.pathname === p).map((u) => u.search), PATHNAME);
      assert.ok(asked.length && asked.every((s) => !/from_ms/.test(s) && /group=week/.test(s)), asked.join(' '));
      const shown = await r.page.evaluate(async (p) => (await (await fetch(`${p}?connector=wc2&group=week`)).json()).items.length, PATHNAME);
      assert.match(await r.page.locator('.wcr-totals').innerText(), new RegExp(`Sessions\\s*${shown}\\b`));
      assert.equal(await r.page.locator('.wcr-page .seg-btn[data-group="week"]').getAttribute('aria-pressed'), 'true');
      await r.page.close();
      // the chart's files do not come: the figures stay, the panel says so, and Try again draws it
      const page = await context.newPage();
      let blocked = true;
      await page.route((u) => /uPlot\.iife\.min\.js$/.test(u.pathname), (route) => (blocked ? route.abort() : route.continue()));
      await page.goto(`${server.origin}/reports/wall-connector`);
      const again = page.locator('.wcr-chart-panel button:has-text("Try again")');
      await again.waitFor({ timeout: 30000 });
      assert.match(await page.locator('.wcr-totals').innerText(), /kWh/);
      blocked = false;
      await again.click();
      await page.waitForFunction(() => document.querySelector('.wcr-chart-panel canvas'), null, { timeout: 15000 });
      await page.close();
      await context.close();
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
        // (a chart is drawn as it comes near the screen)
        await page.locator('.wcr-chart--temp').scrollIntoViewIfNeeded();
        await page.waitForFunction(() => document.querySelectorAll('.wcr-chart canvas').length === 3, null, { timeout: 15000 });
        assert.match(text, /Hottest per day \(°[CF]\)/i, `${name}: the hottest of each day, with its unit`);
        // pointing at a day says both, in the person's unit
        await page.waitForTimeout(300);
        const tempRead = page.locator('.wcr-chart--temp + .wcr-readout');
        const over = await page.locator('.wcr-chart--temp .u-over').boundingBox();
        const says = [];
        for (let k = 1; k < 30; k++) {
          await page.mouse.move(over.x + over.width * k / 30, over.y + over.height / 2);
          says.push(await tempRead.innerText());
        }
        assert.ok(says.some((x) => /Handle\s*\d+(\.\d)?\s*°[CF]\s*Electronics\s*\d+(\.\d)?\s*°[CF]/.test(x)), `${name}: ${says.join(' | ')}`);
        assert.ok(says.some((x) => /no session/.test(x)), `${name}: a day without a session: ${says.join(' | ')}`);
        await page.mouse.move(1, 1);
        await page.evaluate(() => scrollTo(0, 0));
        assert.match(await page.locator('.wcr-page .tbl-panel').last().innerText(), /Hottest handle\s*[\s\S]*Hottest electronics/i, `${name}: both columns`);
        // the temperatures now, in each connector's panel; a Gen 2 has none to read, and the page says why in place of dashes
        const tempsOf = (id) => page.locator(`.wcr-conn[data-connector="${id}"] .wcr-temps`);
        assert.match(await tempsOf('wc2').innerText(), /Temperatures\s*now\s*Handle\s*\d[\d.]*\s*°[CF]\s*Electronics\s*\d[\d.]*\s*°[CF]\s*Processor\s*\d[\d.]*\s*°[CF]/i, name);
        assert.equal(await tempsOf('wc3').count(), 0, `${name}: no dashes for what a Gen 2 cannot say`);
        const gen2 = await page.locator('.wcr-conn[data-connector="wc3"]').innerText();
        assert.match(gen2, /A Gen 2 Wall Connector has no API, so its temperatures and counters cannot be read\./, name);
        assert.doesNotMatch(gen2, /°[CF]|not read yet/, `${name}: ${gen2}`);
        assert.deepEqual(await page.locator('.wcr-conn').evaluateAll((l) => l.map((e) => [e.dataset.connector, /last read/.test(e.innerText)]).sort()),
          [['wc1', true], ['wc2', true], ['wc3', false]], `${name}: one that never answered has no last read`);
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
        // they follow the connector while the page is open, and say their age once they are old
        {
          const l = await context.newPage();
          let c = 31, age = 0;
          await l.route((u) => u.pathname === '/api/v1/wall-connector-report/live', async (route) => {
            // (asked whole: the page's later reads are answered 304, without a body, while nothing changed)
            const res = await route.fetch({ headers: { ...route.request().headers(), 'if-none-match': '' } });
            const body = await res.json();
            const x = body.connectors.find((y) => y.id === 'wc2');
            x.temps = { ...x.temps, at_ms: x.temps.at_ms - age, handle_c: c, pcba_c: null };
            await route.fulfill({ response: res, json: body });
          });
          await l.goto(server.origin + '/reports/wall-connector');
          const box = l.locator('.wcr-conn[data-connector="wc2"] .wcr-temps');
          const says2 = (re) => l.waitForFunction((src) => new RegExp(src, 'i').test(document.querySelector('.wcr-conn[data-connector="wc2"] .wcr-temps')?.innerText || ''), re, { timeout: 20000 });
          await says2('now\\s*Handle\\s*(31|88|87\\.8)(\\.0)?\\s*°[CF]\\s*Electronics\\s*—');
          age = 60_000; // ("last read" says a minute too: never "now" beside it)
          await says2('as read 1\\s+min ago\\s*Handle');
          const high = (await box.boundingBox()).height;
          c = 35; age = 12 * 60_000;
          await says2('as read 12\\s+min ago\\s*Handle\\s*(35|95)(\\.0)?\\s*°[CF]');
          assert.equal((await box.boundingBox()).height, high, `${name}: an age moves nothing`);
          await l.close();
        }
        // one with an API that was never read: a dash for each, also when that changes while the page is open
        {
          const l = await context.newPage();
          let state = 'unreachable';
          await l.route((u) => u.pathname === '/api/v1/wall-connector-report/live', async (route) => {
            const res = await route.fetch({ headers: { ...route.request().headers(), 'if-none-match': '' } });
            const body = await res.json();
            body.connectors.find((y) => y.id === 'wc3').state = state;
            await route.fulfill({ response: res, json: body });
          });
          await l.goto(server.origin + '/reports/wall-connector');
          const box = l.locator('.wcr-conn[data-connector="wc3"]');
          await box.locator('.wcr-temps').waitFor({ timeout: 20000 });
          assert.match(await box.locator('.wcr-temps').innerText(), /not read yet\s*Handle\s*—\s*Electronics\s*—\s*Processor\s*—/i, name);
          assert.doesNotMatch(await box.innerText(), /Gen 2/, name);
          state = 'no_api';
          await box.locator('.wcr-temps').waitFor({ state: 'detached', timeout: 20000 });
          assert.match(await box.innerText(), /A Gen 2 Wall Connector has no API/, name);
          await l.close();
        }
        // a connector, then a week per bar
        await page.locator('select[aria-label="Which Wall Connector"]').selectOption('wc2');
        await page.waitForFunction(() => /wc2/.test(location.search) && document.querySelectorAll('.wcr-conn').length === 1, null, { timeout: 15000 });
        await page.locator('.seg-btn:has-text("Week")').click();
        await page.waitForFunction(() => /energy per week/i.test(document.body.innerText), null, { timeout: 15000 });
        assert.match(await root.innerText(), /hottest per week/i, name);
        await page.waitForFunction(() => document.querySelectorAll('.wcr-conn').length === 1 && document.querySelector('.wcr-conn .wcr-temps'), null, { timeout: 15000 });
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
        const s = await open(context, server.origin, '/settings/integrations?conn=wall_connector:wc1', 'settings-integrations');
        await s.page.locator('#si-conn .cd-actions a:has-text("Open report")').waitFor();
        assert.match(await s.page.locator('#si-conn .cd-actions a:has-text("Open report")').getAttribute('href'), /\/reports\/wall-connector/);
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
