// Tests for units.js: conversions, precision per kind, blanks, money, field kinds, range as the car shows or ideal.
import { test, beforeEach } from 'node:test';
import assert from 'node:assert/strict';
import * as U from '../units.js';
import { textShapes } from '../dom.js';
import { setLocale } from '../i18n.js';

// Text with plain spaces, so the expectations are readable (the module joins number and unit with a
// no-break space, and Intl may use narrow ones).
const sp = (s) => String(s).replace(/[\u00a0\u202f\u2009]/g, ' ');
const f = (...a) => sp(U.format(...a));

beforeEach(() => {
  setLocale('en-US');
  U.setUnits({ distance: 'km', temperature: 'c', pressure: 'bar', range: 'car' });
  U.setMissingText(null);
});

test('metric values keep their unit, with the precision of the kind', () => {
  assert.equal(f(12.34, 'distance'), '12.3 km');
  assert.equal(f(123.4, 'distance'), '123 km');
  assert.equal(f(48211.7, 'odometer'), '48,212 km');
  assert.equal(f(312.6, 'range'), '313 km');
  assert.equal(f(87.4, 'speed'), '87 km/h');
  assert.equal(f(21.25, 'temperature'), '21.3 °C');
  assert.equal(f(290, 'pressure'), '2.90 bar');
  assert.equal(f(0.35, 'energy'), '0.35 kWh');
  assert.equal(f(45.25, 'energy'), '45.3 kWh');
  assert.equal(f(12345.6, 'energy'), '12,346 kWh');
  assert.equal(f(7.24, 'power'), '7.2 kW');
  assert.equal(f(151.6, 'power'), '152 kW');
  assert.equal(f(38, 'power_w'), '38 W');
  assert.equal(f(161.4, 'efficiency'), '161 Wh/km');
  assert.equal(f(80, 'percent'), '80%');
  assert.equal(f(12.64, 'voltage'), '12.6 V');
  assert.equal(f(398.2, 'voltage'), '398 V');
  assert.equal(f(16, 'current'), '16 A');
  assert.equal(f(270, 'degrees'), '270°');
  assert.equal(f(1240, 'length'), '1,240 m');
  assert.equal(f(7500000, 'duration'), '2 h 05 min');
  assert.equal(f(1234567890, 'bytes'), '1.2 GB');
  assert.equal(f(345000000, 'bytes'), '345 MB');
  assert.equal(f(512, 'bytes'), '512 B');
  assert.equal(f(1234567, 'count'), '1,234,567');
});

test('imperial units convert from the metric API values', () => {
  U.setUnits({ units: { distance: 'mi', temperature: 'f', pressure: 'psi' }, range: 'ideal' });
  assert.equal(f(16.0934, 'distance'), '10.0 mi');
  assert.equal(f(160.934, 'distance'), '100 mi', 'rounds up past 100: no decimal');
  assert.equal(f(99.9, 'speed'), '62 mph');
  assert.equal(f(160.0, 'distance'), '99.4 mi', 'under 100 keeps its decimal');
  assert.equal(f(100, 'speed'), '62 mph');
  assert.equal(f(0, 'temperature'), '32.0 °F');
  assert.equal(f(-40, 'temperature'), '\u221240.0 °F');
  assert.equal(f(10, 'temperature_delta'), '18.0 °F');
  assert.equal(f(290, 'pressure'), '42 psi');
  assert.equal(f(150, 'efficiency'), '241 Wh/mi');
  assert.equal(f(100, 'length'), '328 ft');
  assert.equal(f(80, 'range_rate'), '50 mi/h');
  assert.equal(U.unitLabel('distance'), 'mi');
  assert.equal(U.unitLabel('speed'), 'mph');
  assert.equal(U.unitLabel('pressure'), 'psi');
  // per-call override
  assert.equal(f(16.0934, 'distance', { units: { distance: 'km' } }), '16.1 km');
});

test('toMetric turns a typed value back into the API unit', () => {
  U.setUnits({ distance: 'mi', temperature: 'f', pressure: 'psi' });
  assert.ok(Math.abs(U.toMetric(10, 'distance') - 16.09344) < 1e-9);
  assert.ok(Math.abs(U.toMetric(32, 'temperature')) < 1e-9);
  assert.ok(Math.abs(U.toMetric(42, 'pressure') - 289.58) < 0.01);
  assert.ok(Math.abs(U.toMetric(328.084, 'length') - 100) < 1e-3);
  assert.equal(U.toMetric('', 'distance'), null);
  assert.equal(U.toMetric('abc', 'distance'), null);
  for (const kind of ['distance', 'speed', 'temperature', 'pressure', 'efficiency', 'length', 'money_per_distance']) {
    const back = U.convert(U.toMetric(123.45, kind), kind);
    assert.ok(Math.abs(back - 123.45) < 1e-9, kind);
  }
});

test('null and other non-numbers are an em dash, with the reason when one is known', () => {
  assert.equal(U.format(null, 'distance'), '\u2014');
  assert.equal(U.format(undefined, 'temperature'), '\u2014');
  assert.equal(U.format(NaN, 'energy'), '\u2014');
  assert.equal(U.format('12', 'energy'), '\u2014');
  const p = U.parts(null, 'temperature', { why: 'No reading while the car was asleep' });
  assert.equal(p.missing, true);
  assert.equal(p.text, '\u2014');
  assert.equal(p.why, 'No reading while the car was asleep');
  assert.equal(U.parts(null, 'temperature').why, null);
  U.setMissingText((kind) => (kind === 'pressure' ? 'Tyre sensors not paired yet' : null));
  assert.equal(U.parts(null, 'pressure').why, 'Tyre sensors not paired yet');
  assert.equal(U.parts(null, 'pressure', { why: 'Own reason' }).why, 'Own reason');
  assert.equal(U.parts(null, 'energy').why, null);
});

test('a reading no car can have is not known', () => {
  assert.equal(U.format(-5, 'odometer'), '—');
  assert.equal(U.possible(-91, 0), null);
  assert.equal(U.possible({ value: -91, at_ms: 5 }, 0), null);
  assert.equal(U.possible(104, 0, 100), null);
  // what can be stays as it is, a true 0 too
  const pair = { value: 0, at_ms: 5 };
  assert.equal(U.possible(pair, 0), pair);
  assert.equal(U.possible(100, 0, 100), 100);
  assert.equal(U.possible(null, 0), null);
  assert.equal(U.possible(undefined, 0), null);
  const none = { value: null, at_ms: null };
  assert.equal(U.possible(none, 0), none);
  // a change may be negative
  assert.equal(U.parts(-5, 'range').missing, false);
});

test('signs, digits, compact numbers and no minus zero', () => {
  assert.equal(f(-0.01, 'distance'), '0.0 km');
  assert.equal(f(5, 'percent', { sign: true }), '+5%');
  assert.equal(f(-5, 'percent', { sign: true }), '\u22125%');
  assert.equal(f(0, 'percent', { sign: true }), '0%');
  assert.equal(f(12.3456, 'energy', { digits: 3 }), '12.346 kWh');
  assert.equal(f(2500000, 'count', { compact: true }), '2.5M');
  assert.equal(f(99999, 'count', { compact: true }), '99,999');
  assert.equal(f(12.3, 'distance', { unit: false }), '12.3');
  const p = U.parts(12.34, 'distance');
  assert.deepEqual([p.number, p.unit, p.sep], ['12.3', 'km', '\u00a0']);
});

test('money keeps its currency, and currencies are never added together', () => {
  assert.equal(f(4.2, 'money', { currency: 'EUR' }), '€4.20');
  assert.equal(f({ amount: 12, currency: 'USD' }, 'money'), '$12.00');
  assert.equal(f({ amount: 0.315, currency: 'EUR' }, 'price_energy'), '€0.315/kWh');
  assert.equal(f({ amount: 0.3, currency: 'EUR' }, 'price_energy'), '€0.30/kWh');
  assert.equal(f({ amount: 0.4, currency: 'GBP' }, 'price_time'), '£0.40/min');
  assert.equal(f(4.2, 'money_per_distance', { currency: 'EUR' }), '€4.20 per 100 km');
  U.setUnits({ distance: 'mi' });
  assert.equal(f(4.2, 'money_per_distance', { currency: 'EUR' }), '€6.76 per 100 mi');
  assert.equal(f(3, 'money'), '3.00');
  assert.equal(f(3, 'money', { currency: 'XQQ' }), 'XQQ 3.00');
  assert.equal(f(3, 'money', { currency: 'EURO' }), '3.00 EURO');
  assert.equal(f({ amount: null, currency: 'EUR' }, 'money'), '\u2014');
  assert.equal(sp(U.formatMoneyList([{ currency: 'EUR', amount: 12.4 }, { currency: 'USD', amount: 3.1 }])), '€12.40 + $3.10');
  assert.equal(sp(U.formatMoneyList({ EUR: 1 })), '€1.00');
  assert.equal(U.formatMoneyList([]), '\u2014');
});

test('the locale decides separators and the space before %', () => {
  setLocale('de-DE');
  assert.equal(f(234.5, 'energy'), '234,5 kWh');
  assert.equal(f(1234.5, 'energy', { digits: 1 }), '1.234,5 kWh');
  assert.equal(f(45, 'percent'), '45 %');
  assert.equal(f(4.2, 'money', { currency: 'EUR' }), '4,20 €');
  setLocale('en-US');
  assert.equal(f(1234.5, 'energy', { digits: 1 }), '1,234.5 kWh');
});

test('the kind of an API field comes from its unit suffix', () => {
  const cases = {
    distance_km: 'distance', start_odometer_km: 'odometer', odometer_km: 'odometer', end_range_km: 'range', range_km: 'range',
    speed_max_kph: 'speed', outside_avg_c: 'temperature', tyre_fl_kpa: 'pressure', energy_added_kwh: 'energy', power_max_kw: 'power',
    avg_power_w: 'power_w', wh_per_km: 'efficiency', net_wh_per_km: 'efficiency', cost_per_100km: 'money_per_distance',
    soc_pct: 'percent', lv_v: 'voltage', pilot_a: 'current', heading_deg: 'degrees', accuracy_m: 'length', climb_m: 'length',
    duration_ms: 'duration', charging_ms: 'duration', awake_vehicle_bus_only_ms: 'duration', since_previous_ms: 'duration',
    start_ms: null, at_ms: null, last_upload_ms: null, name: null,
  };
  for (const [field, kind] of Object.entries(cases)) assert.equal(U.kindOf(field), kind, field);
  assert.equal(sp(U.formatField({ distance_km: 12.34 }, 'distance_km')), '12.3 km');
  assert.equal(U.formatField(null, 'distance_km'), '\u2014');
});

test('settings: only allowed values, listeners told once per change', () => {
  const seen = [];
  const off = U.onUnitsChange((u) => seen.push(u.distance));
  U.setUnits({ distance: 'mi' });
  U.setUnits({ distance: 'mi' });
  U.setUnits({ distance: 'furlong', temperature: 'k' });
  assert.deepEqual(seen, ['mi']);
  assert.deepEqual(U.getUnits(), { distance: 'mi', temperature: 'c', pressure: 'bar', range: 'car' });
  off();
  U.setUnits({ distance: 'km' });
  assert.deepEqual(seen, ['mi']);
  assert.throws(() => U.format(1, 'furlongs'), RangeError);
});

test('range as the car shows, or ideal', () => {
  const now = { range_km: 300, ideal_range_km: 320 };
  assert.equal(U.rangeValue(now), 300);
  assert.equal(U.rangeLabel(), 'Range as the car shows');
  U.setUnits({ range: 'ideal' });
  assert.equal(U.rangeValue(now), 320);
  assert.equal(U.rangeField('start_range_km'), 'start_ideal_range_km');
  assert.equal(U.rangeValue({ start_range_km: 250 }, 'start_range_km'), 250);
  assert.equal(U.rangeValue({ ideal_range_km: null, range_km: 1 }), null);
  assert.equal(U.rangeLabel(), 'Ideal range');
  // the range the car shows is the default, and what is read for it is the plain range field
  assert.equal(U.DEFAULT_UNITS.range, 'car');
  U.setUnits({ range: 'car' });
  assert.equal(U.getUnits().range, 'car');
  assert.equal(U.rangeField(), 'range_km');
  assert.equal(U.rangeValue(now), 300);
});

test('rated, the old name of the range the car shows, is taken as car; other words are not', () => {
  U.setUnits({ range: 'ideal' });
  U.setUnits({ range: 'rated' });
  assert.equal(U.getUnits().range, 'car');
  assert.equal(U.rangeLabel(), 'Range as the car shows');
  U.setUnits({ range: 'ideal' });
  U.setUnits({ units: { distance: 'mi' }, range: 'rated' });
  assert.deepEqual([U.getUnits().range, U.getUnits().distance], ['car', 'mi']);
  U.setUnits({ range: 'far' });
  U.setUnits({ range: 'constructor' });
  assert.equal(U.getUnits().range, 'car', 'a word that is not a range keeps the current one');
});

test('the range hint says "as the car shows" is the rated range and sends a car set to Typical to ideal', () => {
  const hint = U.rangeHint();
  assert.match(hint, /rated range/);
  assert.match(hint, /Model 3 or Y/);
  assert.match(hint, /Model S or X/);
  assert.match(hint, /Typical/);
  assert.match(hint, /cannot read that setting/);
  assert.match(hint, /choose Ideal/);
  // the same words whichever range is chosen
  U.setUnits({ range: 'ideal' });
  assert.equal(U.rangeHint(), hint);
  assert.doesNotMatch(hint, /same figure for both, so the choice changes nothing/);
});

test('a range series in ideal takes the rated range sample by sample where the car gives no ideal one, and says so', () => {
  const values = { range_km: [300, 299, null, 297, 296], ideal_range_km: [330, null, null, 327, null] };
  // rated chosen: the range as the car shows, whatever ideal there is
  let s = U.rangeSeries(values);
  assert.deepEqual(s.km, [300, 299, null, 297, 296]);
  assert.equal(s.label, 'Range as the car shows');
  U.setUnits({ range: 'ideal' });
  // mixed history: no gap where a sample has no ideal range, and the name says rated stands in
  s = U.rangeSeries(values);
  assert.deepEqual(s.km, [330, 299, null, 327, 296]);
  assert.deepEqual(s.from, ['ideal', 'rated', null, 'ideal', 'rated']);
  assert.equal(s.label, 'Ideal range (rated where the car gives none)');
  assert.equal(U.rangeFromWord('rated'), 'Rated range (the car gave no ideal range)');
  assert.equal(U.rangeFromWord(null), null);
  // ideal throughout, and none at all (a Model 3/Y's CAN)
  assert.equal(U.rangeSeries({ range_km: [1, 2], ideal_range_km: [3, 4] }).label, 'Ideal range');
  s = U.rangeSeries({ range_km: [300, 299] });
  assert.deepEqual(s.km, [300, 299]);
  assert.equal(s.label, 'Range as the car shows');
});

test('a byte size that rounds up to 1,000 steps to the next unit, and 10 and more has no decimal', () => {
  assert.equal(f(999_999, 'bytes'), '1.0 MB');
  assert.equal(f(999.6, 'bytes'), '1.0 kB');
  assert.equal(f(999_950_000_000, 'bytes'), '1.0 TB');
  assert.equal(f(9_960, 'bytes'), '10 kB');
  assert.equal(f(9_940, 'bytes'), '9.9 kB');
  assert.equal(f(999_400, 'bytes'), '999 kB');
  assert.equal(f(-999_999, 'bytes'), '−1.0 MB');
  assert.equal(f(999_999, 'bytes', { digits: 2 }), '1.00 MB');
  assert.equal(f(1234, 'bytes', { digits: 2 }), '1.23 kB');
  assert.equal(f(999_999_999_999_999_999, 'bytes'), '1,000 PB', 'the last unit has no next one');
  assert.equal(f(0, 'bytes'), '0 B');
});

test('a duration that rounds to zero has no sign', () => {
  assert.equal(U.format(-1, 'duration'), '0\u00a0s');
  assert.equal(U.format(-400, 'duration'), '0\u00a0s');
  assert.equal(U.format(-1500, 'duration'), '\u22122\u00a0s');
});

test('toMetric takes numbers and plain decimal text only', () => {
  for (const v of [' ', '', true, false, [], {}, '0x10', 'abc', NaN, Infinity, null, undefined]) assert.equal(U.toMetric(v, 'percent'), null, JSON.stringify(v));
  assert.equal(U.toMetric('12', 'percent'), 12);
  assert.equal(U.toMetric(' -1.5 ', 'percent'), -1.5);
  assert.equal(U.toMetric('1e2', 'percent'), 100);
  assert.equal(U.toMetric(7, 'percent'), 7);
});

test('a kind named like an object property is unknown', () => {
  assert.throws(() => U.format(1, 'constructor'), RangeError);
  assert.throws(() => U.unitLabel('toString'), RangeError);
});

test('shapeValues: a few of the values, whose texts have every shape the texts of all of them have', () => {
  const values = [null, undefined, NaN, 0, -0.04, 0.04, 0.35, -0.35, 0.996, 1, 5.5, -5.5, 7.24, 9.4, 9.96, -9.96, 10, 42, -42.5, 99.4, 99.97, -99.97, 100, 398.2, -876.4, 999.4, 999.6, 1234, -1234.5, 12345];
  const kinds = [['percent'], ['percent', { digits: 1 }], ['range'], ['voltage'], ['current'], ['power'], ['energy'], ['temperature']];
  for (const prefs of [{ distance: 'km', temperature: 'c' }, { distance: 'mi', temperature: 'f' }]) {
    U.setUnits(prefs);
    for (const [kind, opts] of kinds) {
      const shapes = (list) => textShapes(list.filter((v) => Number.isFinite(v)).map((v) => U.format(v, kind, opts)), 1000).sort();
      const few = U.shapeValues(values, kind, opts), where = `${kind} ${JSON.stringify(opts ?? {})} in ${prefs.distance}, ${prefs.temperature}`;
      assert.deepEqual(shapes(few), shapes(values), where);
      assert.ok(few.every((v) => values.includes(v)), `${where}: the values as they came, not converted`);
      assert.equal(few.length, shapes(few).length, `${where}: one for each shape`);
    }
  }
  assert.equal(U.shapeValues(Array.from({ length: 700 }, (_, i) => 20 + i / 10), 'percent').length, 1, 'hundreds of samples of two digits: one');
  // a half rounds up, as in the text: 9.95 has the room of 10.0
  const halves = [1, 9.95, 99.95, -9.95], texts = (list) => textShapes(list.map((v) => U.format(v, 'voltage', { digits: 1 })), 1000).sort();
  assert.deepEqual(texts(U.shapeValues(halves, 'voltage', { digits: 1 })), texts(halves));
  assert.deepEqual(U.shapeValues([], 'power'), []);
  assert.deepEqual(U.shapeValues(null, 'power'), []);
  assert.deepEqual(U.shapeValues([null, null], 'power'), []);
});
