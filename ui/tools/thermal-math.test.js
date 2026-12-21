// The readings behind the Thermal page (ui/packs/instrument/web/pages/thermal-math.js and thermal-path.js): no reading
// is a dash and never a 0, psi and bar, the person's temperature unit, valves and the octovalve known or not, fluids
// that move only on current readings of a live view, and the pipes' lengths. Needs no browser. Made-up values.
// Run: node --test ui/tools/thermal-math.test.js
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const { pathToFileURL } = require('url');

const WEB = path.join(path.dirname(__dirname), 'packs', 'instrument', 'web');
const load = (f) => import(pathToFileURL(path.join(WEB, f)).href);
const NOW = 1_800_000_000_000;
// (a reading given as [value, time] is an uploaded log's, not the stream's)
const body = (values, live = { state: 'live', age_ms: 200 }) => ({ at_ms: NOW, live,
  values: Object.fromEntries(Object.entries(values).map(([k, v]) => [k, v == null ? null : Array.isArray(v) ? { value: v[0], at_ms: v[1], live: false } : { value: v, at_ms: NOW, live: live?.state === 'live' }])) });

test('no reading is a dash with no unit, never a 0', async () => {
  const m = await load('pages/thermal-math.js');
  for (const p of [m.temperature(null), m.pressure(null, 'psi'), m.pressure(null, 'bar'), m.rpm(null), m.flowRate(null), m.heatPerDegree(null)]) assert.equal(m.joined(p), '—');
  assert.deepEqual([m.octovalveWords(null), m.valveWords(null), m.modeWords(null), m.modeWords('')], ['—', '—', null, null]);
  assert.deepEqual([m.joined(m.rpm(0), ' '), m.joined(m.temperature(0)), m.joined(m.flowRate(0), ' ')], ['0 RPM', '0.0°C', '0.0 L/min']);
  for (const b of [null, {}, body({}), { at_ms: null, live: { state: 'stopped', age_ms: null }, values: {} }]) {
    const r = m.readingsOf(b);
    assert.deepEqual([r.num('suction_kpa'), r.loop, r.comp, r.newest, r.live && b?.at_ms == null], [null, null, null, null, false]);
    assert.ok(Object.values(r.open).every((x) => x === null));
    assert.ok(Object.values(r.speed).every((x) => x === 0));
  }
});

test('psi or bar, and the temperature unit of the person', async () => {
  const m = await load('pages/thermal-math.js'), u = await load('shared/units.js');
  assert.deepEqual([m.pressure(1600, 'psi'), m.pressure(1600, 'bar'), m.pressure(1437, 'bar')], [{ number: '232.1', unit: 'psi' }, { number: '16.0', unit: 'bar' }, { number: '14.4', unit: 'bar' }]);
  assert.equal(m.joined(m.temperature(57)), '57.0°C');
  u.setUnits({ units: { temperature: 'f', pressure: 'bar' } });
  assert.equal(m.joined(m.temperature(57)), '134.6°F');
  assert.equal(m.pressure(1600, 'psi').unit, 'psi', 'the page has its own pressure unit');
  u.setUnits({ units: { temperature: 'c' } });
  assert.deepEqual([undefined, {}, { thermal_pressure: 'psi' }, { thermal_pressure: 'bar' }, { thermal_pressure: 'x' }].map(m.pressureUnit), ['psi', 'psi', 'psi', 'bar', 'psi']);
});

test('a valve is open, closed or not known; only known octovalve positions join the pipes', async () => {
  const m = await load('pages/thermal-math.js');
  assert.deepEqual([null, 0, 0.5, 1, 100].map(m.valveOpen), [null, false, false, true, true]);
  const r = m.readingsOf(body({ chiller_pct: 46, recirc_pct: 0 }));
  assert.deepEqual([r.open.chill, r.open.recirc, r.open.lcc, r.open.sol], [true, false, null, null]);
  assert.deepEqual(['chill', 'recirc', 'lcc', 'sol'].map(r.standing), ['46 % open', 'Closed', 'Unknown', 'Unknown']);
  assert.deepEqual([true, false].map((v) => { const s = m.readingsOf(body({ lcc_solenoid: v })); return [s.open.sol, s.standing('sol')]; }), [[true, 'Open'], [false, 'Closed']]);
  assert.deepEqual([95, 125, 96.5, 5, 65, 40, null].map(m.loopOf), ['bypass', 'parallel', 'bypass', 'series', 'ambient', null, null]);
  assert.deepEqual([m.octovalveWords(95), m.octovalveWords(40)], ['Series Radiator Bypass', 'Unknown position (40°)']);
  assert.deepEqual(['off', 'battery_heat', 'cabin_heat', 'cabin_battery_heat', 'cabin_heat_from_coolant', 'some_mode'].map(m.modeWords), ['Off', 'Battery heat', 'Cabin heat', 'Cabin and battery heat', 'Cabin heat from the coolant', 'Some mode']);
});

test('the coolant bottle is OK or Low, and a loop stands only when its pumps are known to', async () => {
  const m = await load('pages/thermal-math.js');
  assert.deepEqual([true, false, null].map(m.bottleWords), ['OK', 'Low', '—']);
  const r = m.readingsOf(body({ coolant_ok: false, powertrain_pump_rpm: 0, battery_pump_rpm: 2000 }));
  assert.deepEqual([r.is('coolant_ok'), r.still], [false, { coolant: false, powertrain: true, battery: false }]);
  assert.deepEqual(m.readingsOf(body({ powertrain_pump_rpm: 0 })).still, { coolant: false, powertrain: true, battery: false }, 'a pump that says nothing may be running');
});

test('the line under the motors\' oil: why there is nothing, or that the temperature is still rough', async () => {
  const { oilNote, readingsOf } = await load('pages/thermal-math.js'), says = (v, m = ['front', 'rear']) => oilNote(readingsOf(body(v)), m);
  assert.equal(says({}), 'Shown while the motors are awake.');
  assert.match(says({ rear_oil_c: 14, rear_oil_sure: false }), /^The car is still working out the oil temperature\./);
  assert.equal(says({ rear_oil_c: 39, rear_oil_sure: true, rear_oil_flow_lpm: 0 }), '');
  assert.match(says({ rear_oil_c: 39, rear_oil_sure: true, front_oil_c: 5 }), /still working out/, 'not known to be sure');
  assert.equal(says({ rear_oil_c: 39, rear_oil_sure: true, front_oil_c: 5 }, ['rear']), '');
});

test('the Autopilot computer sleeps when the server says so, on the first answer too; else it has its reading or a dash', async () => {
  const { readingsOf } = await load('pages/thermal-math.js');
  const sleeps = (v, asleep, live = {}, elapsed = 0) => readingsOf(body({ autopilot_c: v }, { state: 'live', age_ms: 200, asleep, ...live }), elapsed).sleeps('autopilot_c');
  const said = ['autopilot_c'], log = [35, NOW - 90000];
  assert.deepEqual([sleeps(null, said), sleeps(log, said)], [true, true]);
  assert.deepEqual([sleeps(35, []), sleeps(null, []), sleeps(log, []), sleeps(null, undefined)], [false, false, false, false], 'awake, never sent, or not known yet');
  assert.deepEqual([sleeps(null, said, {}, 20000), sleeps(null, said, { state: 'stopped', age_ms: null })], [false, false], 'the stream is down');
  assert.equal(readingsOf(body({}, { state: 'live', age_ms: 200, asleep: said })).sleeps('dcdc_c'), false);
});

test('one line says what the car is doing, only when the compressor and the valves do', async () => {
  const { readingsOf } = await load('pages/thermal-math.js'), says = (v) => readingsOf(body(v)).says;
  const heat = { compressor_rpm: 2500, heat_pump_mode: 'cabin_heat', chiller_pct: 46, cabin_left_pct: 100 };
  assert.equal(says(heat), 'Warming the cabin with heat from the coolant');
  assert.equal(says({ ...heat, heat_pump_mode: null }), 'Warming the cabin with heat from the coolant');
  assert.equal(says({ ...heat, chiller_pct: null }), 'Warming the cabin');
  const battery = { compressor_rpm: 2500, heat_pump_mode: 'battery_heat', lcc_pct: 100 };
  assert.equal(says(battery), 'Warming the battery');
  assert.equal(says({ ...battery, lcc_pct: 0, lcc_solenoid: true }), 'Warming the battery');
  assert.equal(says({ ...heat, heat_pump_mode: 'cabin_battery_heat', lcc_pct: 60 }), 'Warming the cabin and the battery');
  assert.equal(says({ ...heat, heat_pump_mode: 'cabin_heat_from_coolant' }), 'Warming the cabin with heat from the coolant');
  // the mode, the compressor and the valves do not agree
  for (const v of [{ ...heat, heat_pump_mode: 'battery_heat' }, { ...battery, heat_pump_mode: 'cabin_heat' }, { ...battery, lcc_pct: 0 }, { ...heat, heat_pump_mode: 'cabin_battery_heat' }, { ...heat, heat_pump_mode: 'cabin_heat_from_coolant', chiller_pct: 0 }, { ...heat, heat_pump_mode: 'off' }, { ...heat, compressor_rpm: 0 }]) assert.equal(says(v), null, JSON.stringify(v));
  assert.equal(says({ compressor_rpm: 2500, evaporator_pct: 40, chiller_pct: 0 }), 'Cooling the cabin');
  assert.deepEqual([says({ compressor_rpm: 0 }), says({ compressor_rpm: 0, heat_pump_mode: 'off', lcc_pct: 100 })], ['The heat pump is off', 'The heat pump is off']);
  for (const v of [{}, { ...heat, compressor_rpm: null }, { compressor_rpm: 2500 }, { compressor_rpm: 2500, recirc_pct: 80 }]) assert.equal(says(v), null);
  const on = (b) => readingsOf(body({ ...heat, compressor_on: b }));
  assert.deepEqual([on(true).comp, on(false).comp, on(false).speed.refrigerant, on(true).speed.refrigerant], [true, false, 0, 145], 'whether it runs is a reading of its own');
});

test('the cabin\'s air: the ways it goes, nowhere while the climate is off, a dash for what is not known', async () => {
  const m = await load('pages/thermal-math.js'), of = (v) => m.readingsOf(body(v)).cabin;
  const says = (v) => { const c = of(v); return [m.cabinAirWords(c), m.cabinFanWords(c), m.defrostWords(c)]; };
  const on = (cabin_air, cabin_fan_level = 7, defrost = 'off') => ({ climate_on: true, cabin_air, cabin_fan_level, defrost });
  assert.deepEqual(['none', 'floor', 'vents', 'vents_floor', 'windshield', 'windshield_floor', 'windshield_vents', 'windshield_vents_floor'].map((w) => says(on(w))[0]),
    ['Not blowing', 'Floor', 'Vents', 'Vents and floor', 'Windshield', 'Windshield and floor', 'Windshield and vents', 'Windshield, vents and floor']);
  assert.deepEqual(says(on('windshield', 10, 'defrost')), ['Windshield', '10 of 10', 'Defrost on']);
  assert.deepEqual(says(on('windshield_floor', 0, 'defog')), ['Not blowing', '0 of 10', 'Defog on'], 'a fan that stands');
  // off: what the car still says of before is not said
  assert.deepEqual([says({ ...on('floor', 10, 'defrost'), climate_on: false }), of({ ...on('floor', 10), climate_on: false }).to], [['Off', 'Off', 'Off'], []]);
  assert.deepEqual(says({ ...on('floor', 10), climate_on: null }), ['—', '—', 'Off'], 'not known to be on: it may be a word of before');
  assert.deepEqual([says(on(null, null, null)), says(on('seats'))[0], says(on('vents', 5, 'constructor'))[2]], [['—', '—', '—'], '—', '—'], 'a word without a name here');
  assert.deepEqual([{}, { defrost: 'defrost' }, { climate_on: false }, on(null, null)].map((v) => of(v).there), [false, false, true, true]);
});

test('every way the octovalve stands runs each length of pipe at most once', async () => {
  const m = await load('pages/thermal-math.js');
  assert.deepEqual(Object.keys(m.LOOPS).map((l) => m.loopParts(l).map(([p]) => p)), [['PCB'], ['PRCB'], ['PR', 'BC'], ['PB', 'CR']]);
  assert.deepEqual(m.loopParts(null), []);
});

test('the fluids move only on current readings of a live view', async () => {
  const { readingsOf } = await load('pages/thermal-math.js');
  const v = { powertrain_pump_rpm: 3000, battery_pump_rpm: 2000, compressor_rpm: 2500, fan_rpm: 0 };
  const speeds = (b, ms) => { const { coolant, powertrain, battery, refrigerant } = readingsOf(b, ms).speed; return [coolant, powertrain, battery, refrigerant].map(Math.round); };
  assert.deepEqual(speeds(body(v)), [288, 288, 192, 145]);
  assert.deepEqual(speeds(body({ ...v, compressor_rpm: 9000 })), [288, 288, 192, 145], 'the refrigerant has one speed');
  assert.deepEqual(speeds(body({ ...v, compressor_rpm: 0, powertrain_pump_rpm: 0 })), [192, 0, 192, 0], 'in series either pump moves the coolant');
  assert.deepEqual(speeds(body(v, { state: 'stopped', age_ms: 20000 })), [0, 0, 0, 0]);
  assert.deepEqual(speeds(body(v, { state: 'hidden', age_ms: 100 })), [0, 0, 0, 0]);
  assert.deepEqual(speeds(body(v), 16000), [0, 0, 0, 0], 'answers stopped coming');
  assert.deepEqual(speeds(body({ ...v, compressor_rpm: [2500, NOW - 60000] })), [288, 288, 192, 0], 'one old reading');
  const on = { ...v, compressor_on: true };
  assert.deepEqual([speeds(body({ ...on, compressor_rpm: null })), speeds(body({ ...on, compressor_on: [true, NOW - 60000] }))], [[288, 288, 192, 145], [288, 288, 192, 0]], 'whether the compressor runs is its own reading, whatever its speed, and an old one moves nothing');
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

test('the page asks for the readings the server names, and shows every one of them', () => {
  // (the list both servers are tested on)
  const { values } = JSON.parse(fs.readFileSync(path.join(path.dirname(__dirname), 'devserver', 'tests', 'thermal_shape.json'), 'utf8'));
  const dir = path.join(WEB, 'pages'), used = new Set();
  for (const f of fs.readdirSync(dir).filter((x) => /^thermal.*\.js$/.test(x))) {
    const text = fs.readFileSync(path.join(dir, f), 'utf8');
    for (const [, name] of text.matchAll(/'([a-z]+(?:_[a-z]+)*_(?:c|rpm|lpm|kpa|pct|deg|ok|on|mode|solenoid|air|level)|defrost)'/g)) used.add(name);
    // (the oil's, one name for each motor)
    for (const [, rest] of text.matchAll(/`\$\{m(?:\.key)?\}(_oil_[a-z_]+)`/g)) for (const m of ['front', 'rear']) used.add(m + rest);
  }
  assert.deepEqual([...used].sort(), Object.keys(values).sort());
});
