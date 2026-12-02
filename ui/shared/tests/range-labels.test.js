// The car pages name the range through units.js (rangeLabel), never with a hard-coded "Rated range",
// so every chart, legend and CSV header says the same thing as the gauge.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const car = readFileSync(new URL('../../packs/instrument/web/pages/car.js', import.meta.url), 'utf8');

test('car page has no hard-coded "Rated range" label', () => {
  assert.equal(/Rated range/.test(car), false);
});

test('the Overview battery chart CSV names its range column with rangeLabel()', () => {
  assert.match(car, /import \{[^}]*\brangeLabel\b[^}]*\} from '\.\.\/shared\/units\.js'/);
  assert.ok(car.includes("column(rangeLabel(), 'range', 'range')"));
  assert.equal(car.includes("column(ideal ? 'Ideal range'"), false);
});
