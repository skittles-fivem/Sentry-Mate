// The Overview's "Doors and modes" card, its Vehicle view and their neighbours in Chromium on the dev API server: every
// field shows a real value or is left out, never a bare dash. A value the car does not send now (asleep) is its last
// known with its age; one the car has never sent is left out (the Vehicle view's parts and list rows too); "Sentry
// event (guess)" shows only while Sentry is on; a Model Y's trunk is its liftgate (one row, "Liftgate"), a Model 3's is
// "Trunk". The Vehicle view draws the car with each part's reading beside it (`.veh-pin`), the same readings in a list
// (`.veh-row`), the pack's bricks as rects grouped by module in the layout the brick count picks (96, 106, 108, 110, 92;
// any other count: the floor alone) numbered as the car's choice in this browser says, and a note that the car sends no
// brake temperature; the old Vehicle card is "Car status".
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
  for (const f of doors ? doors.querySelectorAll('.flag') : []) flags[f.querySelector('dt').textContent.trim()] = f.querySelector('dd').textContent.replace(/\s+/g, ' ').trim();
  const dashes = [];
  for (const t of ['Doors and modes', 'Vehicle', 'Car status', 'Locks, windows and software', 'Charging now']) {
    const p = panelOf(t);
    if (!p) continue;
    for (const el of p.querySelectorAll('*')) if (!el.children.length && /^[—–-]$/.test(el.textContent.trim())) dashes.push(`${t}: ${el.parentElement.textContent.trim().slice(0, 60)}`);
  }
  // the Vehicle view: each part beside the drawing by its label, each row of its list, and the drawing itself
  const vp = panelOf('Vehicle');
  const pins = {};
  for (const p of vp ? vp.querySelectorAll('.veh-pin') : []) {
    pins[norm(p.querySelector('.veh-pin-name').textContent)] = {
      main: norm(p.querySelector('.veh-pin-main').textContent), detail: norm(p.querySelector('.veh-pin-detail')?.textContent ?? '') || null,
      band: p.dataset.band, old: p.classList.contains('is-old'), part: p.dataset.part,
    };
  }
  const rows = {};
  for (const r of vp ? vp.querySelectorAll('.veh-row') : []) rows[norm(r.querySelector('dt').textContent)] = norm(r.querySelector('dd').textContent);
  const box = (el) => { const b = el?.getBoundingClientRect(); return b ? { top: b.top, bottom: b.bottom, left: b.left, right: b.right } : null; };
  const drawing = {
    strips: vp ? vp.querySelectorAll('rect.veh-b').length : 0,
    // the modules as drawn (left to right, or front to rear): the module's number and its bricks from the front
    modules: [...(vp ? vp.querySelectorAll('.veh-module') : [])].map((g) => ({ number: Number(g.dataset.module), bricks: [...g.querySelectorAll('rect.veh-b')].map((r) => Number(/\d+/.exec(r.querySelector('title').textContent)[0])) })),
    layout: vp?.querySelector('.veh-pack')?.dataset.layout ?? null,
    cellPatterns: vp ? vp.querySelectorAll('pattern').length : 0,
    ringRects: vp ? vp.querySelectorAll('rect.veh-cells').length : 0,
    emptyBricks: vp ? vp.querySelectorAll('rect.veh-b.is-empty').length : 0,
    // the lowest and highest brick's outline: its own rect, drawn after every brick so none paints over it
    markedBricks: vp ? vp.querySelectorAll('rect.veh-b.is-min, rect.veh-b.is-max').length : 0,
    outlines: vp ? vp.querySelectorAll('rect.veh-out').length : 0,
    outlinesLast: vp ? [...vp.querySelectorAll('rect.veh-out')].every((o) => ![...vp.querySelectorAll('rect.veh-b')].some((b) => o.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING)) : false,
    packNote: norm(vp?.querySelector('.veh-packnote')?.textContent ?? ''),
    floor: !!vp?.querySelector('.veh-floor'),
    packStale: !!vp?.querySelector('.veh-pack.is-stale'),
    oldParts: vp ? vp.querySelectorAll('svg .veh-part.is-old').length : 0,
    svg: box(vp?.querySelector('svg.veh-car')), left: box(vp?.querySelector('.veh-pins--l .veh-pin')), right: box(vp?.querySelector('.veh-pins--r .veh-pin')),
    brake: norm(vp?.querySelector('.veh-brake')?.textContent ?? ''),
    wide: document.documentElement.scrollWidth > window.innerWidth,
    swatchTitles: [...(vp ? vp.querySelectorAll('.veh-pin .veh-sw') : [])].map((s) => s.getAttribute('title') === s.getAttribute('aria-label') && !!s.getAttribute('title')),
  };
  // Car status (the old Vehicle card): label → value
  const cs = panelOf('Car status');
  const vehicle = {};
  for (const dt of cs ? cs.querySelectorAll('dt') : []) vehicle[dt.textContent.trim()] = dt.nextElementSibling?.textContent.replace(/\s+/g, ' ').trim();
  return { flags, vehicle, pins, rows, drawing, dashes, found: !!doors, vehicleCard: !!vp };
}

async function overview(browser, origin, car, viewport = { width: 1440, height: 900 }, orient = null) {
  const context = await browser.newContext({ viewport });
  // the car's choice of numbering, as the Battery page's Pack card keeps it in this browser
  if (orient) await context.addInitScript(([k, v]) => { try { localStorage.setItem(k, v); } catch { /* storage off */ } }, [`sentrymate.pack-orient.${car}`, JSON.stringify(orient)]);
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
  assert.ok(r.vehicleCard, `${car}: the Vehicle view`);
  return r;
}

const skip = !playwright && 'Playwright is not installed';
const TYRE = /tyre$/;
const BRAKE = 'No brake temperature: the car does not send one.';

test('awake: the Vehicle view draws the parts, the pack and the list; a Model Y has one Liftgate row, a Model 3 one Trunk row, and no card shows a bare dash', { skip, timeout: 180000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer([]);
  try {
    const y = await overview(browser, server.origin, 'c1');
    assert.ok('Liftgate' in y.flags && !('Trunk' in y.flags), `Model Y: ${JSON.stringify(Object.keys(y.flags))}`);
    assert.deepEqual(y.dashes, []);
    // driving: every part the car sends, each with its band; no charge port (its door is closed)
    for (const k of ['Front left tyre', 'Front right tyre', 'Rear left tyre', 'Rear right tyre', 'Front motor', 'Rear motor', 'Battery', 'Cabin', 'Coolant']) assert.ok(k in y.pins, `${k}: ${JSON.stringify(Object.keys(y.pins))}`);
    assert.ok(!('Charge port' in y.pins), JSON.stringify(Object.keys(y.pins)));
    for (const [k, p] of Object.entries(y.pins)) assert.match(p.band, /^(cold|normal|warm|hot)$/, `${k}: ${JSON.stringify(p)}`);
    assert.ok(y.drawing.swatchTitles.length && y.drawing.swatchTitles.every(Boolean), 'each swatch says its band in its title and aria-label');
    // the drive units: stator, magnet and inverter, with the power beside them while driving
    assert.match(y.pins['Rear motor'].detail || '', /^stator \d+ · magnet \d+ · inverter \d+ °C · [−-]?[\d.]+ kW$/, JSON.stringify(y.pins['Rear motor']));
    assert.match(y.pins['Front left tyre'].main, /^\d+ °C$/);
    assert.match(y.pins['Front left tyre'].detail || '', /\d/, 'its pressure under it');
    assert.match(y.pins.Battery.detail || '', /^coolest [\d.]+ °C \(sensor \d+\) · warmest [\d.]+ °C \(sensor \d+\)$/, JSON.stringify(y.pins.Battery));
    // the pack: the 96 bricks in four modules of 23, 25, 25 and 23 numbered 1 to 96 left to right with brick 1 at the front,
    // each module a ringed band texture (one pattern each), current while the car is awake; the car sends no brake temperature
    assert.equal(y.drawing.strips, 96);
    assert.equal(y.drawing.layout, 'model-3y-2170');
    assert.deepEqual(y.drawing.modules.map((m) => m.number), [1, 2, 3, 4]);
    assert.deepEqual(y.drawing.modules.map((m) => m.bricks.length), [23, 25, 25, 23]);
    assert.deepEqual(y.drawing.modules.flatMap((m) => m.bricks), Array.from({ length: 96 }, (_, i) => i + 1));
    assert.equal(y.drawing.cellPatterns, 4);
    assert.equal(y.drawing.ringRects, y.drawing.strips - y.drawing.emptyBricks, 'the rings over each brick that has a reading, none over an empty one');
    assert.ok(y.drawing.markedBricks > 0 && y.drawing.outlines === y.drawing.markedBricks, 'one outline for each lowest and highest brick');
    assert.ok(y.drawing.outlinesLast, 'the outlines come after every brick');
    assert.match(y.drawing.packNote, /^Pack drawn as the Model 3 and Model Y 2170 pack; the bricks are numbered as chosen for this car on the Battery page\.$/);
    assert.ok(y.drawing.floor && !y.drawing.packStale);
    assert.equal(y.drawing.brake, BRAKE);
    // the list: three groups, every row with a reading
    for (const k of ['Front stator', 'Front magnet', 'Front inverter', 'Rear stator', 'Rear magnet', 'Rear inverter', 'Average brick', 'Spread', 'Lowest · highest', 'Coolest · warmest', 'Drive inlet', 'Front left', 'Rear right', 'Outside']) assert.ok(k in y.rows, `${k}: ${JSON.stringify(Object.keys(y.rows))}`);
    assert.ok(Object.keys(y.rows).some((k) => /^Cabin/.test(k)), JSON.stringify(Object.keys(y.rows)));
    assert.ok(!('Battery inlet' in y.rows), "the battery's coolant inlet is not on the Overview");
    assert.match(y.rows.Spread, /^\d+ mV$/);
    assert.match(y.rows['Average brick'], /^[\d.]+ V$/);
    assert.match(y.rows['Lowest · highest'], /^brick \d+ · brick \d+$/);
    // desktop: the left parts are left of the drawing and the right parts right of it
    assert.ok(y.drawing.left.right <= y.drawing.svg.left + 1 && y.drawing.right.left >= y.drawing.svg.right - 1, JSON.stringify(y.drawing));
    // Car status keeps the speed, the power and the 12 V battery; the drive units moved to the Vehicle view. Driving: the set speed and the limit beside the speed
    assert.match(y.vehicle.Speed || '', / · set 105 km\/h · limit 100 km\/h$/, JSON.stringify(y.vehicle));
    assert.ok(!('Drive units' in y.vehicle), JSON.stringify(y.vehicle));
    assert.match(y.vehicle['12 V battery'] || '', / V · charging$/);
    // a Model 3 on a phone (c2: its tyre sensors are not mapped, its 106-brick LFP pack is four modules of 25, 28, 28 and 25, it charges)
    const three = await overview(browser, server.origin, 'c2', { width: 390, height: 844 });
    assert.ok('Trunk' in three.flags && !('Liftgate' in three.flags), `Model 3: ${JSON.stringify(Object.keys(three.flags))}`);
    assert.deepEqual(three.dashes, []);
    assert.deepEqual(Object.keys(three.pins).filter((k) => TYRE.test(k)), [], 'no tyre on a corner while which wheel each sensor is is not known');
    for (const k of ['Sensor 1', 'Sensor 2', 'Sensor 3', 'Sensor 4']) assert.match(three.rows[k] || '', /°C · [\d.,]+/, `${k}: ${JSON.stringify(three.rows)}`);
    assert.ok(!('Front left' in three.rows));
    assert.equal(three.drawing.strips, 106);
    assert.equal(three.drawing.layout, 'model-3-lfp');
    assert.deepEqual(three.drawing.modules.map((m) => m.bricks.length), [25, 28, 28, 25]);
    assert.equal(three.drawing.cellPatterns, 0, 'prismatic cells: plain slabs, no ring texture');
    assert.ok(three.drawing.floor, 'its floor is');
    assert.equal(three.drawing.brake, BRAKE);
    // it charges: the pins of the charge port
    assert.match(three.pins['Charge port'].main, /^\d+ °C$/);
    assert.match(three.pins['Charge port'].detail || '', /^pins \d+ \/ \d+ \/ \d+ °C$/);
    // phone: the drawing across the top, the left parts and the right parts side by side under it, nothing sideways
    const d = three.drawing;
    assert.ok(d.svg.bottom <= d.left.top + 1, `the drawing above the parts: ${JSON.stringify(d)}`);
    assert.ok(d.left.left < d.right.left && Math.abs(d.left.top - d.right.top) < 4, JSON.stringify(d));
    assert.equal(d.wide, false, 'nothing wider than the window');
    // Sentry is off on both now: no guess shown
    for (const r of [y, three]) if (r.flags.Sentry === 'Off') assert.ok(!('Sentry event (guess)' in r.flags), JSON.stringify(r.flags));
  } finally { await server.stop(); await browser.close(); }
});

test('a legacy Model S/X: its one motor, and no pack, tyre or charge port part', { skip, timeout: 180000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer([]);
  try {
    const r = await overview(browser, server.origin, 'c3');
    assert.ok('Rear motor' in r.pins, JSON.stringify(Object.keys(r.pins)));
    for (const k of ['Front motor', 'Charge port']) assert.ok(!(k in r.pins), `${k}: ${JSON.stringify(Object.keys(r.pins))}`);
    assert.deepEqual(Object.keys(r.pins).filter((k) => TYRE.test(k)), []);
    assert.deepEqual([r.drawing.strips, r.drawing.floor, r.drawing.modules], [0, false, []], 'no pack at all');
    for (const k of ['Front stator', 'Front magnet', 'Rear magnet', 'Rear inverter', 'Average brick', 'Spread']) assert.ok(!(k in r.rows), `${k}: ${JSON.stringify(Object.keys(r.rows))}`);
    assert.equal(r.drawing.brake, BRAKE);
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
    // parked: no set speed or limit (the Now still has the last drive's, as the server keeps them) and the 12 V battery resting
    assert.ok(!/set|limit/.test(r.vehicle.Speed || ''), JSON.stringify(r.vehicle));
    assert.match(r.vehicle['12 V battery'], / V · resting$/);
    // the drive units, all four temperatures of each, current and without their power
    assert.equal(r.rows['Rear stator'], '22 °C');
    assert.equal(r.rows['Front stator'], '20 °C');
    assert.deepEqual([r.rows['Rear magnet'], r.rows['Rear inverter'], r.rows['Front magnet'], r.rows['Front inverter']], ['21 °C', '20 °C', '19 °C', '18 °C']);
    assert.equal(r.pins['Rear motor'].main, '22 °C');
    assert.equal(r.pins['Rear motor'].detail, 'stator 22 · magnet 21 · inverter 20 °C');
    assert.equal(r.pins['Rear motor'].band, 'normal');
    assert.ok(!r.pins['Rear motor'].old);
    // the tyres' temperatures and the set points (the coolant at the battery's inlet is not on the Overview: the Stream Deck and MQTT have it)
    assert.match(r.rows['Front left'], /^12 °C · /);
    assert.match(r.rows['Rear right'], /^13 °C · /);
    assert.ok(!('Battery inlet' in r.rows), JSON.stringify(Object.keys(r.rows)));
    assert.match(r.rows['Cabin · set'] || '', / · 21\.0 °C$/);
    assert.ok(!('Charge port' in r.pins), 'the port is closed: no pin temperatures');
    assert.equal(r.drawing.strips, 96);
    assert.ok(!r.drawing.packStale && r.drawing.oldParts === 0);
    assert.deepEqual(r.dashes, []);
  } finally { await server.stop(); await browser.close(); }
});

test('asleep: the flags and the parts are the last ones sent, each with its age, and no Sentry guess while Sentry is off', { skip, timeout: 180000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer(['--now-scene', 'asleep']);
  try {
    const r = await overview(browser, server.origin, 'c1');
    const age = /^(On|Off|Closed|No) · 2 h( \d+ min)? ago$/;
    assert.match(r.flags['Power state'] || '', /^Conditioning · 2 h( \d+ min)? ago$/, JSON.stringify(r.flags));
    for (const k of ['Parking brake', 'Centre display', 'Keep accessory power', 'Sentry', 'Liftgate', 'Front left door']) assert.match(r.flags[k] || '', age, `${k}: ${JSON.stringify(r.flags)}`);
    assert.match(r.flags['Parking brake'], /^On ·/);
    assert.match(r.flags.Sentry, /^Off ·/);
    // what the car's other inputs read stays as it was when it fell asleep: two hours old, and its part is dimmed
    const old = /^[\d.]+ °C · 2 h( \d+ min)? ago$/;
    for (const k of ['Battery', 'Cabin']) {
      assert.match(r.pins[k]?.main || '', old, `${k}: ${JSON.stringify(r.pins)}`);
      assert.equal(r.pins[k].old, true, k);
    }
    // the tyres' pressures are as old; their temperatures are CAN only (0x219), two hours behind the car's newest CAN
    // data, so none (as on the server): the pressure is the main value, with no band
    const oldKpa = /^[\d.]+ (bar|psi|kPa) · 2 h( \d+ min)? ago$/;
    for (const k of ['Front left tyre', 'Rear right tyre']) {
      assert.match(r.pins[k]?.main || '', oldKpa, `${k}: ${JSON.stringify(r.pins)}`);
      assert.equal(r.pins[k].old, true, k);
      assert.equal(r.pins[k].band, 'none', k);
    }
    assert.ok(r.drawing.oldParts > 0, 'the wheels are dimmed');
    // the pack is dimmed as last known (the car is asleep)
    assert.ok(r.drawing.packStale, 'the pack is dimmed');
    assert.equal(r.drawing.strips, 96);
    // the CAN-only readings were sent two hours before the car's newest CAN data: none, as on the server
    for (const k of ['Rear motor', 'Front motor', 'Coolant']) assert.ok(!(k in r.pins), `${k}: ${JSON.stringify(Object.keys(r.pins))}`);
    assert.ok(!('Rear stator' in r.rows) && !('Battery inlet' in r.rows), JSON.stringify(Object.keys(r.rows)));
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
      // no inverter, no battery coolant inlet, no tyre temperature, no set point, no bricks: those rows are not there
      for (const k of ['Front inverter', 'Rear inverter', 'Battery inlet', 'Average brick', 'Spread', 'Cabin · set']) assert.ok(!(k in r.rows), `${k}: ${JSON.stringify(Object.keys(r.rows))}`);
      assert.ok('Cabin' in r.rows && 'Rear magnet' in r.rows && 'Rear stator' in r.rows, JSON.stringify(Object.keys(r.rows)));
      assert.doesNotMatch(r.rows['Front left'] || '°C', /°C/, 'a tyre with only its pressure');
      assert.match(r.pins['Front left tyre'].main, /^[\d.]+ (bar|psi|kPa)$/);
      assert.equal(r.pins['Front left tyre'].band, 'none');
      assert.ok('Battery' in r.pins, JSON.stringify(Object.keys(r.pins)));
      assert.ok(!('Charge port' in r.pins));
      assert.deepEqual([r.drawing.strips, r.drawing.floor], [0, false], 'no pack');
      assert.equal(r.flags['Sentry event (guess)'], 'None');
      assert.equal(r.drawing.wide, false);
      assert.deepEqual(r.dashes, []);
    }
  } finally { await server.stop(); await browser.close(); }
});

test('the Vehicle view draws the layout the brick count picks: 110 across the car, 108 and 92 as guesses, any other count the floor alone', { skip, timeout: 240000 }, async () => {
  const browser = await playwright.chromium.launch();
  try {
    for (const [count, layout, sizes, patterns] of [[110, 'model-sx-2021', [22, 22, 22, 22, 22], 0], [108, 'model-3y-lfp-later', [26, 28, 28, 26], 0], [92, 'model-y-4680', [23, 23, 23, 23], 4]]) {
      const server = await devServer(['--pack-bricks', String(count)]);
      try {
        const r = await overview(browser, server.origin, 'c1');
        assert.equal(r.drawing.layout, layout, String(count));
        assert.deepEqual(r.drawing.modules.map((m) => m.bricks.length), sizes, String(count));
        assert.equal(r.drawing.strips, count);
        assert.equal(r.drawing.cellPatterns, patterns, String(count));
        assert.ok(r.drawing.floor);
        if (count !== 110) assert.match(r.drawing.packNote, /layout\)/, 'a guess says so');
      } finally { await server.stop(); }
    }
    const server = await devServer(['--pack-bricks', '64']);
    try {
      const r = await overview(browser, server.origin, 'c1');
      assert.deepEqual([r.drawing.strips, r.drawing.modules, r.drawing.layout], [0, [], 'none']);
      assert.ok(r.drawing.floor, 'the floor alone');
      assert.match(r.drawing.packNote, /^Layout not published for this pack/);
    } finally { await server.stop(); }
  } finally { await browser.close(); }
});

test('the Vehicle view numbers the bricks as the car’s choice on the Battery page says, and no other car’s', { skip, timeout: 180000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer([]);
  try {
    const flipped = await overview(browser, server.origin, 'c1', { width: 1440, height: 900 }, { start: 'rear', order: 'rtl' });
    assert.deepEqual(flipped.drawing.modules.map((m) => m.number), [4, 3, 2, 1], 'module 1 at the right');
    assert.deepEqual(flipped.drawing.modules[3].bricks.slice(0, 2), [23, 22], 'brick 1 at the rear');
    assert.equal(flipped.drawing.modules[3].bricks[22], 1);
    assert.deepEqual(flipped.drawing.modules.map((m) => m.bricks.length), [23, 25, 25, 23], 'the shapes stay');
    // the choice is c1's: c2 keeps the default
    const other = await overview(browser, server.origin, 'c2', { width: 1440, height: 900 }, null);
    assert.deepEqual(other.drawing.modules.map((m) => m.number), [1, 2, 3, 4]);
  } finally { await server.stop(); await browser.close(); }
});
