// The Overview's "Doors and modes" card and its neighbours in Chromium on the dev API server: every field shows a real
// value or is left out, never a bare dash. A value the car does not send now (asleep) is its last known with its age;
// one the car has never sent is left out (the Temperatures card's battery coolant inlet too); "Sentry event (guess)" shows only while Sentry is on; a Model Y's trunk is its liftgate (one row, "Liftgate"), a Model 3's is "Trunk".
// Run: node --test ui/tools/overview_flags.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

function devServer(extra) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'),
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

// the cards as the page shows them: each one's label → value text, and any bare dash (an element whose whole text is
// a dash) in the four live cards
function cards() {
  const panelOf = (title) => [...document.querySelectorAll('.panel')].find((p) => p.querySelector('.panel-title')?.textContent.trim().toLowerCase() === title.toLowerCase());
  const flags = {};
  const doors = panelOf('Doors and modes');
  for (const f of doors ? doors.querySelectorAll('.flag') : []) flags[f.querySelector('dt').textContent.trim()] = f.querySelector('dd').textContent.replace(/\s+/g, ' ').trim();
  const dashes = [];
  for (const t of ['Doors and modes', 'Vehicle', 'Locks, windows and software', 'Charging now']) {
    const p = panelOf(t);
    if (!p) continue;
    for (const el of p.querySelectorAll('*')) if (!el.children.length && /^[—–-]$/.test(el.textContent.trim())) dashes.push(`${t}: ${el.parentElement.textContent.trim().slice(0, 60)}`);
  }
  // the Temperatures card: each row's label → its reading
  const temps = {};
  const tp = panelOf('Temperatures');
  for (const row of tp ? tp.querySelectorAll('.temp-row') : []) temps[row.querySelector('.temp-label').textContent.trim()] = row.querySelector('.temp-val').textContent.replace(/\s+/g, ' ').trim();
  const vp = panelOf('Vehicle');
  const vehicle = {};
  for (const dt of vp ? vp.querySelectorAll('dt') : []) vehicle[dt.textContent.trim()] = dt.nextElementSibling?.textContent.replace(/\s+/g, ' ').trim();
  return { flags, temps, vehicle, dashes, found: !!doors };
}

async function overview(browser, origin, car, viewport = { width: 1440, height: 900 }) {
  const context = await browser.newContext({ viewport });
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.goto(`${origin}/cars/${car}`);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 });
  await page.waitForFunction(() => document.querySelector('.flag-grid'), null, { timeout: 20000 });
  const r = await page.evaluate(cards);
  await context.close();
  assert.deepEqual(errors, [], `${car}: page errors`);
  assert.ok(r.found, `${car}: the Doors and modes card`);
  return r;
}

const skip = !playwright && 'Playwright is not installed';

test('awake: a Model Y has one Liftgate row, a Model 3 one Trunk row, and no card shows a bare dash', { skip, timeout: 180000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer([]);
  try {
    const y = await overview(browser, server.origin, 'c1');
    assert.ok('Liftgate' in y.flags && !('Trunk' in y.flags), `Model Y: ${JSON.stringify(Object.keys(y.flags))}`);
    assert.deepEqual(y.dashes, []);
    // the battery's coolant inlet under the battery's own temperature, in the viewer's units
    assert.deepEqual(Object.keys(y.temps), ['Outside', 'Cabin', 'Battery', 'Battery inlet'], JSON.stringify(y.temps));
    assert.match(y.temps['Battery inlet'], /^-?\d+(\.\d)? °C$/);
    // driving: the set speed and the limit beside the speed; the drive units with their power; the 12 V battery's state
    assert.match(y.vehicle.Speed || '', / · set 105 km\/h · limit 100 km\/h$/, JSON.stringify(y.vehicle));
    assert.match(y.vehicle['Drive units'] || '', /^Rear \d+ °C \([−-]?[\d.]+ kW\), front \d+ °C \([−-]?[\d.]+ kW\) · coolant \d+ °C$/, JSON.stringify(y.vehicle));
    assert.match(y.vehicle['12 V battery'] || '', / V · charging$/);
    const three = await overview(browser, server.origin, 'c2', { width: 390, height: 844 });
    assert.ok('Trunk' in three.flags && !('Liftgate' in three.flags), `Model 3: ${JSON.stringify(Object.keys(three.flags))}`);
    assert.deepEqual(three.dashes, []);
    // Sentry is off on both now: no guess shown
    for (const r of [y, three]) if (r.flags.Sentry === 'Off') assert.ok(!('Sentry event (guess)' in r.flags), JSON.stringify(r.flags));
  } finally { await server.stop(); await browser.close(); }
});

test('parked with Sentry on, only the vehicle bus awake: the vehicle-bus values are current, the guess says None', { skip, timeout: 180000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer(['--now-scene', 'parked-sentry']);
  try {
    const r = await overview(browser, server.origin, 'c1');
    assert.equal(r.flags.Sentry, 'On');
    assert.equal(r.flags['Sentry event (guess)'], 'None');
    // the parking brake, display and accessory power are vehicle-bus messages: current, so no age
    assert.equal(r.flags['Parking brake'], 'On');
    assert.equal(r.flags['Centre display'], 'Off');
    assert.equal(r.flags['Accessory power'], 'Off');
    assert.equal(r.flags.Liftgate, 'Closed');
    assert.equal(r.flags.Cable, 'Plugged in');
    assert.equal(r.temps['Battery inlet'], '18.5 °C');
    // parked: no set speed or limit (the Now still has the last drive's, as the server keeps them), the drive units
    // without their power, the 12 V battery resting
    assert.ok(!/set|limit/.test(r.vehicle.Speed || ''), JSON.stringify(r.vehicle));
    assert.equal(r.vehicle['Drive units'], 'Rear 22 °C, front 20 °C · coolant 20 °C');
    assert.match(r.vehicle['12 V battery'], / V · resting$/);
    assert.deepEqual(r.dashes, []);
  } finally { await server.stop(); await browser.close(); }
});

test('asleep: the flags are the last ones sent, each with its age, and no Sentry guess while Sentry is off', { skip, timeout: 180000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer(['--now-scene', 'asleep']);
  try {
    const r = await overview(browser, server.origin, 'c1');
    const age = /^(On|Off|Closed|No) · 2 h( \d+ min)? ago$/;
    for (const k of ['Parking brake', 'Centre display', 'Accessory power', 'Sentry', 'Liftgate', 'Front left door']) assert.match(r.flags[k] || '', age, `${k}: ${JSON.stringify(r.flags)}`);
    assert.match(r.flags['Parking brake'], /^On ·/);
    assert.match(r.flags.Sentry, /^Off ·/);
    assert.match(r.temps['Battery inlet'], /^18\.5 °C · 2 h( \d+ min)? ago$/);
    assert.match(r.vehicle['Drive units'], /^Rear 22 °C, front 20 °C · coolant 20 °C · 2 h( \d+ min)? ago$/, JSON.stringify(r.vehicle));
    assert.ok(!('Sentry event (guess)' in r.flags), JSON.stringify(r.flags));
    assert.deepEqual(r.dashes, []);
  } finally { await server.stop(); await browser.close(); }
});

test('never seen: the display, accessory power and parking brake are left out, never a dash', { skip, timeout: 180000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer(['--now-scene', 'never-seen']);
  try {
    for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
      const r = await overview(browser, server.origin, 'c1', viewport);
      for (const k of ['Centre display', 'Accessory power', 'Parking brake']) assert.ok(!(k in r.flags), `${k}: ${JSON.stringify(r.flags)}`);
      assert.ok(!('Battery inlet' in r.temps) && 'Battery' in r.temps, JSON.stringify(r.temps));
      assert.equal(r.flags['Sentry event (guess)'], 'None');
      assert.deepEqual(r.dashes, []);
    }
  } finally { await server.stop(); await browser.close(); }
});
