// Tests for rehome.js: an import's moved rows and the rows that wait for a car, in words.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import * as R from '../rehome.js';

const job = {
  moves: [
    { kind: 'rehomed', to_car: 'c2', to_name: 'Maple', rows: 1000 },
    { kind: 'rehomed', to_car: 'c2', to_name: 'Maple', rows: 840 },
    { kind: 'rehomed', to_car: null, hold: 'h1', rows: 620 },
  ],
  needs_car: [{ hold: 'h1', status: 'waiting', rows: 620 }, { hold: 'h2', status: 'ignored', rows: 40 }, { hold: 'h3', status: 'assigned', rows: 9 }],
};

test('one line per import: moved to a car, waiting, left aside', () => {
  assert.equal(R.moveSummary(job), '1840 rows moved to Maple; 620 rows need a car; 40 rows left aside');
  assert.equal(R.moveSummary({ moves: [], needs_car: [] }), '');
  assert.equal(R.moveSummary(null), '');
  assert.equal(R.moveSummary({ moves: [{ to_car: 'c5', rows: 3 }] }, (c) => `car ${c}`), '3 rows moved to car c5');
});

test('the lots still without a car, waiting first', () => {
  assert.deepEqual(R.waiting(job.needs_car).map((h) => h.hold), ['h1', 'h2']);
  assert.deepEqual(R.waiting(undefined), []);
});

test('why a lot waits, and what a choice did', () => {
  assert.match(R.holdWhy({ why: 'odometer' }), /odometer/);
  assert.match(R.holdWhy({ why: 'no_vin' }), /without a VIN/);
  assert.equal(R.holdSaid({ move: { rows: 5, to_name: 'Maple' } }), '5 rows moved to Maple; it is being rebuilt.');
  assert.match(R.holdSaid({ hold: { status: 'ignored' }, move: null }), /Left aside/);
  assert.match(R.holdSaid({ hold: { status: 'waiting' }, move: null }), /wait/);
});

test('the lots grouped by import, name and the car their odometer fits', () => {
  const lot = (hold, imp, day, rows, odo, extra = {}) => ({ hold, import: imp, name: null, status: 'waiting', rows, drives: 1, charges: 0,
    first_ms: day * 864e5, last_ms: day * 864e5 + 36e5, odometer_km: odo, suggest: { car: 'c2', why: 'odometer' }, ...extra });
  const holds = [
    lot('h3', 'im3', 12, 20, [20400, 20410]), lot('h2', 'im3', 10, 22, [20100, 20120]),
    lot('h4', 'im4', 20, 9, [21000, 21004], { status: 'ignored' }), lot('h5', 'im4', 21, 5, null),
    lot('h6', 'im3', 30, 3, [9000, 9010], { suggest: null }),
    lot('h7', 'im3', 31, 3, [9100, 9110], { status: 'assigned' }),
  ];
  const g = R.holdGroups(holds);
  assert.deepEqual(g.map((x) => [x.import, x.suggest?.car ?? null, x.lots.map((h) => h.hold)]),
    [['im3', 'c2', ['h2', 'h3']], ['im4', 'c2', ['h4', 'h5']], ['im3', null, ['h6']]]);
  assert.deepEqual([g[0].rows, g[0].first_ms, g[0].last_ms, g[0].odometer_km], [42, 10 * 864e5, 12 * 864e5 + 36e5, [20100, 20410]]);
  assert.deepEqual([g[1].waiting, g[1].ignored, g[1].odometer_km], [1, 1, [21000, 21004]]);
  assert.deepEqual(R.holdGroups(undefined), []);
  // rows moved off two cars (no import) are never taken for one stretch
  const off = [lot('h8', null, 40, 4, [5000, 5010], { from_car: 'c1' }), lot('h9', null, 41, 4, [70000, 70010], { from_car: 'c3' })];
  assert.deepEqual(R.holdGroups(off).map((x) => x.lots.map((h) => h.hold)), [['h8'], ['h9']]);
});

test('what giving many lots a car did', () => {
  assert.equal(R.groupSaid({ count: 40, move: { rows: 844, to_name: 'Maple' } }), '844 rows in 40 lots moved to Maple; it is being rebuilt.');
  assert.equal(R.groupSaid({ count: 2, holds: [{ status: 'ignored' }], move: null }), 'Left aside 2 lots. The rows are kept and can still be given a car.');
  assert.equal(R.groupSaid({ count: 1, holds: [{ status: 'waiting' }], move: null }), '1 lot waits for a car again.');
});
