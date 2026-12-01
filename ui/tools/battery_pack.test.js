// The figures behind the Battery page's Pack card (ui/packs/instrument/web/pages/battery-pack-math.js): the layout of
// the pack's bricks (picked by their count, numbered by the car's choice), their average, spread and extremes, the colour scale and when the map is current.
// Run: node --test ui/tools/battery_pack.test.js. Needs no browser.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { pathToFileURL } = require('url');

const MODULE_PATH = path.join(path.dirname(__dirname), 'packs', 'instrument', 'web', 'pages', 'battery-pack-math.js');
const MODULE = pathToFileURL(MODULE_PATH).href;

const sizes = (l) => l.modules.map((m) => m.n);
const run = (l) => l.modules.map((m) => [Math.min(...m.bricks), Math.max(...m.bricks)]);

test('the layout is picked by the brick count: 96, 106, 108, 110 and 92 are known, any other count is a plain grid', async () => {
  const { packLayout, LAYOUTS } = await import(MODULE);
  const l = packLayout(96);
  assert.equal(l.kind, 'modules');
  assert.deepEqual(sizes(l), [23, 25, 25, 23], 'four modules, the centre two longer');
  assert.deepEqual(run(l), [[1, 23], [24, 48], [49, 73], [74, 96]]);
  assert.equal(l.across, false);
  assert.equal(l.level, 'high');
  assert.equal(l.mark, null);
  assert.deepEqual(l.modules.map((m) => m.len), [1715, 1854, 1854, 1715], 'the module lengths in mm');
  assert.deepEqual(l.modules.flatMap((m) => m.bricks), Array.from({ length: 96 }, (_, i) => i + 1), 'every brick once, in order');
  const l106 = packLayout(106);
  assert.deepEqual(sizes(l106), [25, 28, 28, 25]);
  assert.deepEqual([l106.level, l106.mark, l106.cells], ['high', null, 'slab']);
  assert.ok(Math.abs(l106.modules[0].len / l106.modules[1].len - 25 / 28) < 1e-12, 'the outer modules 25/28 as long');
  const l108 = packLayout(108);
  assert.deepEqual(sizes(l108), [26, 28, 28, 26]);
  assert.deepEqual([l108.level, l108.mark], ['low', 'probable']);
  const l110 = packLayout(110);
  assert.deepEqual(sizes(l110), [22, 22, 22, 22, 22]);
  assert.equal(l110.across, true, 'five modules lying across the car, front to rear');
  assert.equal(l110.level, 'medium');
  assert.deepEqual(run(l110), [[1, 22], [23, 44], [45, 66], [67, 88], [89, 110]]);
  const l92 = packLayout(92);
  assert.deepEqual(sizes(l92), [23, 23, 23, 23]);
  assert.deepEqual([l92.level, l92.mark], ['low', 'estimated']);
  assert.equal(new Set(l92.modules.map((m) => m.len)).size, 1, 'four equal strips');
  for (const [count, spec] of Object.entries(LAYOUTS)) assert.equal(spec.sizes.reduce((x, y) => x + y, 0), Number(count), `${count}: the modules hold every brick`);
  for (const n of [0, 1, 64, 95, 97, 107, 109, 111]) assert.deepEqual(packLayout(n), { kind: 'sequence', n }, String(n));
});

test('numbering: modules 1 to N left to right with brick 1 at the front by default, each choice flips its own direction', async () => {
  const { packLayout, normalizeOrient, DEFAULT_ORIENT } = await import(MODULE);
  assert.deepEqual(DEFAULT_ORIENT, { start: 'front', order: 'ltr' });
  assert.deepEqual(packLayout(96), packLayout(96, DEFAULT_ORIENT));
  const d = packLayout(96);
  assert.deepEqual(d.modules.map((m) => m.number), [1, 2, 3, 4]);
  assert.deepEqual(d.modules[1].bricks.slice(0, 3), [24, 25, 26], 'brick 1 of a module at the front (the top of the column)');
  // brick 1 at the rear: each module is the same bricks the other way up; the modules keep their numbers and places
  const rear = packLayout(96, { start: 'rear', order: 'ltr' });
  assert.deepEqual(rear.modules.map((m) => m.number), [1, 2, 3, 4]);
  assert.deepEqual(rear.modules[1].bricks.slice(0, 3), [48, 47, 46]);
  assert.deepEqual(rear.modules[1].bricks.slice(-1), [24]);
  assert.deepEqual(run(rear), run(d));
  // modules numbered right to left: the left module is the fourth, its bricks 74 to 96; the bricks stay consecutive through the modules by number
  const rtl = packLayout(96, { start: 'front', order: 'rtl' });
  assert.deepEqual(rtl.modules.map((m) => m.number), [4, 3, 2, 1]);
  assert.deepEqual(run(rtl), [[74, 96], [49, 73], [24, 48], [1, 23]]);
  assert.deepEqual(rtl.modules[3].bricks.slice(0, 2), [1, 2]);
  assert.deepEqual(sizes(rtl), [23, 25, 25, 23], 'the shapes stay where they are');
  // both flipped
  const both = packLayout(96, { start: 'rear', order: 'rtl' });
  assert.deepEqual(both.modules[0].bricks.slice(0, 2), [96, 95]);
  assert.deepEqual(both.modules[3].bricks.slice(0, 2), [23, 22]);
  // the pack lying across: modules numbered front to rear, or rear to front
  const across = packLayout(110, { start: 'front', order: 'rtl' });
  assert.deepEqual(across.modules.map((m) => m.number), [5, 4, 3, 2, 1]);
  assert.deepEqual(across.modules[0].bricks.slice(0, 2), [89, 90]);
  // every orientation holds every brick exactly once
  for (const count of [96, 106, 108, 110, 92]) {
    for (const start of ['front', 'rear']) {
      for (const order of ['ltr', 'rtl']) {
        const l = packLayout(count, { start, order });
        assert.deepEqual(l.modules.flatMap((m) => m.bricks).sort((a, b) => a - b), Array.from({ length: count }, (_, i) => i + 1), `${count} ${start} ${order}`);
        assert.deepEqual(l.orient, { start, order });
      }
    }
  }
  // anything else is taken as the default
  assert.deepEqual(normalizeOrient(null), DEFAULT_ORIENT);
  assert.deepEqual(normalizeOrient({ start: 'left', order: 'x' }), DEFAULT_ORIENT);
  assert.deepEqual(normalizeOrient({ start: 'rear', order: 'rtl', extra: 1 }), { start: 'rear', order: 'rtl' });
});

test('the card note says that Tesla does not publish brick 1, which layout, how sure, and that the numbers are the car’s own', async () => {
  const { packLayout, packNote, orientWords } = await import(MODULE);
  const n96 = packNote(packLayout(96));
  assert.match(n96, /Tesla does not publish where brick 1 is/);
  assert.match(n96, /Model 3 and Model Y 2170 pack, 4 modules of 23 and 25 bricks/);
  assert.match(n96, /How sure: high for a Model 3, medium for a Model Y\./);
  assert.match(n96, /modules numbered left to right, brick 1 at the front of each module/);
  assert.match(n96, /The brick numbers on the tiles are always the car’s own\./);
  assert.match(packNote(packLayout(96, { start: 'rear', order: 'rtl' })), /modules numbered right to left, brick 1 at the rear/);
  assert.match(packNote(packLayout(106)), /How sure: high\./);
  assert.match(packNote(packLayout(108)), /Probable layout: .*How sure: low, from a single report\./);
  assert.match(packNote(packLayout(92)), /Estimated layout: .*How sure: low\./);
  assert.match(packNote(packLayout(110)), /5 modules of 22 bricks\. How sure: medium for a Model S, low for a Model X\./);
  const unknown = packNote(packLayout(64));
  assert.match(unknown, /Layout not published for this pack \(64 bricks\)/);
  assert.match(unknown, /always the car’s own/);
  assert.doesNotMatch(unknown, /How sure/);
  // the words of the choices: the pack lying across is numbered front to rear, not left to right
  assert.equal(orientWords(packLayout(96)).order.ltr, 'Left to right');
  assert.equal(orientWords(packLayout(96)).order.rtl, 'Right to left');
  assert.equal(orientWords(packLayout(110)).order.ltr, 'Front to rear');
  assert.equal(orientWords(packLayout(110)).order.rtl, 'Rear to front');
  assert.equal(orientWords(packLayout(96)).start.label, 'Brick 1 at');
});

test('the choice of numbering is kept per car in this browser only, and a broken store gives the default', async () => {
  const store = {};
  const real = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: { getItem: (k) => (k in store ? store[k] : null), setItem: (k, v) => { store[k] = String(v); }, removeItem: (k) => { delete store[k]; } } });
  try {
    const { loadOrient, saveOrient } = await import(pathToFileURL(path.join(path.dirname(MODULE_PATH), 'pack-orient.js')).href);
    assert.deepEqual(loadOrient('c1'), { start: 'front', order: 'ltr' }, 'nothing chosen: the default');
    assert.deepEqual(saveOrient('c1', { start: 'rear', order: 'rtl' }), { start: 'rear', order: 'rtl' });
    assert.deepEqual(loadOrient('c1'), { start: 'rear', order: 'rtl' });
    assert.deepEqual(loadOrient('c2'), { start: 'front', order: 'ltr' }, 'another car keeps its own');
    assert.deepEqual(Object.keys(store), ['sentrymate.pack-orient.c1'], 'one key per car, nothing about another');
    assert.deepEqual(JSON.parse(store['sentrymate.pack-orient.c1']), { start: 'rear', order: 'rtl' });
    store['sentrymate.pack-orient.c4'] = 'not json';
    assert.deepEqual(loadOrient('c4'), { start: 'front', order: 'ltr' });
    store['sentrymate.pack-orient.c3'] = JSON.stringify({ start: 'sideways', order: 7 });
    assert.deepEqual(loadOrient('c3'), { start: 'front', order: 'ltr' }, 'a value no choice gives is the default');
    // storage that throws (a private window): the choice lasts for the page
    Object.defineProperty(globalThis, 'localStorage', { configurable: true, get() { throw new Error('blocked'); } });
    assert.deepEqual(saveOrient('c5', { start: 'rear' }), { start: 'rear', order: 'ltr' });
    assert.deepEqual(loadOrient('c5'), { start: 'rear', order: 'ltr' });
  } finally {
    if (real) Object.defineProperty(globalThis, 'localStorage', real); else delete globalThis.localStorage;
  }
});

test('a choice storage could not keep wins over the older one it still has, and a lost car or a sign-out forgets the choice', async () => {
  const store = {};
  let full = false;
  const real = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: {
    getItem: (k) => (k in store ? store[k] : null),
    setItem: (k, v) => { if (full) throw new Error('QuotaExceededError'); store[k] = String(v); },
    removeItem: (k) => { delete store[k]; },
    key: (i) => Object.keys(store)[i] ?? null,
    get length() { return Object.keys(store).length; },
  } });
  try {
    const { loadOrient, saveOrient, forgetOrient } = await import(pathToFileURL(path.join(path.dirname(MODULE_PATH), 'pack-orient.js')).href);
    const { forgetAllOrients } = await import(pathToFileURL(path.join(path.dirname(MODULE_PATH), '..', 'shared', 'orientstore.js')).href);
    saveOrient('f1', { start: 'rear', order: 'rtl' });
    full = true; // storage at its quota: reads work, writes throw
    assert.deepEqual(saveOrient('f1', { start: 'front', order: 'rtl' }), { start: 'front', order: 'rtl' });
    assert.deepEqual(loadOrient('f1'), { start: 'front', order: 'rtl' }, 'the choice just made, not the stored older one: the card and the view agree');
    assert.deepEqual(JSON.parse(store['sentrymate.pack-orient.f1']), { start: 'rear', order: 'rtl' }, 'storage kept the old one');
    full = false; // room again: the next choice is stored and storage is the truth
    saveOrient('f1', { start: 'rear', order: 'ltr' });
    assert.deepEqual(loadOrient('f1'), { start: 'rear', order: 'ltr' });
    assert.deepEqual(JSON.parse(store['sentrymate.pack-orient.f1']), { start: 'rear', order: 'ltr' });
    // a car the account loses: its key and its memory go, another car's stay
    saveOrient('f2', { start: 'rear', order: 'ltr' });
    full = true;
    saveOrient('f3', { start: 'rear', order: 'rtl' }); // held in memory only
    full = false;
    forgetOrient('f1');
    forgetOrient('f3');
    assert.deepEqual(Object.keys(store), ['sentrymate.pack-orient.f2']);
    assert.deepEqual(loadOrient('f1'), { start: 'front', order: 'ltr' });
    assert.deepEqual(loadOrient('f3'), { start: 'front', order: 'ltr' }, 'the memory of it is gone too');
    assert.deepEqual(loadOrient('f2'), { start: 'rear', order: 'ltr' });
    // a sign-out: every car's, and nothing else in storage
    store['sentrymate.signed-in'] = '1';
    full = true;
    saveOrient('f4', { start: 'rear', order: 'rtl' });
    full = false;
    forgetAllOrients();
    assert.deepEqual(Object.keys(store), ['sentrymate.signed-in']);
    assert.deepEqual(loadOrient('f2'), { start: 'front', order: 'ltr' });
    assert.deepEqual(loadOrient('f4'), { start: 'front', order: 'ltr' });
  } finally {
    if (real) Object.defineProperty(globalThis, 'localStorage', real); else delete globalThis.localStorage;
  }
});

test('the average, the lowest and the highest brick skip bricks with no reading; a tie goes to the lowest number', async () => {
  const { brickStats } = await import(MODULE);
  const s = brickStats([3.9, null, 3.91, 3.89, null, 3.89, 3.91]);
  assert.equal(s.readings, 5);
  assert.ok(Math.abs(s.avg - 3.9) < 1e-12, String(s.avg));
  assert.deepEqual(s.lo, { n: 4, v: 3.89 }, 'brick 4 before brick 6');
  assert.deepEqual(s.hi, { n: 3, v: 3.91 }, 'brick 3 before brick 7');
  assert.ok(Math.abs(s.spreadMv - 20) < 1e-9, String(s.spreadMv));
  // one reading: no spread; none: nothing at all, and a zero or negative figure is no reading
  assert.deepEqual(brickStats([null, 3.9]), { avg: 3.9, lo: { n: 2, v: 3.9 }, hi: { n: 2, v: 3.9 }, readings: 1, spreadMv: null });
  assert.deepEqual(brickStats([null, 0, -1, NaN]), { avg: null, lo: null, hi: null, readings: 0, spreadMv: null });
  assert.deepEqual(brickStats(null), { avg: null, lo: null, hi: null, readings: 0, spreadMv: null });
});

test('the colour scale is at least 10 mV and grows in steps of 5 mV; under 1 mV is neutral', async () => {
  const { brickStats, scaleOf, toneOf } = await import(MODULE);
  assert.equal(scaleOf(brickStats([3.9, 3.9005, 3.8995])), 10, 'the 10 mV floor');
  assert.equal(scaleOf(brickStats([null, null])), 10, 'no reading');
  // 12 mV below the average rounds up to 15; exactly 10 stays 10
  assert.equal(scaleOf({ avg: 3.9, lo: { n: 1, v: 3.888 }, hi: { n: 2, v: 3.901 } }), 15);
  assert.equal(scaleOf({ avg: 3.9, lo: { n: 1, v: 3.89 }, hi: { n: 2, v: 3.9 } }), 10);
  assert.deepEqual(toneOf(0.4, 10), { side: null, k: 0 });
  assert.deepEqual(toneOf(-0.99, 10), { side: null, k: 0 });
  assert.deepEqual(toneOf(1, 10), { side: 'hi', k: 0.1 });
  assert.deepEqual(toneOf(-5, 10), { side: 'lo', k: 0.5 });
  assert.deepEqual(toneOf(-30, 10), { side: 'lo', k: 1 }, 'never past the end of the scale');
  assert.deepEqual(toneOf(NaN, 10), { side: null, k: 0 });
});

test('the map is current unless the Now is stale, the car is asleep, or the bricks were sent over 5 minutes ago', async () => {
  const { packFresh, PACK_STALE_MS, mvText } = await import(MODULE);
  const NOW = 1_800_000_000_000;
  const now = (over = {}, at = NOW - 60_000) => ({ state: 'parked', stale: false, bricks: { at_ms: at, count: 2, v: [3.9, 3.9] }, ...over });
  assert.equal(PACK_STALE_MS, 300_000);
  assert.equal(packFresh(now(), NOW), true);
  assert.equal(packFresh(now({}, NOW - 300_000), NOW), true, 'exactly 5 minutes is still current');
  assert.equal(packFresh(now({}, NOW - 300_001), NOW), false);
  assert.equal(packFresh(now({ stale: true }), NOW), false);
  assert.equal(packFresh(now({ state: 'asleep' }), NOW), false, 'asleep: the last it sent');
  assert.equal(packFresh(now({ bricks: null }), NOW), false);
  assert.equal(packFresh(null, NOW), false);
  assert.equal(mvText(1.2), '+1 mV');
  assert.equal(mvText(-3.4), '−3 mV');
  assert.equal(mvText(0.4), '0 mV');
  assert.equal(mvText(-0.4), '0 mV');
});

test('brickTones matches the old tile rules: the card and the Overview draw each brick the same way', async () => {
  const { brickTones, brickStats, scaleOf, toneOf } = await import(MODULE);
  // about 3.9 V: brick 1 the lowest (12 mV under 3.9 V), brick 4 with no reading, brick 6 the highest (12 mV over), the rest between
  const v = [3.888, 3.9, 3.904, null, 3.9004, 3.912];
  const t = brickTones({ count: 6, v });
  const stats = brickStats(v), scale = scaleOf(stats);
  assert.deepEqual(t.stats, stats);
  assert.equal(t.scale, scale);
  assert.equal(t.tiles.length, 6);
  t.tiles.forEach((tile, i) => {
    assert.equal(tile.n, i + 1);
    if (v[i] == null) { assert.deepEqual(tile, { n: i + 1, x: null, dMv: null, side: null, k: null, min: false, max: false, empty: true }); return; }
    const d = (v[i] - stats.avg) * 1000, tone = toneOf(d, scale);
    assert.equal(tile.x, v[i]);
    assert.ok(Math.abs(tile.dMv - d) < 1e-9);
    assert.equal(tile.side, tone.side);
    assert.equal(tile.k, tone.side ? tone.k : null);
    assert.equal(tile.empty, false);
  });
  // the lowest and the highest are outlined only when the pack has a spread
  assert.deepEqual(t.tiles.filter((x) => x.min).map((x) => x.n), [1]);
  assert.deepEqual(t.tiles.filter((x) => x.max).map((x) => x.n), [6]);
  const flat = brickTones({ count: 3, v: [3.9, 3.9, 3.9] });
  assert.ok(flat.tiles.every((x) => !x.min && !x.max && x.side === null && x.k === null), 'no spread: nothing outlined, nothing coloured');
  const one = brickTones({ count: 2, v: [null, 3.9] });
  assert.ok(!one.tiles[1].min && !one.tiles[1].max, 'one reading: no spread');
  // the pack's size is its count, not the length of what was sent; no bricks at all is no tile
  assert.equal(brickTones({ count: 4, v: [3.9] }).tiles.length, 4);
  assert.equal(brickTones({ count: 4, v: [3.9] }).tiles[3].empty, true);
  assert.deepEqual(brickTones(null).tiles, []);
  assert.deepEqual(brickTones({ v: [3.9, 3.91] }).tiles.map((x) => x.n), [1, 2], 'no count: as many as sent');
});

test('the arrows go the way the map is drawn: the drawn order is the numbering’s, whatever the choices', async () => {
  const { packLayout, drawnOrder, arrowTarget } = await import(MODULE);
  const seq = (n) => Array.from({ length: n }, (_, i) => i + 1);
  // the default numbering is drawn 1 to N, so the arrows step by the brick number as before
  const d = drawnOrder(packLayout(96));
  assert.deepEqual(d, seq(96));
  assert.equal(arrowTarget(d, 10, 'ArrowDown'), 11);
  assert.equal(arrowTarget(d, 10, 'ArrowRight'), 11);
  assert.equal(arrowTarget(d, 10, 'ArrowUp'), 9);
  assert.equal(arrowTarget(d, 10, 'ArrowLeft'), 9);
  assert.equal(arrowTarget(d, 23, 'ArrowDown'), 24, 'the end of a module goes on to the next module');
  assert.equal(arrowTarget(d, 50, 'Home'), 1);
  assert.equal(arrowTarget(d, 50, 'End'), 96);
  assert.equal(arrowTarget(d, 1, 'ArrowUp'), null, 'nothing before the first');
  assert.equal(arrowTarget(d, 96, 'ArrowDown'), null, 'nothing after the last');
  // brick 1 at the rear: each module is drawn highest first, so Down (the next one drawn, lower on the map) is the lower number
  const rear = drawnOrder(packLayout(96, { start: 'rear', order: 'ltr' }));
  assert.deepEqual(rear.slice(0, 3), [23, 22, 21]);
  assert.equal(arrowTarget(rear, 10, 'ArrowDown'), 9, 'drawn below brick 10 is brick 9');
  assert.equal(arrowTarget(rear, 10, 'ArrowUp'), 11, 'drawn above brick 10 is brick 11');
  assert.equal(arrowTarget(rear, 1, 'ArrowDown'), 48, 'the bottom of module 1 goes on to the top of module 2, which is drawn to its right');
  assert.equal(arrowTarget(rear, 23, 'ArrowUp'), null, 'the top of the first module drawn');
  assert.equal(arrowTarget(rear, 60, 'Home'), 23, 'Home is the first brick drawn');
  assert.equal(arrowTarget(rear, 60, 'End'), 74, 'End is the last brick drawn');
  // modules numbered right to left: Right from the last brick of a module reaches the module drawn on its right (the lower number)
  const rtl = drawnOrder(packLayout(96, { start: 'front', order: 'rtl' }));
  assert.deepEqual(rtl.slice(0, 2), [74, 75], 'module 4 is drawn first, at the left');
  assert.equal(arrowTarget(rtl, 96, 'ArrowRight'), 49, 'the right of module 4 is module 3, whose first brick is 49');
  assert.equal(arrowTarget(rtl, 49, 'ArrowLeft'), 96);
  // every brick is reached once by stepping forward through any numbering, and back again
  for (const o of [{ start: 'rear', order: 'rtl' }, { start: 'rear', order: 'ltr' }, { start: 'front', order: 'rtl' }]) {
    for (const count of [96, 106, 108, 110, 92]) {
      const order = drawnOrder(packLayout(count, o)), seen = [order[0]];
      for (let n = arrowTarget(order, order[0], 'ArrowDown'); n != null; n = arrowTarget(order, n, 'ArrowDown')) seen.push(n);
      assert.deepEqual(seen, order, `${count} ${JSON.stringify(o)}`);
      assert.deepEqual([...order].sort((a, b) => a - b), seq(count), 'each brick once');
    }
  }
  // a pack with no published layout is the plain grid in series order; other keys and bricks that are not there do nothing
  assert.deepEqual(drawnOrder(packLayout(64)), seq(64));
  assert.equal(arrowTarget(d, 10, 'a'), null);
  assert.equal(arrowTarget(d, 200, 'ArrowDown'), null);
  assert.deepEqual(drawnOrder(null), []);
});
