// The Overview's "Doors and modes" card, its Temperatures and Tyres cards and their neighbours in Chromium on the dev
// API server: every field shows a real value or is left out, never a bare dash. A value the car does not send now
// (asleep) is its last known with its age; one the car has never sent is left out (a drive unit, its magnet or
// inverter, the coolant, the charge port's pins, a tyre's temperature); "Sentry event (guess)" shows only while Sentry
// is on; a Model Y's trunk is its liftgate (one row, "Liftgate"), a Model 3's is "Trunk". The Temperatures card has the
// outside, cabin and battery on their scales and, under them, the drive units (stator, magnet, inverter and their
// power while driving), the coolant at the drive unit's inlet and the charge port's pins; the Tyres card names each
// tyre by its wheel once the sensors are mapped (else "Sensor 1" to "Sensor 4") with its temperature where sent. The
// old Vehicle card is "Car status".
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
// a dash) in the live cards
function cards() {
  const norm = (t) => t.replace(/\s+/g, ' ').trim();
  const panelOf = (title) => [...document.querySelectorAll('.panel')].find((p) => p.querySelector('.panel-title')?.textContent.trim().toLowerCase() === title.toLowerCase());
  const flags = {};
  const doors = panelOf('Doors and modes');
  for (const f of doors ? doors.querySelectorAll('.flag') : []) flags[f.querySelector('dt').textContent.trim()] = norm(f.querySelector('dd').textContent);
  const dashes = [];
  for (const t of ['Doors and modes', 'Temperatures', 'Tyres', 'Car status', 'Locks, windows and software', 'Charging now']) {
    const p = panelOf(t);
    if (!p) continue;
    for (const el of p.querySelectorAll('*')) {
      if (el.children.length || !/^[—–-]$/.test(el.textContent.trim())) continue;
      // a Temperatures or Tyres reading the car does not send is a dash with its reason ("— No reading"), as these
      // cards always showed it: not a bare dash
      const why = norm(el.parentElement.textContent).replace(/^[—–-]\s*/, '');
      if ((t === 'Temperatures' || t === 'Tyres') && /^(No reading|Not sent by this car)$/.test(why)) continue;
      dashes.push(`${t}: ${el.parentElement.textContent.trim().slice(0, 60)}`);
    }
  }
  // the Temperatures card: each scale row's label → its reading, and each row under them (drive units, coolant, pins)
  const tp = panelOf('Temperatures');
  const temps = {};
  for (const row of tp ? tp.querySelectorAll('.temp-row') : []) temps[norm(row.querySelector('.temp-label').textContent)] = norm(row.querySelector('.temp-val').textContent);
  const parts = {};
  // (as read on screen: without the unseen copies that keep a value's width)
  const seen = (el) => { const c = el.cloneNode(true); for (const x of c.querySelectorAll('.steady-size')) x.remove(); return norm(c.textContent); };
  for (const row of tp ? tp.querySelectorAll('.temp-parts .kv-row') : []) parts[norm(row.querySelector('dt').textContent)] = seen(row.querySelector('dd'));
  // the Tyres card: each tyre's name → its pressure, temperature and note, and the wheels marked low on the drawing
  const yp = panelOf('Tyres');
  const tyres = {};
  for (const t of yp ? yp.querySelectorAll('.tire') : []) {
    tyres[norm(t.querySelector('.tire-pos').textContent)] = {
      kpa: norm(t.querySelector('.tire-val').textContent), c: t.querySelector('.tire-temp:not(.tire-batt)') ? norm(t.querySelector('.tire-temp:not(.tire-batt)').textContent) : null,
      v: t.querySelector('.tire-batt') ? norm(t.querySelector('.tire-batt').textContent) : null,
      note: t.querySelector('.tire-note') ? norm(t.querySelector('.tire-note').textContent) : null,
    };
  }
  // Car status (the old Vehicle card): label → value
  const cs = panelOf('Car status');
  const vehicle = {};
  for (const dt of cs ? cs.querySelectorAll('dt') : []) vehicle[dt.textContent.trim()] = norm(dt.nextElementSibling?.textContent ?? '');
  return {
    flags, temps, parts, tyres, vehicle, dashes, setpoints: norm(tp?.querySelector('.setpoints')?.textContent ?? ''), found: !!doors, tempsCard: !!tp, tyresCard: !!yp, vehicleView: !!document.querySelector('.veh, .veh-car'),
    battNote: yp?.querySelector('.tire-batt-note') ? norm(yp.querySelector('.tire-batt-note').textContent) : null,
    lowWheels: yp ? yp.querySelectorAll('.car-top .wheel.is-low').length : 0, wide: document.documentElement.scrollWidth > window.innerWidth,
  };
}

async function overview(browser, origin, car, viewport = { width: 1440, height: 900 }, units = null, shot = null) {
  const context = await browser.newContext({ viewport });
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  if (units) {
    const v = (await (await page.request.get(`${origin}/api/v1/me/preferences`)).json()).version;
    const set = await page.request.fetch(`${origin}/api/v1/me/preferences`, { method: 'PATCH', headers: { 'X-Sentry-Mate': '1' }, data: { version: v, units } });
    assert.ok(set.ok(), await set.text());
  }
  await page.goto(`${origin}/cars/${car}`);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 });
  await page.waitForFunction(() => document.querySelector('.flag-grid'), null, { timeout: 20000 });
  const r = await page.evaluate(cards);
  if (shot) await page.screenshot({ path: shot });
  await context.close();
  assert.deepEqual(errors, [], `${car}: page errors`);
  assert.ok(r.found, `${car}: the Doors and modes card`);
  assert.ok(r.tempsCard && r.tyresCard, `${car}: the Temperatures and Tyres cards`);
  assert.equal(r.vehicleView, false, `${car}: no Vehicle view`);
  return r;
}

const skip = !playwright && 'Playwright is not installed';
const WHEELS = ['Front left', 'Front right', 'Rear left', 'Rear right'];
const SENSORS = ['Sensor 1', 'Sensor 2', 'Sensor 3', 'Sensor 4'];
const PIECE = /^\d+ °C · magnet \d+ °C · inverter \d+ °C$/;

test('awake: the Temperatures and Tyres cards are back in place of the Vehicle view; a Model Y has one Liftgate row, a Model 3 one Trunk row, and no card shows a bare dash', { skip, timeout: 180000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer([]);
  try {
    const y = await overview(browser, server.origin, 'c1');
    assert.ok('Liftgate' in y.flags && !('Trunk' in y.flags), `Model Y: ${JSON.stringify(Object.keys(y.flags))}`);
    assert.deepEqual(y.dashes, []);
    // the battery's coolant inlet is not on the Overview (the Stream Deck and MQTT still have it)
    assert.deepEqual(Object.keys(y.temps), ['Outside', 'Cabin', 'Battery'], JSON.stringify(y.temps));
    // driving: each drive unit with its stator, magnet and inverter and its power; the coolant; no pins (the port is closed)
    assert.deepEqual(Object.keys(y.parts), ['Front motor', 'Rear motor', 'Coolant'], JSON.stringify(y.parts));
    for (const k of ['Front motor', 'Rear motor']) assert.match(y.parts[k], /^\d+ °C · magnet \d+ °C · inverter \d+ °C · [−-]?[\d.]+ kW$/, `${k}: ${y.parts[k]}`);
    assert.match(y.parts.Coolant, /^\d+\.\d °C$/);
    // the tyres on their wheels, each with its temperature
    assert.deepEqual(Object.keys(y.tyres), WHEELS, JSON.stringify(y.tyres));
    for (const k of WHEELS) assert.match(y.tyres[k].c || '', /^\d+ °C$/, `${k}: ${JSON.stringify(y.tyres[k])}`);
    // and its sensor's own battery, just read: the line says what it is and no age
    assert.deepEqual(WHEELS.map((k) => y.tyres[k].v), ['2.98 V', '2.96 V', '3.01 V', '2.93 V'].map((v) => `Sensor battery ${v}`), JSON.stringify(y.tyres));
    assert.equal(y.battNote, 'Each tyre sensor’s own battery, about 3 V when good.');
    // Car status keeps the speed, the power and the 12 V battery; the drive units are on the Temperatures card
    assert.match(y.vehicle.Speed || '', / · set 105 km\/h · limit 100 km\/h$/, JSON.stringify(y.vehicle));
    assert.ok(!('Drive units' in y.vehicle), JSON.stringify(y.vehicle));
    assert.match(y.vehicle['12 V battery'] || '', / V · charging$/);
    // a Model 3 on a phone (c2: its tyre sensors are not mapped, it charges)
    const three = await overview(browser, server.origin, 'c2', { width: 390, height: 844 });
    assert.ok('Trunk' in three.flags && !('Liftgate' in three.flags), `Model 3: ${JSON.stringify(Object.keys(three.flags))}`);
    assert.deepEqual(three.dashes, []);
    assert.deepEqual(Object.keys(three.tyres), SENSORS, 'named by the car\'s slots while which wheel each sensor is is not known');
    assert.equal(three.lowWheels, 0, 'no wheel of the drawing marked');
    for (const k of SENSORS) assert.match(three.tyres[k].c || '', /^\d+ °C$/, `${k}: ${JSON.stringify(three.tyres[k])}`);
    // (the batteries are by wheel: none beside a pressure whose wheel is not known)
    assert.deepEqual(SENSORS.map((k) => three.tyres[k].v), [null, null, null, null]);
    assert.equal(three.battNote, null);
    // it charges: the pins of the charge port, in pin order
    assert.match(three.parts['Charge port pins'] || '', /^[−-]?\d+ \/ [−-]?\d+ \/ [−-]?\d+ °C$/, JSON.stringify(three.parts));
    assert.equal(three.wide, false, 'nothing wider than the window');
    // Sentry is off on both now: no guess shown
    for (const r of [y, three]) if (r.flags.Sentry === 'Off') assert.ok(!('Sentry event (guess)' in r.flags), JSON.stringify(r.flags));
  } finally { await server.stop(); await browser.close(); }
});

test('a legacy Model S/X: its one rear motor, and no front motor or charge port pins', { skip, timeout: 180000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer([]);
  try {
    const r = await overview(browser, server.origin, 'c3');
    assert.ok('Rear motor' in r.parts, JSON.stringify(r.parts));
    assert.doesNotMatch(r.parts['Rear motor'], /magnet|inverter/, 'no magnet or inverter it never sent');
    for (const k of ['Front motor', 'Charge port pins']) assert.ok(!(k in r.parts), `${k}: ${JSON.stringify(r.parts)}`);
    // what this car does not send says so beside its dash, as the cards always did: its cabin, its tyres
    assert.equal(r.temps.Cabin, '— Not sent by this car', JSON.stringify(r.temps));
    for (const k of WHEELS) assert.equal(r.tyres[k]?.kpa, '— No reading', `${k}: ${JSON.stringify(r.tyres)}`);
    assert.deepEqual(r.dashes, []);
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
    assert.equal(r.flags['Keep accessory power'], 'Off');
    // the setting is off, but the car is powered (Sentry): its power state says so
    assert.equal(r.flags['Power state'], 'Conditioning');
    assert.equal(r.flags.Liftgate, 'Closed');
    assert.equal(r.flags.Cable, 'Plugged in');
    // parked: no set speed or limit (the Now still has the last drive's, as the server keeps them) and the 12 V
    // battery held full by the car: its own current is next to none, and the DC-DC converter gives 9.5 A while the car is awake
    assert.ok(!/set|limit/.test(r.vehicle.Speed || ''), JSON.stringify(r.vehicle));
    assert.match(r.vehicle['12 V battery'], / V · kept charged by the car$/);
    // the drive units, all three temperatures of each, current and without their power; the coolant
    assert.equal(r.parts['Rear motor'], '22 °C · magnet 21 °C · inverter 20 °C');
    assert.equal(r.parts['Front motor'], '20 °C · magnet 19 °C · inverter 18 °C');
    assert.match(r.parts.Coolant, /^(19|20)\.\d °C$/);
    assert.ok(!('Charge port pins' in r.parts), 'the port is closed: no pin temperatures');
    // the tyres' temperatures and the set point (the coolant at the battery's inlet is not on the Overview)
    assert.equal(r.tyres['Front left'].c, '12 °C');
    assert.equal(r.tyres['Rear right'].c, '13 °C');
    // the sensors' batteries stay at the last drive's readings, and one line says when that was
    assert.deepEqual(WHEELS.map((k) => r.tyres[k].v), ['2.98 V', '2.96 V', '3.01 V', '2.93 V'].map((v) => `Sensor battery ${v}`));
    assert.match(r.battNote || '', / Read (4 h \d+ min|5 h( \d+ min)?) ago: the sensors send it while driving\.$/, r.battNote);
    assert.ok(!('Battery inlet' in r.temps), JSON.stringify(r.temps));
    assert.match(r.setpoints, /^Climate set to 21\.0 °C (left|right)/, r.setpoints);
    assert.deepEqual(r.dashes, []);
  } finally { await server.stop(); await browser.close(); }
});

test('asleep: the flags and readings are the last ones sent, each with its age, and no Sentry guess while Sentry is off', { skip, timeout: 180000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer(['--now-scene', 'asleep']);
  try {
    const r = await overview(browser, server.origin, 'c1');
    const age = /^(On|Off|Closed|No) · 2 h( \d+ min)? ago$/;
    assert.match(r.flags['Power state'] || '', /^Conditioning · 2 h( \d+ min)? ago$/, JSON.stringify(r.flags));
    for (const k of ['Parking brake', 'Centre display', 'Keep accessory power', 'Sentry', 'Liftgate', 'Front left door']) assert.match(r.flags[k] || '', age, `${k}: ${JSON.stringify(r.flags)}`);
    assert.match(r.flags['Parking brake'], /^On ·/);
    assert.match(r.flags.Sentry, /^Off ·/);
    // what the car's other inputs read stays as it was when it fell asleep: two hours old
    for (const k of ['Cabin', 'Battery']) assert.match(r.temps[k] || '', /2 h( \d+ min)? ago/, `${k}: ${JSON.stringify(r.temps)}`);
    // the tyres' pressures are as old; their temperatures are CAN only (0x219), two hours behind the car's newest CAN data, so none
    for (const k of ['Front left', 'Rear right']) {
      assert.match(r.tyres[k]?.kpa || '', /^[\d.]+ (bar|psi|kPa) · 2 h( \d+ min)? ago$/, `${k}: ${JSON.stringify(r.tyres)}`);
      assert.equal(r.tyres[k].c, null, k);
    }
    // the CAN-only readings were sent two hours before the car's newest CAN data: none, as on the server
    for (const k of ['Rear motor', 'Front motor', 'Coolant', 'Charge port pins']) assert.ok(!(k in r.parts), `${k}: ${JSON.stringify(r.parts)}`);
    assert.ok(!('Battery inlet' in r.temps), JSON.stringify(r.temps));
    assert.ok(!('Drive units' in r.vehicle), JSON.stringify(r.vehicle));
    assert.ok(!('Sentry event (guess)' in r.flags), JSON.stringify(r.flags));
    assert.deepEqual(r.dashes, []);
  } finally { await server.stop(); await browser.close(); }
});

test('never seen: the display, keep accessory power, the power state, parking brake and the inverter and tyre temperatures are left out, never a dash', { skip, timeout: 180000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer(['--now-scene', 'never-seen']);
  try {
    for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
      const r = await overview(browser, server.origin, 'c1', viewport);
      for (const k of ['Centre display', 'Keep accessory power', 'Power state', 'Parking brake']) assert.ok(!(k in r.flags), `${k}: ${JSON.stringify(r.flags)}`);
      assert.ok(!('Battery inlet' in r.temps) && 'Battery' in r.temps && 'Cabin' in r.temps, JSON.stringify(r.temps));
      // the rear motor with its stator and magnet, no inverter (never sent); no pins
      assert.match(r.parts['Rear motor'] || '', /^\d+ °C · magnet \d+ °C$/, JSON.stringify(r.parts));
      assert.doesNotMatch(r.parts['Rear motor'], PIECE);
      assert.ok(!('Charge port pins' in r.parts), JSON.stringify(r.parts));
      // a tyre with only its pressure
      assert.match(r.tyres['Front left']?.kpa || '', /^[\d.]+ (bar|psi|kPa)$/, JSON.stringify(r.tyres));
      assert.equal(r.tyres['Front left'].c, null);
      assert.equal(r.flags['Sentry event (guess)'], 'None');
      assert.equal(r.wide, false);
      assert.deepEqual(r.dashes, []);
    }
  } finally { await server.stop(); await browser.close(); }
});

test('the columns line up: both lists of Doors and modes share theirs, each name on one line, and the Wall Connector\'s figures sit under the charge\'s', { skip, timeout: 180000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer([]);
  try {
    for (const viewport of [{ width: 3840, height: 2000 }, { width: 2560, height: 1300 }, { width: 1920, height: 1000 }, { width: 1440, height: 900 }, { width: 1024, height: 900 }, { width: 390, height: 844 }]) {
      const at = `${viewport.width} px`;
      const context = await browser.newContext({ viewport });
      const page = await context.newPage();
      await page.goto(`${server.origin}/cars/c2`);
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'car' && document.querySelector('.flag-grid--modes') && document.querySelector('.wc-live-grid'), null, { timeout: 30000 });
      const r = await page.evaluate(() => {
        const cols = (el) => getComputedStyle(el).gridTemplateColumns;
        const doors = [...document.querySelectorAll('.flag-grid')];
        const charge = [...document.querySelectorAll('.charge-grid')];
        const lines = (el) => { const g = document.createRange(); g.selectNodeContents(el); return new Set([...g.getClientRects()].map((x) => Math.round(x.top))).size; };
        return {
          doors: doors.map(cols), charge: charge.map(cols),
          lefts: doors.map((d) => [...new Set([...d.children].map((c) => Math.round(c.getBoundingClientRect().left)))]),
          wrapped: [...document.querySelectorAll('.flag-grid dt')].filter((dt) => lines(dt) > 1).map((dt) => dt.textContent),
          over: [...document.querySelectorAll('.flag')].filter((f) => f.scrollWidth > f.clientWidth + 1).map((f) => f.textContent),
          wide: document.documentElement.scrollWidth > window.innerWidth,
        };
      });
      assert.equal(r.doors.length, 2, at);
      assert.equal(r.doors[0], r.doors[1], `${at}: the two door lists`);
      assert.deepEqual(r.lefts[0], r.lefts[1], `${at}: where the names begin`);
      assert.equal(r.charge.length, 2, at);
      assert.equal(r.charge[0], r.charge[1], `${at}: the charge and its Wall Connector`);
      assert.deepEqual(r.wrapped, [], `${at}: names on more than one line`);
      assert.deepEqual(r.over, [], `${at}: rows wider than their column`);
      assert.equal(r.wide, false, `${at}: nothing wider than the window`);
      if (process.env.SHOT_DIR) await page.locator('.now-row--3').screenshot({ path: path.join(process.env.SHOT_DIR, `align-${viewport.width}.png`) });
      await context.close();
    }
  } finally { await server.stop(); await browser.close(); }
});

test('the Wall Connector\'s figures follow the charge on a page left open: read again by themselves, gone once too old or unplugged', { skip, timeout: 180000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer([]);
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    // the connector as the page opens: plugged in, nothing drawn yet
    let wall = { current_a: 0, power_kw: 0, contactor_closed: false };
    let reads = 0;
    await page.route(/\/api\/v1\/cars\/c2\/now(\?|$)/, async (route) => {
      const { 'if-none-match': _, ...headers } = route.request().headers();   // (whole each time, never a 304)
      const res = await route.fetch({ headers });
      const body = await res.json();
      const held = body.data ?? body;
      reads += 1;
      assert.ok(held.wall_connector, 'the mock car charges at a connector');
      held.wall_connector = wall && { ...held.wall_connector, ...wall, at_ms: held.wall_connector.at_ms - (wall.old_ms || 0) };
      const { etag: __, ...out } = res.headers();
      await route.fulfill({ status: 200, headers: out, json: body });
    });
    await page.goto(`${server.origin}/cars/c2`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'car' && document.querySelector('.wc-live-grid'), null, { timeout: 30000 });
    const shows = (re) => page.waitForFunction((src) => new RegExp(src).test((document.querySelector('.wc-live-grid')?.innerText || '').replace(/\s+/g, ' ')), re.source, { timeout: 15000 });
    await shows(/Amps at the wall 0\.0 A/);
    // the charge begins: the amps and power follow with no reload
    wall = { current_a: 48, power_kw: 11.6, contactor_closed: true };
    await shows(/Amps at the wall 48 A.*Power from the wall (11\.6|12) kW/);
    const before = reads;
    await page.waitForTimeout(11_000);
    assert.ok(reads - before >= 1 && reads - before <= 4, `about one read each 5 s: ${reads - before} in 11 s`);
    // a reading minutes old is not shown as now
    wall = { current_a: 48, power_kw: 11.6, contactor_closed: true, old_ms: 10 * 60_000 };
    await page.waitForFunction(() => !document.querySelector('.wc-live'), null, { timeout: 15000 });
    await page.close();

    // plugged in while the page is open, the connector's answer coming some seconds later: shown well within a minute
    const p2 = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    let plugged = false, since = 0;
    await p2.route(/\/api\/v1\/cars\/c2\/now(\?|$)/, async (route) => {
      const { 'if-none-match': _, ...headers } = route.request().headers();
      const res = await route.fetch({ headers });
      const body = await res.json();
      const held = body.data ?? body;
      if (!plugged) { held.state = 'parked'; held.charge.plugged.value = false; }
      if (!plugged || Date.now() - since < 8000) held.wall_connector = null;
      const { etag: __, ...out } = res.headers();
      await route.fulfill({ status: 200, headers: out, json: body });
    });
    // (the stream is down, so the page's Now comes from the reads alone; it opens once the car is plugged in)
    let stream = false;
    await p2.route(/\/api\/v1\/events/, (route) => (stream ? route.continue() : route.abort()));
    await p2.goto(`${server.origin}/cars/c2`);
    await p2.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 });
    await p2.waitForTimeout(2500);
    assert.equal(await p2.locator('.wc-live').count(), 0, 'not plugged in: no block');
    plugged = true; stream = true; since = Date.now();
    await p2.waitForFunction(() => document.querySelector('.wc-live'), null, { timeout: 50_000 });
  } finally { await server.stop(); await browser.close(); }
});

test('in °F and psi the coolant and each tyre\'s pressure have a decimal, as the other temperatures', { skip, timeout: 120000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer([]);
  try {
    for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
      const r = await overview(browser, server.origin, 'c1', viewport, { temperature: 'f', pressure: 'psi' }, process.env.SHOTS ? path.join(process.env.SHOTS, `psi-${viewport.width}.png`) : null);
      assert.match(r.parts.Coolant, /^\d+\.\d °F$/);
      for (const k of WHEELS) assert.match(r.tyres[k].kpa, /^\d+\.\d psi$/, JSON.stringify(r.tyres));
      assert.equal(r.wide, false);
    }
  } finally { await server.stop(); await browser.close(); }
});
