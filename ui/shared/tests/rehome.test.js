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

test('lots moved off one car day after day fold into one run; anything else does not', () => {
  const DAY = 864e5;
  const off = (hold, day, odo, extra = {}) => ({ hold, import: null, name: null, status: 'waiting', rows: 10, drives: 2, charges: 0, why: 'odometer', from_car: 'c2',
    first_ms: day * DAY, last_ms: day * DAY + 8 * 36e5, odometer_km: odo, suggest: { car: 'c2', why: 'odometer' }, ...extra });
  const keys = (holds) => R.holdRuns(R.holdGroups(holds)).map((x) => [x.run ? 'run' : 'one', x.lots.map((h) => h.hold)]);
  // a run of days, each odometer carrying on (half a km back is allowed), one day with no odometer among them
  const run = [off('h1', 1, [100, 140]), off('h2', 2, [140, 180]), off('h3', 3, null, { suggest: null }), off('h4', 4, [179.5, 220])];
  const lines = R.holdRuns(R.holdGroups(run));
  assert.equal(lines.length, 1);
  assert.deepEqual([lines[0].run, lines[0].key, lines[0].from_car, lines[0].lots.length, lines[0].rows, lines[0].odometer_km], [true, 'run:c2|odometer|h1', 'c2', 4, 40, [100, 220]]);
  assert.deepEqual([lines[0].first_ms, lines[0].last_ms], [DAY, 4 * DAY + 8 * 36e5]);
  // its first lot given a car one by one: the run is keyed by its new first lot, and it stays open (by its lots)
  const less = R.holdRuns(R.holdGroups(run.map((h) => (h.hold === 'h1' ? { ...h, status: 'assigned' } : h))));
  assert.equal(less[0].key, 'run:c2|odometer|h2');
  assert.deepEqual([...R.stillOpen(less, new Set([R.lotsOf(lines[0])]))], [R.lotsOf(less[0])]);
  assert.equal(lines[0].suggest, null, 'a car for the run only when every lot suggests it');
  assert.deepEqual(R.holdRuns(R.holdGroups(run.filter((h) => h.hold !== 'h3')))[0].suggest, { car: 'c2', why: 'odometer' });
  // not across another car, an odometer that drops beyond the allowance, an overlap in time, or another reason
  assert.deepEqual(keys([off('h1', 1, [100, 140]), off('h2', 2, [140, 180], { from_car: 'c1' })]), [['one', ['h1']], ['one', ['h2']]]);
  assert.deepEqual(keys([off('h1', 1, [100, 140]), off('h2', 2, [138, 180])]), [['one', ['h1']], ['one', ['h2']]]);
  assert.deepEqual(keys([off('h1', 1, [100, 140]), off('h2', 1, [140, 180], { first_ms: DAY + 36e5 })]), [['one', ['h1']], ['one', ['h2']]]);
  assert.deepEqual(keys([off('h1', 1, [100, 140]), off('h2', 2, [140, 180], { why: 'no_vin' })]), [['one', ['h1']], ['one', ['h2']]]);
  // a lot of no car of origin never folds; lots of an import stay their import's group
  assert.deepEqual(keys([off('h1', 1, [100, 140], { from_car: null }), off('h2', 2, [140, 180], { from_car: null })]), [['one', ['h1']], ['one', ['h2']]]);
  const imp = [off('h1', 1, [100, 140], { import: 'im3' }), off('h2', 2, [140, 180], { import: 'im3' }), off('h3', 3, [180, 200], { import: 'im4' })];
  assert.deepEqual(keys(imp), [['one', ['h1', 'h2']], ['one', ['h3']]]);
  // two cars' runs side by side in time each carry on alone; a lot of an import between them does not cut them
  const two = [off('h1', 1, [100, 140]), off('h2', 1, [9000, 9050], { from_car: 'c1', first_ms: DAY + 1 }), off('h5', 2, [1, 2], { import: 'im9' }),
    off('h3', 2, [140, 180]), off('h4', 2, [9050, 9100], { from_car: 'c1', first_ms: 2 * DAY + 1 })];
  assert.deepEqual(keys(two), [['run', ['h1', 'h3']], ['run', ['h2', 'h4']], ['one', ['h5']]]);
  assert.deepEqual(R.holdRuns(undefined), []);
});

test('a line\'s pick and open state stay with its lots, never another line\'s', () => {
  const DAY = 864e5;
  const off = (hold, day, odo) => ({ hold, import: null, name: null, status: 'waiting', rows: 10, drives: 2, charges: 0, why: 'odometer', from_car: 'c2',
    first_ms: day * DAY, last_ms: day * DAY + 8 * 36e5, odometer_km: odo, suggest: null });
  // three runs off one car for one reason: each reads lower than the one before, so none folds with the next
  const holds = [off('A', 1, [900, 910]), off('B', 2, [910, 920]), off('C', 3, [500, 510]), off('D', 4, [510, 520]), off('E', 5, [100, 110]), off('F', 6, [110, 120])];
  const lines = (hs) => R.holdRuns(R.holdGroups(hs));
  const before = lines(holds);
  assert.deepEqual(before.map((g) => g.lots.map((x) => x.hold)), [['A', 'B'], ['C', 'D'], ['E', 'F']]);
  assert.equal(new Set(before.map((g) => g.key)).size, 3);
  const [ab, cd, ef] = before;
  // X picked on CD, and CD opened
  const picks = new Map([[R.lotsOf(cd), 'X']]);
  const open = new Set([R.lotsOf(cd)]);
  // AB applied: after the reload EF neither shows X nor opens, and CD keeps both
  const after = lines(holds.filter((x) => x.hold !== 'A' && x.hold !== 'B'));
  assert.deepEqual(after.map((g) => g.lots.map((x) => x.hold)), [['C', 'D'], ['E', 'F']]);
  const [cd2, ef2] = after;
  assert.equal(ef2.key, ef.key, 'EF keeps its key');
  assert.notEqual(ef2.key, cd.key, 'EF never takes the key CD had');
  assert.notEqual(cd2.key, ab.key, 'CD never takes the key AB had');
  const kept = R.stillPicked(after, picks);
  assert.equal(kept.get(R.lotsOf(ef2)), undefined, 'EF does not show X');
  assert.equal(kept.get(R.lotsOf(cd2)), 'X', 'CD still shows X');
  assert.deepEqual([...R.stillOpen(after, open)], [R.lotsOf(cd2)], 'only CD is open');
  // a line that lost a lot is not the line the pick was made for: the pick goes, the line stays open
  const cOnly = lines(holds.filter((x) => x.hold !== 'D'));
  const c = cOnly.find((g) => g.lots.some((x) => x.hold === 'C'));
  assert.equal(R.stillPicked(cOnly, picks).size, 0);
  assert.deepEqual([...R.stillOpen(cOnly, open)], [R.lotsOf(c)]);
  assert.deepEqual([R.stillPicked(undefined, undefined).size, R.stillOpen(undefined, undefined).size], [0, 0]);
});

test('the suggested lots by car, and requests of at most 1,000 lots', () => {
  const lot = (hold, car, status = 'waiting', day = 1) => ({ hold, status, rows: 5, first_ms: day, last_ms: day + 1, odometer_km: [day, day + 1], suggest: car ? { car, why: 'odometer' } : null });
  const by = R.suggestedByCar([lot('h1', 'c2', 'waiting', 3), lot('h2', 'c1', 'waiting', 1), lot('h3', 'c2', 'ignored'), lot('h4', null), lot('h5', 'c2', 'assigned'), lot('h6', 'c9')], (c) => c !== 'c9');
  assert.deepEqual(by.map((x) => [x.car, x.lots.map((h) => h.hold), x.rows]), [['c1', ['h2'], 5], ['c2', ['h1'], 5]]);
  assert.deepEqual(R.chunks([1, 2, 3, 4, 5], 2), [[1, 2], [3, 4], [5]]);
  assert.equal(R.chunks(Array.from({ length: 2500 }, (_, i) => i)).map((c) => c.length).join(), '1000,1000,500');
});

test('what giving many lots a car did', () => {
  assert.equal(R.groupSaid({ count: 40, move: { rows: 844, to_name: 'Maple' } }), '844 rows in 40 lots moved to Maple; it is being rebuilt.');
  assert.equal(R.groupSaid({ count: 2, holds: [{ status: 'ignored' }], move: null }), 'Left aside 2 lots. The rows are kept and can still be given a car.');
  assert.equal(R.groupSaid({ count: 1, holds: [{ status: 'waiting' }], move: null }), '1 lot waits for a car again.');
});
