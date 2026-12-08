// The car pages name a range series through units.js (rangeSeries and its label), never with a hard-coded "Rated
// range" or "Ideal range", so every chart, legend and CSV header says the same thing as the values under it (ideal,
// rated where the car gives none, or the range as the car shows it).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const page = (name) => readFileSync(new URL(`../../packs/instrument/web/pages/${name}.js`, import.meta.url), 'utf8');
const pages = { car: page('car'), trip: page('trip'), drive: page('drive') };

test('car page has no hard-coded "Rated range" label', () => {
  assert.equal(/Rated range/.test(pages.car), false);
});

for (const [name, src] of Object.entries(pages)) {
  test(`the ${name} page names its range series with rangeSeries()'s label, not a hard-coded one`, () => {
    assert.match(src, /import \{[^}]*\brangeSeries\b[^}]*\} from '\.\.\/shared\/units\.js'/);
    assert.match(src, /\brs = rangeSeries\(/);
    // the CSV's range column is named rs.label (trip.js keeps it in a name of its own)
    const named = name === 'trip'
      ? /seriesRangeLabel = rs\.label\b/.test(src) && /column\(seriesRangeLabel, 'range', 'range'\)/.test(src)
      : /column\(rs\.label, '[a-z_]+', 'range'\)/.test(src);
    assert.ok(named, `${name}.js: the range CSV column is named rs.label`);
    assert.equal(/column\(\s*\w+\s*\?\s*'(Ideal|Rated) range'/.test(src), false, `${name}.js: no range column named by a hard-coded 'Ideal range'`);
    assert.equal(/column\(\s*'(Ideal|Rated) range'/.test(src), false, `${name}.js: no hard-coded range column name`);
  });
}

test('the Overview battery chart and the drive range chart are named rs.label', () => {
  assert.match(pages.car, /key: 'range', label: rs\.label\b/);
  assert.match(pages.drive, /key: 'range', name: rs\.label\b/);
});
