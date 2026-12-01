// The body colour of the Overview's drawn car (ui/packs/instrument/web/pages/car-paint.js): an admin's colour first, else
// the paint the car reports by name (the Tesla API's `PearlWhite`, the car's own `Pearl White`, a name an admin typed),
// else silver; and the ink that reads on each colour. Needs no browser.
// Run: node --test ui/tools/car_paint.test.js
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { pathToFileURL } = require('url');

const MODULE = pathToFileURL(path.join(path.dirname(__dirname), 'packs', 'instrument', 'web', 'pages', 'car-paint.js')).href;
const load = () => import(MODULE);

const car = (paint, owner = null) => ({ config: { paint: { value: paint, source: paint == null ? null : 'can' }, paint_color: { value: owner, source: owner ? 'owner' : null } } });

test('the Tesla API names, the car\'s own words and finish words all find the same paint', async () => {
  const { paintOf, PAINT, SILVER } = await load();
  const same = [
    ['PearlWhite', 'Pearl White', 'Pearl White Multi-Coat', 'Pearl White Multi-Coat Paint', 'pearl white', 'PEARL_WHITE'],
    ['SolidBlack', 'Solid Black'],
    ['MidnightSilver', 'Midnight Silver', 'Midnight Silver Metallic', 'Midnight Silver Metallic Paint'],
    ['DeepBlue', 'Deep Blue', 'Deep Blue Metallic', 'Deep Blue Metallic Paint'],
    ['RedMulticoat', 'Red Multicoat', 'Red Multi-Coat', 'Red'],
    ['StealthGrey', 'Stealth Grey', 'Stealth Gray'],
    ['Silver', 'Silver Metallic', 'SilverMetallic'],
  ];
  for (const names of same) {
    const hexes = names.map((n) => paintOf(car(n)).hex);
    assert.equal(new Set(hexes).size, 1, `${names.join(' | ')}: ${hexes}`);
    for (const n of names) assert.equal(paintOf(car(n)).source, 'reported', n);
  }
  assert.equal(paintOf(car('PearlWhite')).hex, PAINT.pearlwhite);
  assert.equal(paintOf(car('Midnight Silver')).hex, PAINT.midnightsilver);
  assert.equal(paintOf(car('Stealth Grey')).hex, '#4a4d52');
  assert.equal(paintOf(car('UltraRed')).hex, paintOf(car('Red')).hex);
  assert.notEqual(paintOf(car('MidnightCherryRed')).hex, paintOf(car('Red')).hex, 'a cherry red is its own colour');
  assert.notEqual(paintOf(car('Quicksilver')).hex, SILVER);
  assert.equal(paintOf(car('Pearl White')).name, 'Pearl White');
});

test('an admin\'s colour wins, in any case; one that is not #rrggbb is ignored', async () => {
  const { paintOf } = await load();
  const mine = paintOf(car('Midnight Silver', '#2E6B4F'));
  assert.deepEqual({ hex: mine.hex, source: mine.source, name: mine.name }, { hex: '#2e6b4f', source: 'owner', name: 'Midnight Silver' });
  assert.equal(paintOf(car(null, '#a0b1c2')).hex, '#a0b1c2');
  for (const bad of ['green', '#12345', '#1234567', '123456', '#12345g', 5, {}]) {
    const p = paintOf({ config: { paint: { value: 'Deep Blue' }, paint_color: { value: bad } } });
    assert.equal(p.source, 'reported', String(bad));
  }
});

test('a colour word decides when no name matches; nothing known is silver', async () => {
  const { paintOf, SILVER, hexOfName, normalizeName } = await load();
  assert.equal(paintOf(car('Ocean Blue Metallic')).source, 'reported');
  assert.equal(paintOf(car('Ocean Blue Metallic')).hex, '#2b4a7a');
  assert.equal(hexOfName('Racing Green'), '#2e6b4f');
  assert.equal(hexOfName('Arctic White'), '#f3f3f1');
  assert.equal(hexOfName('Unobtainium'), null);
  for (const none of [null, undefined, '', '   ', 'Unobtainium']) {
    const p = paintOf(car(none));
    assert.deepEqual({ hex: p.hex, source: p.source }, { hex: SILVER, source: 'default' }, String(none));
  }
  assert.equal(paintOf({}).hex, SILVER);
  assert.equal(paintOf(null).hex, SILVER);
  assert.equal(normalizeName('  Pearl White Multi-Coat '), 'pearlwhite');
  assert.equal(normalizeName('Silver Metallic'), 'silver');
  assert.equal(normalizeName('Metallic'), 'metallic', 'a name that is only a finish word is kept as it is');
  assert.equal(normalizeName(null), '');
  assert.equal(normalizeName('Midnight Silver Metallic Paint'), 'midnightsilver', 'finish words stacked at the end all go');
  assert.equal(normalizeName('Pearl White Multi-Coat Paint'), 'pearlwhite');
  assert.equal(normalizeName('Metallic Paint'), 'metallic');
});

test('the words on the painted drawing are drawn at full strength, as the ink\'s contrast counts them', () => {
  const fs = require('fs');
  const pages = path.join(path.dirname(__dirname), 'packs', 'instrument', 'web', 'pages');
  for (const [file, sel] of [['car.css', '.veh-car.is-painted .veh-end'], ['settings-cars.css', '.pic-thumb .veh-end']]) {
    const rule = fs.readFileSync(path.join(pages, file), 'utf8').split('\n').find((l) => l.startsWith(`${sel} {`));
    assert.ok(rule, `${file}: ${sel}`);
    assert.doesNotMatch(rule, /opacity/, `${file}: ${sel}`);
  }
});

test('the ink reads on every colour the drawing can be painted', async () => {
  const { PAINT, WORDS, SILVER, inkOn, luminance, paintOf } = await load();
  const contrast = (a, b) => { const [x, y] = [luminance(a), luminance(b)].sort((p, q) => q - p); return (x + 0.05) / (y + 0.05); };
  assert.equal(inkOn('#ffffff'), '#16181b');
  assert.equal(inkOn('#000000'), '#f2f3f5');
  assert.ok(luminance('#ffffff') > 0.99 && luminance('#000000') < 0.001);
  const all = [...Object.values(PAINT), ...WORDS.map(([, hex]) => hex), SILVER, '#2e6b4f', '#ff0000', '#00ff00', '#0000ff', '#808080'];
  for (const hex of all) {
    const ink = inkOn(hex);
    assert.ok(contrast(hex, ink) >= 3.5, `${hex}: ${ink} reads at ${contrast(hex, ink).toFixed(2)}`);
    assert.equal(paintOf({ config: { paint_color: { value: hex } } }).ink, ink);
  }
});

test('the settings say where the colour comes from', async () => {
  const { paintWords } = await load();
  assert.equal(paintWords(car('Midnight Silver', '#2e6b4f')), 'The colour you chose');
  assert.match(paintWords({ config: { paint: { value: 'Midnight Silver', source: 'can' } } }), /^Midnight Silver \(the car’s own report\)$/);
  assert.match(paintWords({ config: { paint: { value: 'PearlWhite', source: 'tesla_api' } } }), /^PearlWhite \(the Tesla API\)$/);
  assert.equal(paintWords(car(null)), 'Silver (nothing reported)');
  assert.match(paintWords(car('Unobtainium')), /^Silver \(Unobtainium is not a colour known here\)$/);
});
