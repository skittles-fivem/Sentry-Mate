// The figures behind the Battery page's Pack card (ui/packs/instrument/web/pages/battery-pack-math.js): the layout of
// the pack's bricks, their average, spread and extremes, the colour scale and when the map is current.
// Run: node --test ui/tools/battery_pack.test.js. Needs no browser.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { pathToFileURL } = require('url');

const MODULE = pathToFileURL(path.join(path.dirname(__dirname), 'packs', 'instrument', 'web', 'pages', 'battery-pack-math.js')).href;

test('96 bricks are four modules of 25, 23, 25 and 23 in series order; any other pack is one plain sequence', async () => {
  const { packLayout } = await import(MODULE);
  const l = packLayout(96);
  assert.equal(l.kind, 'strips');
  assert.deepEqual(l.strips.map((s) => s.length), [25, 23, 25, 23]);
  assert.deepEqual(l.strips.map((s) => [s[0], s[s.length - 1]]), [[1, 25], [26, 48], [49, 73], [74, 96]]);
  assert.deepEqual(l.strips.flat(), Array.from({ length: 96 }, (_, i) => i + 1), 'every brick once, in order');
  for (const n of [0, 1, 95, 97, 106, 108]) assert.deepEqual(packLayout(n), { kind: 'sequence', n }, String(n));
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
