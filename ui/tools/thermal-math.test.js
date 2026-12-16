// The readings behind the Thermal page (ui/packs/instrument/web/pages/thermal-math.js and thermal-path.js): no reading
// is a dash and never a 0, psi and bar, the person's temperature unit, valves and the octovalve known or not, fluids
// that move only on current readings of a live view, and the pipes' lengths. Needs no browser. Made-up values.
// Run: node --test ui/tools/thermal-math.test.js
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { pathToFileURL } = require('url');

const WEB = path.join(path.dirname(__dirname), 'packs', 'instrument', 'web');
const load = (f) => import(pathToFileURL(path.join(WEB, f)).href);
const NOW = 1_800_000_000_000;
const body = (values, live = { state: 'live', age_ms: 200 }) => ({ at_ms: NOW, live,
  values: Object.fromEntries(Object.entries(values).map(([k, v]) => [k, v == null ? null : Array.isArray(v) ? { value: v[0], at_ms: v[1] } : { value: v, at_ms: NOW }])) });

test('no reading is a dash with no unit, never a 0', async () => {
  const m = await load('pages/thermal-math.js');
  for (const p of [m.temperature(null), m.pressure(null, 'psi'), m.pressure(null, 'bar'), m.rpm(null), m.flowRate(null)]) assert.equal(m.joined(p), '—');
  assert.deepEqual([m.octovalveWords(null), m.valveWords(null), m.modeWords(null), m.modeWords('')], ['—', '—', null, null]);
  assert.deepEqual([m.joined(m.rpm(0), ' '), m.joined(m.temperature(0)), m.joined(m.flowRate(0), ' ')], ['0 RPM', '0°C', '0 LPM']);
  for (const b of [null, {}, body({}), { at_ms: null, live: { state: 'stopped', age_ms: null }, values: {} }]) {
    const r = m.readingsOf(b);
    assert.deepEqual([r.num('suction_kpa'), r.loop, r.comp, r.newest, r.live && b?.at_ms == null], [null, null, null, null, false]);
    assert.ok(Object.values(r.open).every((x) => x === null));
    assert.ok(Object.values(r.speed).every((x) => x === 0));
  }
});

test('psi or bar, and the temperature unit of the person', async () => {
  const m = await load('pages/thermal-math.js'), u = await load('shared/units.js');
  assert.deepEqual([m.pressure(1600, 'psi'), m.pressure(1600, 'bar'), m.pressure(1437, 'bar', 1)], [{ number: '232', unit: 'psi' }, { number: '16', unit: 'bar' }, { number: '14.4', unit: 'bar' }]);
  assert.equal(m.joined(m.temperature(57)), '57°C');
  u.setUnits({ units: { temperature: 'f', pressure: 'bar' } });
  assert.equal(m.joined(m.temperature(57)), '135°F');
  assert.equal(m.pressure(1600, 'psi').unit, 'psi', 'the page has its own pressure unit');
  u.setUnits({ units: { temperature: 'c' } });
  assert.deepEqual([undefined, {}, { thermal_pressure: 'psi' }, { thermal_pressure: 'bar' }, { thermal_pressure: 'x' }].map(m.pressureUnit), ['psi', 'psi', 'psi', 'bar', 'psi']);
});

test('a valve is open, closed or not known; only known octovalve positions join the pipes', async () => {
  const m = await load('pages/thermal-math.js');
  assert.deepEqual([null, 0, 0.5, 1, 100].map(m.valveOpen), [null, false, false, true, true]);
  const r = m.readingsOf(body({ chiller_pct: 46, recirc_pct: 0 }));
  assert.deepEqual([r.open.chill, r.open.recirc, r.open.lcc, r.open.sol], [true, false, null, null]);
  assert.deepEqual([95, 125, 96.5, 5, 65, 40, null].map(m.loopOf), ['bypass', 'parallel', 'bypass', 'series', 'ambient', null, null]);
  assert.deepEqual([m.octovalveWords(95), m.octovalveWords(40)], ['Series Radiator Bypass', 'Unknown position (40°)']);
  assert.deepEqual(['cabin_heat', 'cabin_battery_heat', 'cabin_heat_from_coolant'].map(m.modeWords), ['Cabin heat', 'Cabin and battery heat', 'Cabin heat from coolant']);
  assert.deepEqual([true, false, null].map((x) => m.readingsOf(body({ lcc_solenoid: x })).open.sol), [true, false, null]);
  assert.deepEqual([true, false, null].map(m.shutOffWords), ['Open', 'Closed', '—']);
  const words = (v) => m.compressorWords(m.readingsOf(body(v))).replace(/\s/, ' ');
  assert.deepEqual([{ compressor_on: true, compressor_rpm: 3080 }, { compressor_on: true }, { compressor_on: false, compressor_rpm: 0 }, {}].map(words), ['3080 RPM', 'Running', 'Off', '—']);
});

test('the fluids move only on current readings of a live view', async () => {
  const { readingsOf } = await load('pages/thermal-math.js');
  const v = { powertrain_pump_rpm: 3000, battery_pump_rpm: 2000, compressor_on: true, compressor_rpm: 2500, fan_rpm: 0 };
  const speeds = (b, ms) => { const { coolant, powertrain, battery, refrigerant } = readingsOf(b, ms).speed; return [coolant, powertrain, battery, refrigerant].map(Math.round); };
  assert.deepEqual(speeds(body(v)), [288, 288, 192, 145]);
  assert.deepEqual(speeds(body({ ...v, compressor_rpm: null })), [288, 288, 192, 145], 'the refrigerant has one speed, whatever the compressor\'s');
  assert.deepEqual(speeds(body({ ...v, compressor_on: false, powertrain_pump_rpm: 0 })), [192, 0, 192, 0], 'in series either pump moves the coolant');
  assert.deepEqual(speeds(body(v, { state: 'stopped', age_ms: 20000 })), [0, 0, 0, 0]);
  assert.deepEqual(speeds(body(v, { state: 'hidden', age_ms: 100 })), [0, 0, 0, 0]);
  assert.deepEqual(speeds(body(v), 16000), [0, 0, 0, 0], 'answers stopped coming');
  assert.deepEqual(speeds(body({ ...v, compressor_on: [true, NOW - 60000] })), [288, 288, 192, 0], 'one old reading');
  const still = readingsOf(body(v, { state: 'stopped', age_ms: null }));
  assert.deepEqual([still.num('compressor_rpm'), still.comp, still.spin('powertrain_pump_rpm')], [2500, true, 0], 'the last readings still show');
});

test('a pipe\'s length and the place on it nearest to a point', async () => {
  const { path: pipe } = await load('pages/thermal-path.js');
  const straight = pipe([[0, 0], [100, 0]]);
  assert.deepEqual([String(straight), straight.length, straight.nearest(40.2, 9)], ['M0 0L100 0', 100, 40]);
  const bent = pipe([[0, 0], [100, 0, 20], [100, 100]]);
  assert.ok(Math.abs(bent.length - (160 + (Math.PI * 20) / 2)) < 1e-6);
  assert.match(String(bent), /A20\S* 20\S* 0 0 1 100 /);
  assert.equal(bent.nearest(100, 100), Math.floor(bent.length));
});
