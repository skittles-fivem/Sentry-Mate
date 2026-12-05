// The figures of the Overview's Temperatures card that only the car's CAN bus gives
// (ui/packs/instrument/web/pages/car-temps-math.js): each drive unit with its stator, magnet and inverter, the power
// beside it only through the page's rule for figures shown while driving, a unit, a reading or the pins left out where
// the car sent nothing, the hottest pin, and the climate set points' LO and HI. Needs no browser.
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
