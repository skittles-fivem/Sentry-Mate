// The figures of the Overview's Temperatures card that only the car's CAN bus gives
// (ui/packs/instrument/web/pages/car-temps-math.js): each drive unit with its stator, magnet and inverter, the power
// beside it only through the page's rule for figures shown while driving, a unit, a reading or the pins left out where
// the car sent nothing, the hottest pin, the climate set points' LO and HI, that rule itself, and the % a charge's
// figures go to. Needs no browser.
// Run: node --test ui/tools/overview_temps.test.js
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { pathToFileURL } = require('url');

const MODULE = pathToFileURL(path.join(path.dirname(__dirname), 'packs', 'instrument', 'web', 'pages', 'car-temps-math.js')).href;

const NOW = 1_800_000_000_000;
const w = (value, at = NOW) => ({ value, at_ms: at });
// a Now with everything a Model Y sends (made-up values)
const full = (over = {}) => ({
  front_motor_c: w(58), front_magnet_c: w(51), front_inverter_c: w(44), front_motor_kw: w(12.5),
  rear_motor_c: w(96, NOW - 1000), rear_magnet_c: w(88), rear_inverter_c: w(61), rear_motor_kw: w(-30),
  charge_pin1_c: w(24), charge_pin2_c: w(26.5, NOW - 2000), charge_pin3_c: w(25),
  ...over,
});

test('each drive unit the car sent a stator reading of, front first, with its magnet and inverter where sent', async () => {
  const { driveUnits } = await import(MODULE);
  const u = driveUnits(full());
  assert.deepEqual(u.map((x) => [x.key, x.label, x.stator, x.magnet, x.inverter, x.kw]),
    [['front', 'Front motor', 58, 51, 44, null], ['rear', 'Rear motor', 96, 88, 61, null]], 'no power unless the page says it is live');
  // the row's age goes by the stator's own reading
  assert.deepEqual(u[1].pair, w(96, NOW - 1000));
  // the power through the page's rule (driving, and within 5 s of SMO's newest)
  const live = (pair) => (pair && pair.value > 0 ? pair.value : null);
  assert.deepEqual(driveUnits(full(), live).map((x) => x.kw), [12.5, null]);
  // a legacy Model S/X: its one rear motor, nothing more
  assert.deepEqual(driveUnits({ rear_motor_c: w(40) }).map((x) => [x.key, x.magnet, x.inverter]), [['rear', null, null]]);
  // a unit with a magnet or an inverter but no stator reading is left out; none at all: no unit
  assert.deepEqual(driveUnits(full({ front_motor_c: null })).map((x) => x.key), ['rear']);
  assert.deepEqual(driveUnits(full({ front_motor_c: null, rear_motor_c: w(null) })), []);
  assert.deepEqual(driveUnits(null), []);
  assert.deepEqual(driveUnits(full({ rear_inverter_c: null })).find((x) => x.key === 'rear').inverter, null);
});

test('the charge port: the pins sent, in pin order, with the hottest; none sent is no row', async () => {
  const { chargePins } = await import(MODULE);
  const p = chargePins(full());
  assert.deepEqual([p.values, p.hottest, p.pair], [[24, 26.5, 25], 26.5, w(26.5, NOW - 2000)]);
  assert.deepEqual(chargePins(full({ charge_pin2_c: null })).values, [24, 25]);
  // the server gives a pin of raw 0 (-55 °C) as none: the card has no row for it
  assert.equal(chargePins(full({ charge_pin1_c: null, charge_pin2_c: null, charge_pin3_c: w(null) })), null);
  assert.equal(chargePins({}), null);
  assert.equal(chargePins(null), null);
});

test('a set point of 15 is LO and 28 is HI, the API\'s words as they are, a number in between itself', async () => {
  const { setpointOf } = await import(MODULE);
  assert.deepEqual([15, 15.5, 21, 27.5, 28, 'LO', 'HI', null, undefined, '', NaN].map((v) => setpointOf(v === null || v === undefined ? v : w(v))),
    [{ text: 'LO' }, { value: 15.5 }, { value: 21 }, { value: 27.5 }, { text: 'HI' }, { text: 'LO' }, { text: 'HI' }, null, null, null, null]);
});

test('a figure shown only while driving goes once the car stopped sending it, also with the live stream over an older log', async () => {
  const { whileDriving, driveUnits } = await import(MODULE);
  // a log that ended with cruise on, then the live stream, which has had no set speed since
  const n = (streamAt, over = {}) => full({ state: 'driving', set_speed_kph: w(105), speed_limit_kph: w(100), rear_motor_c: w(96),
    inputs: [...(streamAt == null ? [] : [{ kind: 'smo_live', last_ms: streamAt }]), { kind: 'tesla_api', last_ms: NOW + 60_000 }, { kind: 'smo', last_ms: NOW }], ...over });
  const shown = (x) => { const live = whileDriving(x); return [live(x.set_speed_kph), live(x.speed_limit_kph), ...driveUnits(x, live).map((u) => u.kw)]; };
  assert.deepEqual(shown(n(null)), [105, 100, 12.5, -30], 'the logs alone: the newest log\'s own');
  assert.deepEqual(shown(n(NOW + 5000)), [105, 100, 12.5, -30]);
  assert.deepEqual(shown(n(NOW + 30_000)), [null, null, null, null], 'the stream goes on without them');
  // the stream's own, held a moment between two refreshes
  const own = n(NOW + 30_000, { set_speed_kph: w(90, NOW + 28_000) });
  assert.equal(whileDriving(own)(own.set_speed_kph), 90);
  // not driving, or no value of the CAN bus to measure against: none
  assert.deepEqual(shown(n(null, { state: 'parked' })), [null, null, null, null]);
  assert.deepEqual(shown(n(null, { inputs: [{ kind: 'tesla_api', last_ms: NOW }] })), [null, null, null, null]);
  assert.equal(whileDriving(null)(w(1)), null);
});

test('a charge\'s figures go to the server\'s target, else to the limit', async () => {
  const { chargeTarget } = await import(MODULE);
  assert.equal(chargeTarget({ limit_pct: w(80), target_pct: 100 }), 100, 'a battery health test charges to 100 %');
  assert.equal(chargeTarget({ limit_pct: w(80), target_pct: 80 }), 80);
  assert.equal(chargeTarget({ limit_pct: w(80), target_pct: null }), 80);
  assert.equal(chargeTarget({ limit_pct: null, target_pct: null }), null);
  assert.equal(chargeTarget(null), null);
  // the map's card says the same target as the Charging now card, and no bare dash without one
  const car = require('fs').readFileSync(path.join(path.dirname(__dirname), 'packs', 'instrument', 'web', 'pages', 'car.js'), 'utf8');
  assert.match(car, /const target = chargeTarget\(c\);\s+if \(c\.finish_ms\) rows\.push\(\[target != null \? `Reaches \$\{pct\(target\)\}` : 'Done'/);
});
