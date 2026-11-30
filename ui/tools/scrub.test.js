// The arithmetic of the scrollable timeline (core/scrubmath.js): pure, no browser.
// Run: node --test ui/tools/scrub.test.js
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const { pathToFileURL } = require('node:url');

const MATH = pathToFileURL(path.join(__dirname, '..', 'packs', 'instrument', 'web', 'core', 'scrubmath.js')).href;
const MIN = 60000, HOUR = 3600000, DAY = 86400000;
// 2026-11-16 17:30 UTC
const NOW = 1794850200000;
const limits = { bounds: [NOW - 30 * DAY, NOW], minSpan: 5 * MIN, maxSpan: 14 * DAY };

test('zoomAt keeps the time under the pointer where it was', async () => {
  const m = await import(MATH);
  const view = [NOW - 3 * DAY, NOW - 3 * DAY + 4 * HOUR];
  for (const f of [0.5, 0.8, 1.25, 2]) {
    for (const frac of [0, 0.25, 0.5, 0.9]) {
      const anchor = view[0] + frac * (view[1] - view[0]);
      const v = m.zoomAt(view, f, anchor, limits);
      assert.ok(Math.abs((v[1] - v[0]) - (view[1] - view[0]) * f) < 2, `span ${f}`);
      const fracAfter = (anchor - v[0]) / (v[1] - v[0]);
      assert.ok(Math.abs(fracAfter - frac) < 1e-9, `anchor stays at ${frac} for ${f}: ${fracAfter}`);
    }
  }
});

test('the span stays between 5 minutes and the largest span', async () => {
  const m = await import(MATH);
  let v = [NOW - HOUR, NOW];
  for (let i = 0; i < 30; i++) v = m.zoomAt(v, 0.5, v[0] + (v[1] - v[0]) / 2, limits);
  assert.equal(v[1] - v[0], 5 * MIN);
  for (let i = 0; i < 30; i++) v = m.zoomAt(v, 2, v[0] + (v[1] - v[0]) / 2, limits);
  assert.equal(v[1] - v[0], 14 * DAY);
  // a smaller largest span of the caller
  const small = { ...limits, maxSpan: 2 * DAY };
  assert.equal(m.clampView([NOW - 10 * DAY, NOW], small)[1] - m.clampView([NOW - 10 * DAY, NOW], small)[0], 2 * DAY);
  // bounds shorter than the largest span
  const tight = { bounds: [NOW - 3 * DAY, NOW], maxSpan: 14 * DAY };
  const all = m.clampView([NOW - 30 * DAY, NOW], tight);
  assert.deepEqual(all, [NOW - 3 * DAY, NOW]);
  // a span under the shortest is lifted around its centre
  const up = m.clampView([NOW - 2 * MIN - 1000, NOW - 1000], limits);
  assert.equal(up[1] - up[0], 5 * MIN);
});

test('the view never leaves the bounds', async () => {
  const m = await import(MATH);
  const late = m.panBy([NOW - HOUR, NOW], 5 * HOUR, limits);
  assert.deepEqual(late, [NOW - HOUR, NOW]);
  const early = m.panBy([NOW - 30 * DAY, NOW - 30 * DAY + HOUR], -DAY, limits);
  assert.deepEqual(early, [NOW - 30 * DAY, NOW - 30 * DAY + HOUR]);
  const mid = m.panBy([NOW - 6 * HOUR, NOW - 5 * HOUR], 2 * HOUR, limits);
  assert.deepEqual(mid, [NOW - 4 * HOUR, NOW - 3 * HOUR]);
  // zooming out at the edge slides the view in
  const z = m.zoomAt([NOW - HOUR, NOW], 4, NOW, limits);
  assert.equal(z[1], NOW);
  assert.equal(z[1] - z[0], 4 * HOUR);
  // junk comes back as a view
  const j = m.clampView([NaN, NaN], limits);
  assert.ok(j[1] > j[0] && j[1] <= NOW);
  // without bounds the view may go anywhere
  assert.deepEqual(m.panBy([0, HOUR], -DAY, { maxSpan: DAY }), [-DAY, -DAY + HOUR]);
});

test('pinch: the time under the middle of the fingers follows them, and the span follows their distance', async () => {
  const m = await import(MATH);
  const view = [NOW - 8 * HOUR, NOW - 4 * HOUR];
  const W = 400;
  // fingers 100 px apart around x 200 spread to 200 px apart around x 200: zoom in by 2 about the middle
  const v = m.pinchView(view, [150, 250], [100, 300], W, limits);
  assert.ok(Math.abs((v[1] - v[0]) - 2 * HOUR) < 2);
  assert.ok(Math.abs(v[0] + (v[1] - v[0]) / 2 - (view[0] + (view[1] - view[0]) / 2)) < 2);
  // the middle moves 80 px to the right at the same distance: a pan, the time moves with the fingers
  const pan = m.pinchView(view, [150, 250], [230, 330], W, limits);
  assert.ok(Math.abs((pan[1] - pan[0]) - 4 * HOUR) < 2);
  assert.ok(Math.abs(pan[0] - (view[0] - (80 / W) * 4 * HOUR)) < 2);
  // time under the start middle (x 200) is under the new middle (x 280)
  const tUnder = view[0] + (200 / W) * 4 * HOUR;
  assert.ok(Math.abs(pan[0] + (280 / W) * (pan[1] - pan[0]) - tUnder) < 2);
  // pinching in zooms out, within the limits
  const out = m.pinchView(view, [100, 300], [190, 210], W, limits);
  assert.ok(out[1] - out[0] > 4 * HOUR);
  const huge = m.pinchView(view, [100, 300], [199, 201].map((x) => x), W, limits);
  assert.ok(huge[1] - huge[0] <= 14 * DAY);
  // fingers almost together count as one: no zoom
  const one = m.pinchView(view, [200, 204], [100, 104], W, limits);
  assert.equal(Math.round(one[1] - one[0]), 4 * HOUR);
});

test('ticks fall on whole minutes and hours of the zone, and on its midnights for days', async () => {
  const m = await import(MATH);
  // Chicago is UTC-6 in November: 17:30Z is 11:30
  const tz = 'America/Chicago';
  const t = m.ticks(NOW - 3 * HOUR, NOW, tz, 6);
  assert.ok(t.length >= 3 && t.length <= 6, `${t.length} ticks`);
  for (const x of t) assert.equal((((x.t - 6 * HOUR) % (HOUR / 2)) + HOUR / 2) % (HOUR / 2), 0, 'on the half hour of Chicago');
  assert.ok(t.every((x) => /\d/.test(x.label)));
  // a zone with a half-hour offset: the ticks sit on its whole hours
  const ind = m.ticks(NOW - 6 * HOUR, NOW, 'Asia/Kolkata', 5);
  for (const x of ind) assert.equal((((x.t + 5.5 * HOUR) % HOUR) + HOUR) % HOUR, 0);
  // a span of days: local midnights
  const d = m.ticks(NOW - 5 * DAY, NOW, tz, 6);
  assert.ok(d.length >= 2);
  for (const x of d) {
    assert.equal((((x.t - 6 * HOUR) % DAY) + DAY) % DAY, 0, 'midnight of Chicago');
    assert.ok(x.major);
  }
  // the step grows with the span
  assert.equal(m.tickStep(30 * MIN, 8) <= 5 * MIN, true);
  assert.ok(m.tickStep(14 * DAY, 8) >= 2 * DAY);
  // an empty span has no ticks
  assert.deepEqual(m.ticks(NOW, NOW, tz, 5), []);
  // over midnight the day shows as a date
  const night = m.ticks(Date.UTC(2026, 10, 16, 20), Date.UTC(2026, 10, 17, 8), 'UTC', 6);
  const mid = night.find((x) => x.t === Date.UTC(2026, 10, 17));
  assert.ok(mid && mid.major && /Nov/.test(mid.label), mid && mid.label);
});

test('nice y ranges', async () => {
  const m = await import(MATH);
  const r = m.niceRange(12.3, 87.9, 4);
  assert.ok(r.lo <= 12.3 && r.hi >= 87.9 && r.ticks.length <= 5 && r.ticks[0] === r.lo && r.ticks.at(-1) === r.hi);
  const flat = m.niceRange(5, 5, 3);
  assert.ok(flat.lo < 5 && flat.hi > 5);
  assert.equal(m.niceRange(NaN, 3), null);
  assert.deepEqual(m.niceRange(0, 100, 6).ticks, [0, 20, 40, 60, 80, 100]);
});

test('band segments come from the change points, with a gap where the value is null', async () => {
  const m = await import(MATH);
  const ch = [
    { t_ms: 1000, value: 0, name: 'STANDBY' },
    { t_ms: 5000, value: 1, name: 'DRIVE' },
    { t_ms: 8000, value: null, name: null },
    { t_ms: 12000, value: 3, name: 'CHARGE' },
    { t_ms: 15000, value: null, name: null },
  ];
  const all = m.bandSegments(ch, 0, 20000);
  assert.deepEqual(all, [
    { a: 1000, b: 5000, value: 0, name: 'STANDBY' },
    { a: 5000, b: 8000, value: 1, name: 'DRIVE' },
    { a: 12000, b: 15000, value: 3, name: 'CHARGE' },
  ]);
  // clipped to the view
  const clip = m.bandSegments(ch, 6000, 13000);
  assert.deepEqual(clip.map((s) => [s.a, s.b, s.value]), [[6000, 8000, 1], [12000, 13000, 3]]);
  // a last change with a value lasts until the end given
  assert.deepEqual(m.bandSegments([{ t_ms: 100, value: 2, name: 'SUPPORT' }], 0, 1000, 600).map((s) => [s.a, s.b]), [[100, 600]]);
  assert.deepEqual(m.bandSegments([], 0, 10), []);
  // what was in force at a time
  assert.equal(m.valueAt(ch, 500), null);
  assert.equal(m.valueAt(ch, 1000).name, 'STANDBY');
  assert.equal(m.valueAt(ch, 7999).name, 'DRIVE');
  assert.equal(m.valueAt(ch, 9000), null);
  assert.equal(m.valueAt(ch, 14999).name, 'CHARGE');
  assert.equal(m.valueAt(ch, 16000), null);
  // quiet colour for zero, a stable slot otherwise
  assert.equal(m.paletteIndex(0), 7);
  assert.equal(m.paletteIndex(1), m.paletteIndex(1));
  assert.notEqual(m.paletteIndex(1), m.paletteIndex(2));
  assert.ok([...Array(20).keys()].every((n) => m.paletteIndex(n) >= 0 && m.paletteIndex(n) < 8));
});

test('reducing buckets to pixels keeps a spike of one bucket', async () => {
  const m = await import(MATH);
  const n = 10000, bucket = 1000, from = 0;
  const t_ms = Array.from({ length: n }, (_, i) => from + i * bucket);
  const values = new Array(n).fill(10);
  const min = new Array(n).fill(10), max = new Array(n).fill(10);
  values[4321] = 10; max[4321] = 500; min[4321] = 2; // one bucket whose own extremes are far out
  const d = { t_ms, values, min, max, bucket_ms: bucket };
  const r = m.reduceSeries(d, 0, n * bucket, 400); // 25 buckets per pixel column
  assert.ok(r.x.length <= 401);
  assert.equal(Math.max(...r.max), 500);
  assert.equal(Math.min(...r.min), 2);
  const spike = r.max.indexOf(500);
  assert.equal(Math.floor(r.x[spike]), Math.floor(4321 / 25));
  // the mean of the columns is untouched elsewhere
  assert.equal(r.mean[0], 10);
  // zoomed in so that a bucket is wider than a pixel: one entry per bucket
  const z = m.reduceSeries(d, 4300 * bucket, 4340 * bucket, 400);
  assert.ok(z.x.length >= 40 && z.x.length <= 42, `${z.x.length}`);
  assert.equal(Math.max(...z.max), 500);
  // x is in px from the left of the view, at the middle of the bucket
  const i = z.max.indexOf(500);
  assert.ok(Math.abs(z.x[i] - (4321 * bucket + bucket / 2 - 4300 * bucket) * (400 / (40 * bucket))) < 1e-6);
});

test('reducing: gaps and nulls break the line, and an empty input is empty', async () => {
  const m = await import(MATH);
  const t_ms = [0, 1000, 2000, 3000, 4000, 5000];
  const d = { t_ms, values: [1, 2, null, null, 5, 6], bucket_ms: 1000 };
  const r = m.reduceSeries(d, 0, 6000, 600); // 100 px per bucket
  assert.deepEqual(r.mean, [1, 2, null, null, 5, 6]);
  assert.deepEqual(r.min, [1, 2, null, null, 5, 6]); // no min or max given: the mean
  // thin buckets with an empty stretch between: a null entry marks the break
  const t2 = Array.from({ length: 1200 }, (_, i) => i * 1000);
  const v2 = t2.map((t) => (t >= 400000 && t < 800000 ? null : 3));
  const c = m.reduceSeries({ t_ms: t2, values: v2, bucket_ms: 1000 }, 0, 1200000, 120);
  assert.ok(c.mean.includes(null));
  const at = c.mean.indexOf(null);
  assert.ok(c.x[at] > 39 && c.x[at] < 81);
  assert.deepEqual(m.reduceSeries(null, 0, 10, 10).x, []);
  assert.deepEqual(m.reduceSeries({ t_ms: [], values: [] }, 0, 10, 10).x, []);
  // the bucket holding a time
  assert.deepEqual(m.sampleAt(d, 1500), { mean: 2, min: 2, max: 2, t0: 1000, t1: 2000 });
  assert.equal(m.sampleAt(d, 2500), null);
  assert.equal(m.sampleAt(d, 99000), null);
});
