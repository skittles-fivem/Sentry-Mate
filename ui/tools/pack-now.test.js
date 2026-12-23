// The Overview's pack voltage and current (ui/packs/instrument/web/pages/pack-now.js): one decimal, as the CAN bus
// gives them and the server keeps them ("397.4 V", "12.3 A"), the current's size whichever way it flows, a dash
// without a reading; the units' own voltage and current (the charging page's line volts, the charts) stay whole.
// Run: node --test ui/tools/pack-now.test.js.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { pathToFileURL } = require('url');

const WEB = path.join(path.dirname(__dirname), 'packs', 'instrument', 'web');
const MODULE = pathToFileURL(path.join(WEB, 'pages', 'pack-now.js')).href;
const UNITS = pathToFileURL(path.join(WEB, 'shared', 'units.js')).href;

test('the pack voltage and current show one decimal; the units elsewhere stay whole', async () => {
  const m = await import(MODULE);
  const { PACK_DIGITS } = m;
  // (the units put a no-break space between the number and its unit)
  const sp = (s) => s.replace(/[\u00a0\u202f\u2009]/g, ' ');
  const packVolts = (v) => sp(m.packVolts(v)), packAmps = (a) => sp(m.packAmps(a));
  const U = await import(UNITS);
  const { DASH } = U;
  const format = (...a) => sp(U.format(...a));
  assert.equal(PACK_DIGITS, 1);
  assert.equal(packVolts(397.4), '397.4 V');
  assert.equal(packVolts(397), '397.0 V', 'a CAN reading of whole volts is still to 0.1 V');
  assert.equal(packVolts(352.06), '352.1 V');
  assert.equal(packAmps(12.3), '12.3 A');
  assert.equal(packAmps(-12.3), '12.3 A', 'out of the pack: its size, the words say which way');
  assert.equal(packAmps(-0.04), '0.0 A');
  assert.equal(packAmps(150.25), '150.3 A');
  assert.equal(packVolts(null), DASH);
  assert.equal(packAmps(null), DASH);
  assert.equal(packAmps(undefined), DASH);
  // the units' default for the line volts and amps, the Stream Deck and the charts: unchanged
  assert.equal(format(398.2, 'voltage'), '398 V');
  assert.equal(format(16.4, 'current'), '16 A');
  assert.equal(format(15.72, 'voltage'), '15.7 V', 'the 12 V battery');
});

test('the 12 V battery in the Battery panel: its voltage to 0.1 V and its state, as the Car status row says it', async () => {
  const m = await import(MODULE);
  const sp = (s) => (s == null ? s : s.replace(/[   ]/g, ' '));
  assert.equal(sp(m.lvVolts(15.72)), '15.7 V');
  assert.equal(sp(m.lvVolts(12)), '12.0 V');
  assert.equal(m.lvState(0.1), 'resting');
  assert.equal(m.lvState(-0.19), 'resting');
  // a full battery held at its voltage takes next to nothing: with the DC-DC converter feeding it, it does not rest
  assert.equal(m.lvState(0.07, 13.4), 'kept charged by the car');
  assert.equal(m.lvState(-0.07, 1), 'kept charged by the car');
  assert.equal(m.lvState(0.07, 0), 'resting');
  assert.equal(m.lvState(0.07, null), 'resting');
  assert.equal(m.lvState(3.4, 13.4), 'charging');
  assert.equal(m.lvState(-3.4, 13.4), 'discharging');
  assert.equal(sp(m.lvWords(15.7, 0.07, 13.4)), '15.7 V · kept charged by the car');
  assert.equal(m.lvState(3.4), 'charging');
  assert.equal(m.lvState(-1.2), 'discharging');
  assert.equal(m.lvState(null), null);
  assert.equal(m.lvState(undefined), null);
  assert.equal(sp(m.lvWords(15.7, 0)), '15.7 V · resting');
  assert.equal(sp(m.lvWords(14.1, 12.5)), '14.1 V · charging');
  assert.equal(sp(m.lvWords(12.4, -2)), '12.4 V · discharging');
  assert.equal(sp(m.lvWords(12.6, null)), '12.6 V', 'no current: the voltage alone');
  assert.equal(m.lvWords(null, 1), null, 'no voltage: nothing (the panel shows a dash and why)');
});

test('the Overview draws the 12 V battery beside the pack and in the Car status row from the same words', () => {
  const fs = require('fs');
  const car = fs.readFileSync(path.join(WEB, 'pages', 'car.js'), 'utf8');
  // the Battery panel's third figure, beside the pack's voltage and current: the voltage, its state on the line under
  // it ("resting", all of it in the title), so it keeps to its column; every figure to the same digits
  assert.match(car, /quantity\(v, kind, \{ digits: PACK_DIGITS \}\)/);
  assert.match(car, /metric\('12 V battery', fig\(n\.lv_v, lv, 'voltage'\)/);
  assert.match(car, /explain: lv != null && lvNow \? under\(n\.lv_v, lvNow\.replace\(' by the car', ''\), `Low-voltage battery: \$\{lvNow\}`\) : under\(n\.lv_v, 'low-voltage battery'\)/);
  assert.match(car, /const lv = val\(n\.lv_v\), lvNow = lvStateOf\(val\(n\.lv_battery_a\), val\(n\.lv_dcdc_a\)\);/);
  // the Car status row kept, with the same voltage and state ("by the car" for a screen reader and in the title only)
  assert.match(car, /\['12 V battery', aged\(n\.lv_v, h\('span', null, lvVolts\(val\(n\.lv_v\)\)/);
  assert.match(car, /const lvState = lvStateOf\(lvA, lvDcdc\);/);
});
