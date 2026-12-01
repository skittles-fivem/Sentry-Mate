// The figures behind the Overview's Vehicle view (ui/packs/instrument/web/pages/car-vehicle-math.js): which part each
// reading belongs to, each part's colour band at its exact edges, what is left out where the car sent nothing, which
// tyres are drawn on the wheels, and how the pack's bricks lie on the drawing (the layout the brick count picks).
// Run: node --test ui/tools/vehicle_view.test.js. Needs no browser.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { pathToFileURL } = require('url');

const MODULE = pathToFileURL(path.join(path.dirname(__dirname), 'packs', 'instrument', 'web', 'pages', 'car-vehicle-math.js')).href;
const TEMP = pathToFileURL(path.join(path.dirname(__dirname), 'packs', 'instrument', 'web', 'pages', 'battery-temp.js')).href;

const NOW = 1_800_000_000_000;
const w = (value, at = NOW) => ({ value, at_ms: at });
// a Now with everything a Model Y sends (made-up values)
const full = (over = {}) => ({
  state: 'parked', stale: false, at_ms: NOW,
  battery_c: w(31), cabin_c: w(22), outside_c: w(18),
  battery_inlet_c: w(27), powertrain_inlet_c: w(33),
  front_motor_c: w(58), front_magnet_c: w(51), front_inverter_c: w(44),
  rear_motor_c: w(96), rear_magnet_c: w(88), rear_inverter_c: w(61),
  charge_pin1_c: w(24), charge_pin2_c: w(23), charge_pin3_c: w(25),
  setpoint_left_c: w(21), setpoint_right_c: w(21),
  tyres_slots_mapped: true, tyres_kpa: [w(290), w(290), w(285), w(285)], tyres_c: [w(38), w(41), w(44), w(46)],
  bricks: null,
  ...over,
});
const keys = (p) => p.all.map((x) => x.key);
const brickPack = (count, dev = {}) => ({ at_ms: NOW, count, v: Array.from({ length: count }, (_, i) => 3.9 + (dev[i + 1] ?? 0)), coolest_c: { value: 29.5, at_ms: NOW, sensor: 3 }, warmest_c: { value: 32.5, at_ms: NOW, sensor: 11 } });

test('each part has its own bands at the exact edges', async () => {
  const { bandIn, EDGES } = await import(MODULE);
  assert.deepEqual(EDGES.drive, [20, 90, 130]);
  assert.deepEqual(EDGES.coolant, [10, 45, 60]);
  assert.deepEqual(EDGES.cabin, [16, 26, 32]);
  assert.deepEqual(EDGES.tyre, [10, 40, 60]);
  assert.deepEqual(EDGES.port, [0, 60, 80]);
  for (const [part, edges] of Object.entries(EDGES)) {
    const [a, b, c] = edges;
    assert.equal(bandIn(a - 0.1, edges), 'cold', `${part} just under ${a}`);
    assert.equal(bandIn(a, edges), 'normal', `${part} at ${a}`);
    assert.equal(bandIn(b - 0.1, edges), 'normal', `${part} just under ${b}`);
    assert.equal(bandIn(b, edges), 'warm', `${part} at ${b}`);
    assert.equal(bandIn(c - 0.1, edges), 'warm', `${part} just under ${c}`);
    assert.equal(bandIn(c, edges), 'hot', `${part} at ${c}`);
  }
  assert.equal(bandIn(null, EDGES.tyre), null);
  assert.equal(bandIn(NaN, EDGES.tyre), null);
  // on a part: the pins take them from their own edges (a motor's by the hottest of stator, magnet and inverter)
  const { pins } = await import(MODULE);
  const p = pins(full({ rear_motor_c: w(89.9), rear_magnet_c: w(130), rear_inverter_c: w(61) }), {});
  const rear = p.right.find((x) => x.key === 'rm');
  assert.deepEqual([rear.main, rear.band], [89.9, 'hot'], 'the stator is shown, the magnet at 130 °C decides the band');
  const stator = pins(full({ rear_motor_c: w(90), rear_magnet_c: null, rear_inverter_c: null }), {}).right.find((x) => x.key === 'rm');
  assert.equal(stator.band, 'warm', 'the stator alone: 90 °C is the first warm');
  const cabin = pins(full({ cabin_c: w(32) }), {}).right.find((x) => x.key === 'cab');
  assert.equal(cabin.band, 'hot');
  const tyres = pins(full({ tyres_c: [w(9.9), w(10), w(59.9), w(60)] }), {});
  assert.deepEqual(['fl', 'fr', 'rl', 'rr'].map((k) => tyres.all.find((x) => x.key === k).band), ['cold', 'normal', 'warm', 'hot']);
  const port = pins(full({ charge_pin1_c: w(20), charge_pin2_c: w(80), charge_pin3_c: w(25) }), {}).left.find((x) => x.key === 'port');
  assert.deepEqual([port.main, port.band], [80, 'hot'], 'the hottest pin');
  assert.deepEqual(port.detail[0].values, [20, 80, 25]);
});

test('the battery band follows the warmed pack range', async () => {
  const { batteryBand, pins } = await import(MODULE);
  const { batteryRange } = await import(TEMP);
  const plain = batteryRange({ batteryC: 30 });
  assert.deepEqual([14.9, 15, 34.9, 35, 40, 40.1].map((v) => batteryBand(v, plain)), ['cold', 'normal', 'normal', 'warm', 'warm', 'hot']);
  // warmed for Supercharging (above 40 °C with the flag on): 40 to 60 °C is the normal band, hot only above 60 °C
  const warmed = batteryRange({ preconditioning: true, batteryC: 50 });
  assert.deepEqual([14.9, 15, 45, 59.9, 60, 60.1].map((v) => batteryBand(v, warmed)), ['cold', 'normal', 'normal', 'normal', 'warm', 'hot']);
  assert.equal(batteryBand(58, batteryRange({ preconditioning: true, batteryC: 58 })), 'normal', 'a warmed pack at 58 °C is normal');
  assert.equal(batteryBand(58, batteryRange({ batteryC: 58 })), 'hot', 'the same pack not warmed is hot');
  assert.equal(batteryBand(68, batteryRange({ dc: true, batteryC: 68 })), 'hot', 'fast charging at 68 °C');
  assert.equal(batteryBand(null, plain), null);
  // on the pin: the range it is given decides the band and `high` (the Temperatures card's "above the normal range")
  const hot = pins(full({ battery_c: w(58) }), { br: batteryRange({ batteryC: 58 }) }).left.find((x) => x.key === 'bat');
  assert.deepEqual([hot.band, hot.high], ['hot', true]);
  const ok = pins(full({ battery_c: w(58) }), { br: batteryRange({ preconditioning: true, batteryC: 58 }) }).left.find((x) => x.key === 'bat');
  assert.deepEqual([ok.band, ok.high], ['normal', false]);
  // no range given: the everyday one
  assert.equal(pins(full({ battery_c: w(36) }), {}).left.find((x) => x.key === 'bat').band, 'warm');
});

test('a value never seen is left out; nothing is invented', async () => {
  const { pins, listGroups } = await import(MODULE);
  // a Now with nothing: no part, no row, no group
  for (const n of [null, undefined, {}, { battery_c: null, tyres_c: [null, null, null, null], tyres_kpa: null, bricks: null }]) {
    const p = pins(n, {});
    assert.deepEqual([p.left, p.right, p.all], [[], [], []], JSON.stringify(n));
    assert.deepEqual(listGroups(n), []);
  }
  // all the car sends: ten parts, five each side, in the order of the drawing
  const p = pins(full(), {});
  assert.deepEqual(p.left.map((x) => x.key), ['fl', 'fm', 'bat', 'port', 'rl']);
  assert.deepEqual(p.right.map((x) => x.key), ['fr', 'cab', 'cool', 'rm', 'rr']);
  assert.deepEqual(p.all.map((x) => x.label), ['Front left tyre', 'Front motor', 'Battery', 'Charge port', 'Rear left tyre', 'Front right tyre', 'Cabin', 'Coolant', 'Rear motor', 'Rear right tyre']);
  // the main value of each
  const main = Object.fromEntries(p.all.map((x) => [x.key, x.main]));
  assert.deepEqual(main, { fl: 38, fm: 58, bat: 31, port: 25, rl: 44, fr: 41, cab: 22, cool: 33, rm: 96, rr: 46 });
  // a part with no main reading is left out whole, whatever else its details have: a motor with a magnet only, a
  // charge port with no pins, a coolant with no drive inlet, a cabin with a set point only, a tyre with no reading
  const bare = pins(full({ front_motor_c: null, front_inverter_c: null, charge_pin1_c: null, charge_pin2_c: null, charge_pin3_c: null,
    powertrain_inlet_c: null, cabin_c: null, tyres_c: [null, w(41), null, null], tyres_kpa: [null, null, w(285), null] }), {});
  assert.deepEqual(keys(bare), ['bat', 'rl', 'fr', 'rm'], 'the front motor, the port, the coolant, the cabin and two tyres: left out');
  // a missing piece of the detail is left out of the line, never a dash
  const part = pins(full({ rear_magnet_c: null, rear_inverter_c: null }), {}).right.find((x) => x.key === 'rm');
  assert.deepEqual(part.detail.map((d) => d.label), ['stator']);
  const cab = pins(full({ setpoint_left_c: null, setpoint_right_c: null, outside_c: null }), {}).right.find((x) => x.key === 'cab');
  assert.deepEqual(cab.detail, []);
  // the coolant is the drive unit's inlet alone: the battery's inlet is not on the Overview (the Stream Deck and MQTT have it)
  const cool = pins(full(), {}).right.find((x) => x.key === 'cool');
  assert.deepEqual([cool.main, cool.detail, cool.pair], [33, [], full().powertrain_inlet_c]);
  assert.ok(!pins(full({ powertrain_inlet_c: null }), {}).all.some((x) => x.key === 'cool'), 'a battery inlet alone is no coolant part');
  // no brake temperature, anywhere: the car sends none
  for (const x of p.all) assert.ok(!/brake/i.test(x.label + x.key), x.label);
  assert.ok(!listGroups(full()).some((g) => g.rows.some((r) => /brake/i.test(r.label))));
  // the list: a row only where the car sent it
  const groups = listGroups(full({ rear_magnet_c: null, outside_c: null }));
  const titles = Object.fromEntries(groups.map((g) => [g.title, g.rows.map((r) => r.label)]));
  assert.deepEqual(titles['Drive units'], ['Front stator', 'Front magnet', 'Front inverter', 'Rear stator', 'Rear inverter']);
  assert.deepEqual(titles['Tyres and cabin'], ['Front left', 'Front right', 'Rear left', 'Rear right', 'Cabin · set']);
  assert.deepEqual(titles.Battery, ['Drive inlet'], 'no bricks, so none of the pack figures, and no battery inlet');
  assert.deepEqual(listGroups(full({ tyres_c: null, tyres_kpa: null, cabin_c: null, outside_c: null, front_motor_c: null, front_magnet_c: null, front_inverter_c: null, rear_motor_c: null, rear_magnet_c: null, rear_inverter_c: null })).map((g) => g.title), ['Battery']);
});

test('the drive units with their power, the old and the set points', async () => {
  const { pins, listGroups, isOld, setpointOf, OLD_MS } = await import(MODULE);
  // the power only while the page says the car drives (`live`)
  const live = (pair) => (pair ? pair.value : null);
  const driving = pins(full({ rear_motor_kw: w(12.3), front_motor_kw: w(-4) }), { live }).right.find((x) => x.key === 'rm');
  assert.deepEqual(driving.detail.map((d) => d.label ?? d.kind), ['stator', 'magnet', 'inverter', 'power']);
  const parked = pins(full({ rear_motor_kw: w(12.3) }), { live: () => null }).right.find((x) => x.key === 'rm');
  assert.deepEqual(parked.detail.map((d) => d.label), ['stator', 'magnet', 'inverter']);
  // old: more than 10 minutes older than the car's newest value, and a part with no time is not old
  assert.equal(OLD_MS, 600_000);
  assert.deepEqual([isOld(NOW - 600_000, NOW), isOld(NOW - 600_001, NOW), isOld(null, NOW), isOld(NOW, null)], [false, true, false, false]);
  const asleep = pins(full({ battery_c: w(31, NOW - 7_200_000) }), { newest: NOW });
  const bat = asleep.left.find((x) => x.key === 'bat');
  assert.deepEqual([bat.old, asleep.right.find((x) => x.key === 'rm').old], [true, false]);
  // set points: 15 is LO, 28 is HI, the API's words as they are, a number in between itself
  assert.deepEqual([15, 15.5, 21, 27.5, 28, 'LO', 'HI', null, undefined, '', NaN].map((v) => setpointOf(v === null || v === undefined ? v : w(v))),
    [{ text: 'LO' }, { value: 15.5 }, { value: 21 }, { value: 27.5 }, { text: 'HI' }, { text: 'LO' }, { text: 'HI' }, null, null, null, null]);
  const cab = (l, r) => pins(full({ setpoint_left_c: w(l), setpoint_right_c: w(r) }), {}).right.find((x) => x.key === 'cab').detail.find((d) => d.label === 'set').values;
  assert.deepEqual([cab(21, 21), cab(21, 22.5), cab(15, 28)], [[21], [21, 22.5], ['LO', 'HI']]);
});

test('the unit goes at the end of each run of one kind, and before a note', async () => {
  const { withUnits } = await import(MODULE);
  const t = (label, v, extra = {}) => ({ label, values: [v], kind: 'temperature', digits: 0, ...extra });
  assert.deepEqual(withUnits([t('stator', 58), t('magnet', 51), t('inverter', 44)]).map((x) => x.unit), [false, false, true]);
  assert.deepEqual(withUnits([t('stator', 58), { values: [12], kind: 'power' }]).map((x) => x.unit), [true, true], 'two kinds: each has its own');
  assert.deepEqual(withUnits([t('coolest', 29.5, { note: '(sensor 3)' }), t('warmest', 32.5, { note: '(sensor 11)' })]).map((x) => x.unit), [true, true]);
  // text breaks a run and has no unit; a set point that is only a word has none either
  assert.deepEqual(withUnits([t('a', 1), { text: 'brick 3' }, t('b', 2)]).map((x) => [x.kind, x.unit]), [['temperature', true], [null, false], ['temperature', true]]);
  assert.deepEqual(withUnits([{ label: 'set', values: ['LO', 'HI'], kind: 'temperature' }]).map((x) => [x.kind, x.unit]), [[null, false]]);
  assert.deepEqual(withUnits([]), []);
});

test('tyres sit on wheels only when the slots are mapped', async () => {
  const { pins, listGroups } = await import(MODULE);
  const mapped = pins(full(), {});
  const tyres = mapped.all.filter((x) => x.label.endsWith('tyre'));
  assert.deepEqual(tyres.map((x) => [x.key, x.side]), [['fl', 'left'], ['rl', 'left'], ['fr', 'right'], ['rr', 'right']], 'left of the car first');
  assert.deepEqual(tyres.map((x) => x.kind), ['temperature', 'temperature', 'temperature', 'temperature']);
  assert.deepEqual(tyres[0].detail, [{ values: [290], kind: 'pressure' }], 'its pressure under its temperature');
  // a tyre with a pressure and no temperature: the pressure is the main value, with no band
  const kpaOnly = pins(full({ tyres_c: [null, null, null, null] }), {}).all.find((x) => x.key === 'fl');
  assert.deepEqual([kpaOnly.main, kpaOnly.kind, kpaOnly.band], [290, 'pressure', null]);
  // not mapped: the car's slots are in no wheel's order, so no tyre is a part on a corner at all; the list says
  // "Sensor 1" to "Sensor 4" (the car's order) with what each reads
  const slots = full({ tyres_slots_mapped: false });
  assert.deepEqual(pins(slots, {}).all.filter((x) => x.label.endsWith('tyre')), []);
  assert.equal(pins(slots, {}).mapped, false);
  const rows = listGroups(slots).find((g) => g.title === 'Tyres and cabin').rows.filter((r) => r.key.startsWith('tyre-'));
  assert.deepEqual(rows.map((r) => r.label), ['Sensor 1', 'Sensor 2', 'Sensor 3', 'Sensor 4']);
  assert.deepEqual(rows.map((r) => r.items.map((i) => i.values[0])), [[38, 290], [41, 290], [44, 285], [46, 285]]);
  const wheels = listGroups(full()).find((g) => g.title === 'Tyres and cabin').rows.filter((r) => r.key.startsWith('tyre-')).map((r) => r.label);
  assert.deepEqual(wheels, ['Front left', 'Front right', 'Rear left', 'Rear right']);
  // a low tyre carries the shared tyre judgment (how far under its pressure)
  const low = pins(full(), { tyre: { low: [false, false, true, false], against: [290, 290, 290, 290] } }).all.find((x) => x.key === 'rl');
  assert.deepEqual([low.low, low.under], [true, 5]);
  // the list marks a low tyre whether or not the slots are mapped: no pin carries it while they are not, so the list is
  // where the warning stays (tyre judged against the lower axle's pressure then)
  const judged = { low: [false, false, true, false], against: [290, 290, 290, 290] };
  const tyreRows = (n) => listGroups(n, { tyre: judged }).find((g) => g.title === 'Tyres and cabin').rows.filter((r) => r.key.startsWith('tyre-'));
  for (const n of [full(), slots]) {
    const r = tyreRows(n);
    assert.deepEqual(r.map((x) => x.low), [false, false, true, false], JSON.stringify(n.tyres_slots_mapped));
    assert.deepEqual(r.map((x) => x.under), [null, null, 5, null]);
  }
  assert.deepEqual(tyreRows(slots).map((r) => r.label), ['Sensor 1', 'Sensor 2', 'Sensor 3', 'Sensor 4']);
  assert.deepEqual(pins(slots, { tyre: judged }).all.filter((x) => x.low), [], 'no pin: none is on a corner');
  // no judgment given: no row is low
  assert.deepEqual(listGroups(slots).find((g) => g.title === 'Tyres and cabin').rows.filter((r) => r.low), []);
  // a low tyre with no pressure sent (cannot be) has no distance
  assert.equal(listGroups(full({ tyres_kpa: [w(290), w(290), null, w(285)] }), { tyre: judged }).find((g) => g.title === 'Tyres and cabin').rows.find((r) => r.key === 'tyre-rl').under, null);
});

test('the pack is drawn as the layout its brick count picks; any other count is the floor alone', async () => {
  const { packView } = await import(MODULE);
  assert.equal(packView(full()), null, 'no bricks: no pack');
  assert.equal(packView(full({ bricks: { at_ms: NOW, count: 0, v: [] } })), null);
  const p = packView(full({ bricks: brickPack(96, { 37: -0.009, 14: 0.0095 }) }));
  assert.equal(p.kind, 'modules');
  assert.deepEqual(p.modules.map((m) => m.tiles.length), [23, 25, 25, 23]);
  assert.deepEqual(p.modules.map((m) => [m.tiles[0].n, m.tiles[m.tiles.length - 1].n]), [[1, 23], [24, 48], [49, 73], [74, 96]]);
  assert.deepEqual([p.tones.stats.lo.n, p.tones.stats.hi.n], [37, 14]);
  const outlined = p.modules.flatMap((m) => m.tiles).filter((t) => t.min || t.max).map((t) => [t.n, t.min ? 'min' : 'max']);
  assert.deepEqual(outlined.sort((x, y) => x[0] - y[0]), [[14, 'max'], [37, 'min']]);
  for (const [count, sizes] of [[106, [25, 28, 28, 25]], [108, [26, 28, 28, 26]], [110, [22, 22, 22, 22, 22]], [92, [23, 23, 23, 23]]]) {
    const q = packView(full({ bricks: brickPack(count) }));
    assert.equal(q.kind, 'modules', String(count));
    assert.deepEqual(q.modules.map((m) => m.tiles.length), sizes, String(count));
    assert.deepEqual(q.modules.flatMap((m) => m.tiles.map((t) => t.n)).sort((x, y) => x - y), Array.from({ length: count }, (_, i) => i + 1), `${count}: every brick once`);
  }
  // any other size: the floor alone, no tile and no layout guessed
  for (const count of [64, 95, 97, 107, 109, 111]) {
    const q = packView(full({ bricks: brickPack(count) }));
    assert.deepEqual([q.kind, q.modules], ['floor', null], String(count));
    assert.equal(q.tones.tiles.length, count);
  }
  // a brick with no reading is an empty tile, never 0 V
  const gap = packView(full({ bricks: { ...brickPack(96), v: brickPack(96).v.map((x, i) => (i === 4 ? null : x)) } }));
  assert.equal(gap.modules[0].tiles[4].empty, true);
});

test('the bricks lie on the drawing as the pack does: modules side by side, the centre ones longer, 110 across the car', async () => {
  const { packView, PACK_BOX } = await import(MODULE);
  const inside = (r) => r.x >= PACK_BOX.x - 0.01 && r.y >= PACK_BOX.y - 0.01 && r.x + r.width <= PACK_BOX.x + PACK_BOX.width + 0.01 && r.y + r.height <= PACK_BOX.y + PACK_BOX.height + 0.01;
  const pack = (count, orient) => packView(full({ bricks: brickPack(count) }), orient);
  // 96: four equal widths, side by side from the left; the centre two the longest (1854 against 1715 mm), the outer ones centred on them
  const p = pack(96), g = p.modules.map((m) => m.geometry);
  assert.equal(new Set(g.map((x) => x.width.toFixed(3))).size, 1, 'all the same width');
  for (let i = 1; i < 4; i++) assert.ok(g[i].x > g[i - 1].x + g[i - 1].width, 'each module its own column, left to right');
  assert.ok(Math.abs(g[1].height / g[0].height - 1854 / 1715) < 1e-9, 'the centre modules are 1854 / 1715 as long');
  assert.equal(g[1].height, g[2].height);
  assert.ok(g[1].y < g[0].y && g[1].y + g[1].height > g[0].y + g[0].height, 'the centre modules stick out at both ends');
  assert.ok(Math.abs((g[0].y - g[1].y) - ((g[1].y + g[1].height) - (g[0].y + g[0].height))) < 1e-9, 'the outer ones centred lengthwise');
  // a brick is a band across its module, the next one below it
  for (const m of p.modules) {
    m.tiles.forEach((t, i) => {
      assert.ok(inside(t.rect), `brick ${t.n} inside the pack`);
      assert.equal(t.rect.width, m.geometry.width);
      if (i) assert.ok(t.rect.y >= m.tiles[i - 1].rect.y + m.tiles[i - 1].rect.height, 'rows follow each other from the front');
    });
  }
  // 106: the outer modules 25/28 as long as the centre ones; 92: all equal
  const q = pack(106).modules.map((m) => m.geometry);
  assert.ok(Math.abs(q[0].height / q[1].height - 25 / 28) < 1e-9);
  assert.equal(new Set(pack(92).modules.map((m) => m.geometry.height.toFixed(3))).size, 1);
  // 110: five modules stacked front to rear, each as wide as the pack, bricks as thin rows
  const s = pack(110), sg = s.modules.map((m) => m.geometry);
  assert.equal(sg.length, 5);
  for (let i = 1; i < 5; i++) assert.ok(sg[i].y > sg[i - 1].y + sg[i - 1].height, 'front to rear');
  assert.ok(sg.every((x) => x.width > 120 && x.width === sg[0].width), 'each module spans the pack');
  for (const m of s.modules) {
    assert.equal(m.tiles.length, 22);
    assert.ok(m.tiles.every((t) => inside(t.rect) && t.rect.width === m.geometry.width && t.rect.height < 3), 'thin rows running side to side');
  }
  // the numbering follows the orientation: module 1 at the right and brick 1 at the rear
  const r = pack(96, { start: 'rear', order: 'rtl' });
  assert.deepEqual(r.modules.map((m) => m.number), [4, 3, 2, 1]);
  assert.deepEqual(r.modules[3].tiles.map((t) => t.n).slice(0, 2), [23, 22], 'module 1: brick 23 at the front, brick 1 at the rear');
  assert.equal(r.modules[3].tiles[22].n, 1);
  assert.equal(r.modules[3].tiles[22].rect.y > r.modules[3].tiles[0].rect.y, true);
  assert.equal(pack(110, { start: 'front', order: 'rtl' }).modules[0].tiles[0].n, 89, 'rear to front: the first module drawn (the front) is number 5');
});

test('the list says the pack in numbers: the average, the spread, the extremes, the sensors', async () => {
  const { listGroups } = await import(MODULE);
  const g = listGroups(full({ bricks: brickPack(96, { 37: -0.008, 14: 0.008 }) })).find((x) => x.title === 'Battery');
  const by = Object.fromEntries(g.rows.map((r) => [r.key, r]));
  assert.deepEqual(g.rows.map((r) => r.label), ['Average brick', 'Spread', 'Lowest · highest', 'Coolest · warmest', 'Drive inlet']);
  assert.ok(Math.abs(by.avg.items[0].values[0] - 3.9) < 1e-9);
  assert.equal(by.spread.items[0].text, '16 mV');
  assert.equal(by.extremes.items[0].text, 'brick 37 · brick 14');
  assert.deepEqual(by.sensors.items.map((i) => i.values[0]), [29.5, 32.5]);
  assert.equal(by.sensors.title, 'Sensor 3 · Sensor 11');
  assert.equal(by.avg.at, NOW, 'the time the car sent the bricks');
  // one sensor only: its own label; no sensor: no row
  const one = listGroups(full({ bricks: { ...brickPack(96), warmest_c: null } })).find((x) => x.title === 'Battery').rows.find((r) => r.key === 'sensors');
  assert.equal(one.label, 'Coolest');
  const none = listGroups(full({ bricks: { ...brickPack(96), coolest_c: null, warmest_c: null } })).find((x) => x.title === 'Battery').rows.map((r) => r.key);
  assert.ok(!none.includes('sensors'));
  // the cabin row says its set point; a car with none says only the cabin
  const rest = (n) => listGroups(n).find((x) => x.title === 'Tyres and cabin').rows.filter((r) => ['cabin', 'outside'].includes(r.key));
  assert.deepEqual(rest(full()).map((r) => r.label), ['Cabin · set', 'Outside']);
  assert.deepEqual(rest(full({ setpoint_left_c: null, setpoint_right_c: null })).map((r) => r.label), ['Cabin', 'Outside']);
});

test('the ring texture goes over a brick that has a reading only, and stays off the lowest and highest brick’s outline', async () => {
  const { packView, ringRect } = await import(MODULE);
  const full96 = brickPack(96, { 37: -0.008, 14: 0.008 });
  const p = packView(full({ bricks: { ...full96, v: full96.v.map((x, i) => (i === 4 ? null : x)) } }));
  const tiles = p.modules.flatMap((m) => m.tiles);
  const empty = tiles.find((t) => t.empty);
  assert.equal(empty.n, 5);
  assert.equal(ringRect(empty), null, 'a brick with no reading has no rings, as on the Pack card');
  const plain = tiles.find((t) => !t.empty && !t.min && !t.max);
  assert.deepEqual(ringRect(plain), plain.rect, 'a brick with a reading: its own rect');
  const marked = tiles.filter((t) => t.min || t.max);
  assert.ok(marked.length > 0);
  for (const t of marked) {
    const r = ringRect(t);
    assert.ok(r.x > t.rect.x && r.y > t.rect.y && r.x + r.width < t.rect.x + t.rect.width && r.y + r.height < t.rect.y + t.rect.height, `brick ${t.n}: inside its outline`);
    assert.ok(Math.abs(r.x - t.rect.x - 0.8) < 1e-9 && Math.abs(r.width - (t.rect.width - 1.6)) < 1e-9, 'in by half the 1.6 outline');
  }
  assert.equal(tiles.filter((t) => ringRect(t)).length, 95, 'one overlay per brick with a reading');
  assert.equal(ringRect(null), null);
});

test('the lowest and highest brick’s outline is 1.6 wide, and at most half the height of a thin row so the brick’s colour shows', async () => {
  const { packView, outlineWidth } = await import(MODULE);
  const tall = packView(full({ bricks: brickPack(96, { 37: -0.008, 14: 0.008 }) })).modules.flatMap((m) => m.tiles).filter((t) => t.min || t.max);
  assert.ok(tall.length > 0);
  for (const t of tall) assert.equal(outlineWidth(t), 1.6, `brick ${t.n}: a band of the 96 pack keeps the full outline`);
  const across = packView(full({ bricks: brickPack(110, { 57: -0.008, 3: 0.008 }) })).modules.flatMap((m) => m.tiles).filter((t) => t.min || t.max);
  assert.equal(across.length, 2);
  for (const t of across) {
    assert.ok(t.rect.height < 2, `brick ${t.n}: a thin row (${t.rect.height})`);
    assert.ok(Math.abs(outlineWidth(t) - t.rect.height / 2) < 1e-9 && outlineWidth(t) < 1.6, 'half its height at most');
  }
  assert.equal(outlineWidth(null), 1.6);
  assert.equal(outlineWidth({ rect: { height: 0 } }), 1.6);
});
