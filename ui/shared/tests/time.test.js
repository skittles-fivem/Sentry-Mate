// Tests for time.js: zones and daylight saving, ISO weeks, buckets, formatting and period presets.
import { test, beforeEach } from 'node:test';
import assert from 'node:assert/strict';
import * as T from '../time.js';
import { setLocale } from '../i18n.js';

const CHI = 'America/Chicago';
const BER = 'Europe/Berlin';
const iso = (ms) => new Date(ms).toISOString();
const sp = (s) => String(s).replace(/[\u00a0\u202f\u2009]/g, ' ');
const H = T.HOUR;
// the dev server's default "now": Monday 16 November 2026, 11:30 in Chicago
const NOW = Date.parse('2026-11-16T17:30:00Z');

beforeEach(() => setLocale('en-US'));

test('wall-clock parts and offsets in a zone', () => {
  const p = T.zonedParts(NOW, CHI);
  assert.deepEqual([p.year, p.month, p.day, p.hour, p.minute, p.weekday], [2026, 11, 16, 11, 30, 1]);
  assert.equal(T.zoneOffset(NOW, CHI), -6 * H);
  assert.equal(T.zoneOffset(Date.parse('2026-07-01T12:00:00Z'), CHI), -5 * H);
  assert.equal(T.zoneOffset(NOW, BER), 1 * H);
  assert.equal(T.zoneOffset(NOW, 'Asia/Kathmandu'), 5.75 * H);
  assert.equal(T.zoneOffset(NOW, 'UTC'), 0);
});

test('a day is 23 or 25 hours long on the days the clocks change', () => {
  const len = (key, tz) => (T.dayStart(T.addDays(key, 1), tz) - T.dayStart(key, tz)) / H;
  assert.equal(len('2026-03-08', CHI), 23); // clocks forward in the US
  assert.equal(len('2026-11-01', CHI), 25); // clocks back in the US
  assert.equal(len('2026-03-29', BER), 23); // in the EU
  assert.equal(len('2026-10-25', BER), 25);
  assert.equal(len('2026-11-16', CHI), 24);
  assert.equal(iso(T.dayStart('2026-03-08', CHI)), '2026-03-08T06:00:00.000Z');
  assert.equal(iso(T.dayStart('2026-03-09', CHI)), '2026-03-09T05:00:00.000Z');
  // a zone whose day starts at 1:00 on its change day (clocks go from 0:00 to 1:00)
  assert.equal(T.zonedParts(T.dayStart('2026-09-06', 'America/Santiago'), 'America/Santiago').hour, 1);
});

test('times that do not exist or happen twice', () => {
  // 2:30 on 8 March does not exist in Chicago: compatible moves forward to 3:30 CDT
  assert.equal(iso(T.zonedToMs({ year: 2026, month: 3, day: 8, hour: 2, minute: 30 }, CHI)), '2026-03-08T08:30:00.000Z');
  assert.equal(iso(T.zonedToMs({ year: 2026, month: 3, day: 8, hour: 2, minute: 30 }, CHI, { disambiguation: 'earlier' })), '2026-03-08T07:30:00.000Z');
  // 1:30 on 1 November happens twice: first CDT, then CST
  assert.equal(iso(T.zonedToMs({ year: 2026, month: 11, day: 1, hour: 1, minute: 30 }, CHI)), '2026-11-01T06:30:00.000Z');
  assert.equal(iso(T.zonedToMs({ year: 2026, month: 11, day: 1, hour: 1, minute: 30 }, CHI, { disambiguation: 'later' })), '2026-11-01T07:30:00.000Z');
  // and back again
  const p = T.zonedParts(Date.parse('2026-11-01T07:30:00Z'), CHI);
  assert.deepEqual([p.hour, p.minute, p.offset_ms], [1, 30, -6 * H]);
});

test('start of a day, week, month and year across a clock change', () => {
  const inDstDay = Date.parse('2026-11-01T20:00:00Z'); // Sunday 1 November, 14:00 CST
  assert.equal(iso(T.startOf(inDstDay, 'day', CHI)), '2026-11-01T05:00:00.000Z');
  assert.equal(iso(T.startOf(inDstDay, 'week', CHI)), '2026-10-26T05:00:00.000Z'); // Monday 26 October, CDT
  assert.equal(iso(T.startOf(inDstDay, 'month', CHI)), '2026-11-01T05:00:00.000Z');
  assert.equal(iso(T.startOf(NOW, 'year', CHI)), '2026-01-01T06:00:00.000Z');
  assert.equal(iso(T.startOf(NOW, 'hour', 'Asia/Kathmandu')), '2026-11-16T17:15:00.000Z');
  assert.equal(iso(T.endOf(inDstDay, 'day', CHI)), '2026-11-02T06:00:00.000Z');
  // a day later is the next midnight, not 24 hours later
  assert.equal(iso(T.addPeriod(T.dayStart('2026-03-07', CHI), 'day', 1, CHI)), '2026-03-08T06:00:00.000Z');
  assert.equal(iso(T.addPeriod(T.dayStart('2026-03-08', CHI), 'day', 1, CHI)), '2026-03-09T05:00:00.000Z');
  // a month after 31 January is the last day of February
  assert.equal(T.dayKey(T.addPeriod(T.dayStart('2026-01-31', CHI), 'month', 1, CHI), CHI), '2026-02-28');
  assert.equal(T.dayKey(T.addPeriod(T.dayStart('2026-03-31', CHI), 'month', -13, CHI), CHI), '2025-02-28');
});

test('ISO weeks, including the years with week 53', () => {
  const cases = [
    [[2026, 1, 1], { year: 2026, week: 1 }],
    [[2027, 1, 1], { year: 2026, week: 53 }],
    [[2026, 12, 31], { year: 2026, week: 53 }],
    [[2024, 12, 30], { year: 2025, week: 1 }],
    [[2021, 1, 3], { year: 2020, week: 53 }],
    [[2020, 12, 31], { year: 2020, week: 53 }],
    [[2026, 11, 16], { year: 2026, week: 47 }],
    [[2026, 3, 8], { year: 2026, week: 10 }],
  ];
  for (const [d, w] of cases) assert.deepEqual(T.isoWeek(...d), w, d.join('-'));
  assert.equal(T.isoWeeksInYear(2026), 53);
  assert.equal(T.isoWeeksInYear(2025), 52);
  // the same instant can be in different weeks in different zones
  const sundayEvening = Date.parse('2026-11-15T23:30:00Z');
  assert.equal(T.bucketKey(sundayEvening, 'week', CHI), '2026-W46');
  assert.equal(T.bucketKey(sundayEvening, 'week', BER), '2026-W47');
});

test('bucket keys and buckets follow the zone', () => {
  assert.equal(T.bucketKey(NOW, 'hour', CHI), '2026-11-16T11');
  assert.equal(T.bucketKey(NOW, 'day', CHI), '2026-11-16');
  assert.equal(T.bucketKey(NOW, 'month', CHI), '2026-11');
  assert.equal(T.bucketKey(NOW, 'year', CHI), '2026');
  const late = Date.parse('2026-11-17T04:00:00Z'); // still the 16th in Chicago, the 17th in Berlin
  assert.equal(T.bucketKey(late, 'day', CHI), '2026-11-16');
  assert.equal(T.bucketKey(late, 'day', BER), '2026-11-17');

  const weeks = T.buckets(T.dayStart('2026-10-26', CHI), T.dayStart('2026-11-09', CHI), 'week', CHI);
  assert.deepEqual(weeks.map((b) => [b.key, (b.end_ms - b.start_ms) / H]), [['2026-W44', 169], ['2026-W45', 168]]);
  const days = T.buckets(T.dayStart('2026-10-31', CHI), T.dayStart('2026-11-03', CHI), 'day', CHI);
  assert.deepEqual(days.map((b) => [b.key, (b.end_ms - b.start_ms) / H]), [['2026-10-31', 24], ['2026-11-01', 25], ['2026-11-02', 24]]);
  const months = T.buckets(Date.parse('2026-01-15T00:00:00Z'), Date.parse('2026-04-01T00:00:00Z'), 'month', CHI);
  assert.deepEqual(months.map((b) => b.key), ['2026-01', '2026-02', '2026-03']);
  assert.deepEqual(T.buckets(NOW, NOW, 'day', CHI), []);

  const items = [{ t: Date.parse('2026-11-16T05:30:00Z') }, { t: Date.parse('2026-11-16T06:30:00Z') }, { t: null }];
  const g = T.groupByBucket(items, (x) => x.t, 'day', CHI);
  assert.deepEqual([...g.keys()], ['2026-11-15', '2026-11-16']);
});

test('day keys', () => {
  assert.equal(T.addDays('2026-02-28', 1), '2026-03-01');
  assert.equal(T.addDays('2024-02-28', 1), '2024-02-29');
  assert.equal(T.addDays('2026-01-01', -1), '2025-12-31');
  assert.equal(T.daysBetween('2026-11-01', '2026-11-16'), 15);
  assert.throws(() => T.dayStart('16/11/2026', CHI), RangeError);
});

test('formatting dates, times, durations and how long ago', () => {
  assert.equal(sp(T.formatTime(NOW, CHI)), '11:30 AM');
  assert.equal(sp(T.formatTime(NOW, BER)), '6:30 PM');
  assert.equal(sp(T.formatDate(NOW, CHI, { now: NOW })), 'Mon, Nov 16');
  assert.equal(sp(T.formatDate(NOW, CHI)), 'Mon, Nov 16, 2026');
  assert.equal(sp(T.formatDate(Date.parse('2025-06-01T12:00:00Z'), CHI, { now: NOW })), 'Sun, Jun 1, 2025');
  assert.equal(sp(T.formatDateTime(NOW, CHI, { now: NOW })), 'Mon, Nov 16, 11:30 AM');
  assert.equal(sp(T.formatWhen(NOW - 3 * H, CHI, NOW)), 'Today, 8:30 AM');
  assert.equal(sp(T.formatWhen(NOW - 24 * H, CHI, NOW)), 'Yesterday, 11:30 AM');
  assert.equal(sp(T.formatWhen(NOW + 20 * H, CHI, NOW)), 'Tomorrow, 7:30 AM');
  assert.equal(sp(T.formatWhen(NOW - 5 * T.DAY, CHI, NOW)), 'Wed, Nov 11, 11:30 AM');
  assert.equal(sp(T.formatDayKey('2026-11-16')), 'Mon, Nov 16, 2026');
  assert.equal(sp(T.formatDateRange(T.dayStart('2026-11-01', CHI), T.dayStart('2026-11-17', CHI) - 1, CHI)), 'Nov 1 \u2013 16, 2026');
  assert.equal(T.zoneName(NOW, CHI), 'CST');
  assert.equal(T.zoneName(Date.parse('2026-07-01T12:00:00Z'), CHI), 'CDT');
  setLocale('en-GB');
  assert.equal(sp(T.formatTime(NOW, CHI)), '11:30');
  setLocale('en-US');

  assert.equal(sp(T.formatDuration(45000)), '45 s');
  assert.equal(sp(T.formatDuration(12 * 60000)), '12 min');
  assert.equal(sp(T.formatDuration(7500000)), '2 h 05 min');
  assert.equal(sp(T.formatDuration(2 * H)), '2 h');
  assert.equal(sp(T.formatDuration(3599000)), '1 h', '59 min 59 s rounds to an hour');
  assert.equal(sp(T.formatDuration(90061000)), '1 d 1 h');
  assert.equal(sp(T.formatDuration(725000, { seconds: true })), '12 min 05 s');
  assert.equal(sp(T.formatDuration(7500000, { style: 'long' })), '2 hours 5 minutes');
  assert.equal(sp(T.formatDuration(60000, { style: 'long' })), '1 minute');
  assert.equal(T.formatDuration(7513000, { style: 'clock' }), '2:05:13');
  assert.equal(T.formatDuration(65000, { style: 'clock' }), '1:05');
  assert.equal(sp(T.formatDuration(-90000)), '\u22122 min');
  assert.equal(T.formatDuration(null), '\u2014');

  assert.equal(T.formatRelative(NOW - 20000, NOW), 'just now');
  assert.equal(sp(T.formatRelative(NOW - 5 * 60000, NOW)), '5 min ago');
  assert.equal(sp(T.formatRelative(NOW - 125 * 60000, NOW)), '2 h 5 min ago');
  assert.equal(sp(T.formatRelative(NOW - 9 * H, NOW)), '9 h ago');
  assert.equal(sp(T.formatRelative(NOW - 4 * T.DAY, NOW)), '4 days ago');
  assert.equal(sp(T.formatRelative(NOW + 10 * 60000, NOW)), 'in 10 min');
  assert.equal(T.formatRelative(null, NOW), '\u2014');
});

test('ISO 8601 with the zone offset, for files', () => {
  assert.equal(T.toIsoZoned(NOW, CHI), '2026-11-16T11:30:00-06:00');
  assert.equal(T.toIsoZoned(Date.parse('2026-07-01T12:00:00.250Z'), CHI), '2026-07-01T07:00:00.250-05:00');
  assert.equal(T.toIsoZoned(NOW, 'Asia/Kathmandu'), '2026-11-16T23:15:00+05:45');
  assert.equal(T.toIsoZoned(null, CHI), '');
});

test('period presets resolve against now in the car zone', () => {
  const r = (p, extra) => T.resolvePeriod(p, { now: NOW, tz: CHI, ...extra });
  assert.deepEqual([r('24h').from_ms, r('24h').to_ms], [NOW - 24 * H, NOW]);
  assert.equal(iso(r('7d').from_ms), '2026-11-10T06:00:00.000Z'); // Tuesday 10 November, 00:00 CST
  assert.equal(iso(r({ preset: '30d' }).from_ms), '2026-10-18T05:00:00.000Z'); // 00:00 CDT, before the change
  assert.equal(iso(r('year').from_ms), '2026-01-01T06:00:00.000Z');
  assert.equal(r('all').from_ms, null);
  assert.equal(r('all', { first_ms: 1700000000000 }).from_ms, 1700000000000);
  assert.equal(r('7d').label, 'Last 7 days');
  assert.equal(r('year').label, 'This year');
  // the same preset in another zone starts at that zone's midnight
  assert.equal(iso(T.resolvePeriod('7d', { now: NOW, tz: BER }).from_ms), '2026-11-09T23:00:00.000Z');

  const c = r({ from: T.dayStart('2026-11-01', CHI), to: T.dayStart('2026-11-17', CHI) });
  assert.equal(c.preset, 'custom');
  assert.equal(sp(c.label), 'Nov 1 \u2013 16, 2026');
  const swapped = r({ from: NOW, to: NOW - H });
  assert.deepEqual([swapped.from_ms, swapped.to_ms], [NOW - H, NOW]);
  assert.equal(r({ from: NOW - H, to: null }).to_ms, NOW);
  assert.equal(r('weekly').preset, '30d', 'an unknown preset falls back');
  assert.equal(r(null, { fallback: '7d' }).preset, '7d');
  assert.equal(r({ from: 'yesterday' }).preset, '30d');
  assert.throws(() => T.resolvePeriod('7d', { tz: CHI }), TypeError);

  assert.deepEqual(T.periodParams(r('all')), { to_ms: NOW });
  assert.deepEqual(T.periodParams(r('24h')), { from_ms: NOW - 24 * H, to_ms: NOW });
});

test('the few times a readout is sized from give every shape the whole series has', () => {
  const shape = (s) => sp(s).replace(/[0-9]/g, '0');
  const texts = (t, tz) => [T.formatTime(t, tz, { seconds: true }), T.formatDateTime(t, tz, { now: NOW }), T.formatDate(t, tz)].map(shape);
  // hourly over a year's end and a clock change, and a second-by-second drive over midnight
  const hourly = (from, n) => Array.from({ length: n }, (_, i) => Date.parse(from) + i * H);
  const second = Array.from({ length: 3600 }, (_, i) => Date.parse('2026-11-16T05:30:00Z') + i * 1000);
  for (const locale of ['en-US', 'en-GB', 'de-DE']) {
    setLocale(locale);
    for (const tz of [CHI, BER, 'Asia/Kathmandu', 'UTC']) {
      for (const ts of [hourly('2025-12-20T00:00:00Z', 744), hourly('2026-10-20T03:10:00Z', 744), hourly('2026-03-01T00:59:59Z', 744), second]) {
        const all = new Set(ts.flatMap((t) => texts(t, tz)));
        const few = T.shapeTimes(ts, tz);
        assert.deepEqual(new Set(few.flatMap((i) => texts(ts[i], tz))), all, `${locale} ${tz}`);
        assert.ok(few.length <= ts.length / 3, `${few.length} of ${ts.length}`);
      }
    }
  }
  // what else a text shows counts too, and a time that is none is one of its own
  assert.deepEqual(T.shapeTimes([NOW, NOW + 1000, NOW + 2000, null, null], CHI, (i) => (i === 1 ? 'asleep' : '')), [0, 1, 3]);
  assert.deepEqual(T.shapeTimes([], CHI), []);
});

test('moving a period back and forth keeps whole days across a clock change', () => {
  const tz = CHI;
  const nov = T.resolvePeriod({ from: T.dayStart('2026-11-01', tz), to: T.dayStart('2026-11-17', tz) }, { now: NOW, tz });
  const back = T.shiftPeriod(nov, -1, { tz, now: NOW });
  assert.equal(T.dayKey(back.from_ms, tz), '2026-10-16');
  assert.equal(iso(back.from_ms), '2026-10-16T05:00:00.000Z');
  assert.equal(back.to_ms, T.dayStart('2026-11-01', tz));
  assert.equal(sp(back.label), 'Oct 16 \u2013 31, 2026');
  const fwd = T.shiftPeriod(back, 1, { tz, now: NOW });
  assert.deepEqual([fwd.from_ms, fwd.to_ms], [nov.from_ms, nov.to_ms]);

  const week = T.resolvePeriod('7d', { now: NOW, tz });
  const prevWeek = T.shiftPeriod(week, -1, { tz, now: NOW });
  assert.deepEqual([T.dayKey(prevWeek.from_ms, tz), T.dayKey(prevWeek.to_ms - 1, tz)], ['2026-11-03', '2026-11-09']);

  const year = T.resolvePeriod('year', { now: NOW, tz });
  const lastYear = T.shiftPeriod(year, -1, { tz, now: NOW });
  assert.deepEqual([iso(lastYear.from_ms), iso(lastYear.to_ms)], ['2025-01-01T06:00:00.000Z', '2026-01-01T06:00:00.000Z']);

  const hours = T.resolvePeriod('24h', { now: NOW, tz });
  const prevDay = T.shiftPeriod(hours, -1, { tz, now: NOW });
  assert.deepEqual([prevDay.from_ms, prevDay.to_ms], [NOW - 48 * H, NOW - 24 * H]);

  assert.equal(T.shiftPeriod(T.resolvePeriod('all', { now: NOW, tz }), -1, { tz, now: NOW }), null);
});

test('a whole month moves by whole months, and this month up to now steps back to the last one', () => {
  const tz = CHI;
  const first = (m, y = 2026) => T.dayStart(`${y}-${String(m).padStart(2, '0')}-01`, tz);
  const step = (r, n) => {
    const p = T.shiftPeriod(r, n, { tz, now: NOW });
    return T.resolvePeriod({ from: p.from_ms, to: p.to_ms }, { now: NOW, tz });
  };
  let r = T.resolvePeriod({ from: first(10), to: first(11) }, { now: NOW, tz });
  for (const [n, m] of [[-1, 9], [-1, 8], [1, 9], [1, 10], [1, 11]]) {
    r = step(r, n);
    assert.deepEqual([r.from_ms, r.to_ms], [first(m), first(m + 1)], String(m));
  }
  // over a new year
  const jan = T.shiftPeriod({ preset: 'custom', from_ms: first(1), to_ms: first(2) }, -1, { tz, now: NOW });
  assert.deepEqual([jan.from_ms, jan.to_ms], [first(12, 2025), first(1)]);
  // from the 1st of this month with no end: the last month, also when the page was built a while ago
  const soFar = T.resolvePeriod({ from: first(11), to: null }, { now: NOW - 5 * T.MINUTE, tz });
  const oct = T.shiftPeriod(soFar, -1, { tz, now: NOW });
  assert.deepEqual([oct.from_ms, oct.to_ms], [first(10), first(11)]);
  // the last 7 days are 7 days, also on the 7th
  const on7th = Date.parse('2026-11-07T18:00:00Z');
  const week = T.shiftPeriod(T.resolvePeriod('7d', { now: on7th, tz }), -1, { tz, now: on7th });
  assert.deepEqual([week.from_ms, week.to_ms], [T.dayStart('2026-10-25', tz), first(11)]);

  assert.equal(T.isWholeMonth(first(10), first(11), tz), true);
  assert.equal(T.isWholeMonth(first(11), NOW, tz), false);
});

test('stepping on from a whole year stays on whole years, also over a leap year', () => {
  const tz = CHI;
  const jan1 = (y) => T.dayStart(`${y}-01-01`, tz);
  // as the period picker does it: only the two ends are kept between two steps
  const step = (r, n) => {
    const p = T.shiftPeriod(r, n, { tz, now: NOW });
    return T.resolvePeriod({ from: p.from_ms, to: p.to_ms }, { now: NOW, tz });
  };
  let r = T.resolvePeriod('year', { now: NOW, tz });
  for (const [n, y] of [[-1, 2025], [-1, 2024], [-1, 2023], [1, 2024], [1, 2025], [1, 2026]]) {
    r = step(r, n);
    assert.deepEqual([r.from_ms, r.to_ms], [jan1(y), jan1(y + 1)], String(y));
  }
  // 365 days that are no calendar year still move by 365 days
  const span = T.resolvePeriod({ from: T.dayStart('2025-02-01', tz), to: T.dayStart('2026-02-01', tz) }, { now: NOW, tz });
  const back = T.shiftPeriod(span, -1, { tz, now: NOW });
  assert.deepEqual([T.dayKey(back.from_ms, tz), T.dayKey(back.to_ms, tz)], ['2024-02-02', '2025-02-01']);

  assert.equal(T.isWholeYear(jan1(2024), jan1(2025), tz), true);
  assert.equal(T.isWholeYear(jan1(2026), NOW, tz), false);
  assert.equal(T.isWholeYear(null, NOW, tz), false);
});

test('whole-day periods for date inputs', () => {
  const tz = CHI;
  const d = T.dayRange('2026-11-16', '2026-11-01', tz);
  assert.deepEqual([iso(d.from), iso(d.to)], ['2026-11-01T05:00:00.000Z', '2026-11-17T06:00:00.000Z']);
  const r = T.resolvePeriod(d, { now: NOW, tz });
  assert.deepEqual(T.periodDays(r, tz), { from: '2026-11-01', to: '2026-11-16' });
  assert.deepEqual(T.periodDays(T.resolvePeriod('7d', { now: NOW, tz }), tz), { from: '2026-11-10', to: '2026-11-16' });
});

test('an unknown zone falls back to UTC instead of breaking the page', () => {
  const warn = console.warn;
  let warned = 0;
  console.warn = () => { warned++; };
  try {
    assert.equal(T.isValidZone('Mars/Olympus'), false);
    assert.equal(T.dayKey(NOW, 'Mars/Olympus'), '2026-11-16');
    assert.equal(T.zoneOffset(NOW, 'Mars/Olympus'), 0);
    assert.equal(warned, 1);
  } finally { console.warn = warn; }
});

test('where a car zone comes from, in words', () => {
  assert.equal(T.zoneSourceText('owner'), 'set for this car');
  assert.equal(T.zoneSourceText('position'), 'from the car’s position');
  assert.equal(T.zoneSourceText('default'), 'the server’s default');
  assert.equal(T.zoneSourceText(undefined), null);
});

test('hour buckets have one key each when the clocks go back, and the plain key on every other hour', () => {
  const from = Date.parse('2026-11-01T05:00:00Z'); // 00:00 in Chicago; 01:00 comes twice
  const b = T.buckets(from, from + 4 * H, 'hour', CHI);
  assert.deepEqual(b.map((x) => x.key), ['2026-11-01T00', '2026-11-01T01-05:00', '2026-11-01T01-06:00', '2026-11-01T02']);
  for (const x of b) {
    assert.equal(x.end_ms - x.start_ms, H);
    assert.equal(T.bucketKey(x.start_ms + 59 * T.MINUTE, 'hour', CHI), x.key);
  }
  const g = T.groupByBucket([from + 90 * T.MINUTE, from + 150 * T.MINUTE], (x) => x, 'hour', CHI);
  assert.equal(g.size, 2, 'the two 01:00 hours are two groups');
  // the hour the clocks skip in spring needs nothing extra
  const spring = Date.parse('2026-03-08T07:00:00Z');
  assert.deepEqual(T.buckets(spring, spring + 2 * H, 'hour', CHI).map((x) => x.key), ['2026-03-08T01', '2026-03-08T03']);
});

test('hour buckets stay on the wall-clock hour where the clocks change by half an hour', () => {
  const LH = 'Australia/Lord_Howe';
  const wall = (ms) => { const p = T.zonedParts(ms, LH); return `${p.hour}:${String(p.minute).padStart(2, '0')}`; };
  // spring: 02:00 becomes 02:30, so the hour from 02 is half as long
  const spring = T.buckets(Date.parse('2026-10-03T14:00:00Z'), Date.parse('2026-10-03T17:30:00Z'), 'hour', LH);
  assert.deepEqual(spring.map((x) => [x.key.slice(11), wall(x.start_ms), (x.end_ms - x.start_ms) / T.MINUTE]),
    [['00', '0:00', 60], ['01', '1:00', 60], ['02', '2:30', 30], ['03', '3:00', 60], ['04', '4:00', 60]]);
  // autumn: 02:00 becomes 01:30, so the hour from 01 is half as long again
  const autumn = T.buckets(Date.parse('2026-04-04T13:00:00Z'), Date.parse('2026-04-04T17:00:00Z'), 'hour', LH);
  assert.deepEqual(autumn.map((x) => [x.key.slice(11), wall(x.start_ms), (x.end_ms - x.start_ms) / T.MINUTE]),
    [['00', '0:00', 60], ['01', '1:00', 90], ['02', '2:00', 60], ['03', '3:00', 60]]);
  for (const list of [spring, autumn]) {
    for (let i = 1; i < list.length; i++) assert.equal(list[i].start_ms, list[i - 1].end_ms);
    for (const x of list) {
      assert.equal(T.startOf(x.end_ms - 1, 'hour', LH), x.start_ms);
      assert.equal(T.endOf(x.start_ms, 'hour', LH), x.end_ms);
      assert.equal(T.bucketKey(x.end_ms - 1, 'hour', LH), x.key);
    }
  }
});

test('a short duration has one numbering system where the language has digits of its own', () => {
  setLocale('ar-EG');
  const two = T.formatDuration(2 * H + 5 * T.MINUTE);
  const secs = T.formatDuration(12 * T.MINUTE + 5000, { seconds: true });
  setLocale('en-US');
  assert.equal(sp(two), '٢ h ٠٥ min');
  assert.equal(sp(secs), '١٢ min ٠٥ s');
  assert.equal(sp(T.formatDuration(2 * H + 5 * T.MINUTE)), '2 h 05 min');
});

test('a period that starts or ends before 1970, or after the year 2100, is no period: the API takes none', () => {
  assert.deepEqual(T.normalizePeriod({ from: 0, to: T.PERIOD_MAX_MS }), { from: 0, to: T.PERIOD_MAX_MS });
  assert.deepEqual(T.normalizePeriod({ from: NOW, to: null }), { from: NOW, to: null });
  assert.equal(T.normalizePeriod({ from: Date.parse('1900-01-01T00:00:00Z'), to: NOW }), null);
  assert.equal(T.normalizePeriod({ from: -1, to: null }), null);
  assert.equal(T.normalizePeriod({ from: null, to: -1 }), null);
  assert.equal(T.normalizePeriod({ from: NOW, to: T.PERIOD_MAX_MS + 1 }), null);
  assert.equal(T.PERIOD_MAX_MS, Date.parse('2100-01-01T00:00:00Z'));
  // and so a page asked for one shows its usual period
  assert.equal(T.resolvePeriod({ from: -2208960000000, to: NOW }, { now: NOW, tz: CHI }).preset, '30d');
});

test('where the clocks jump at midnight, buckets start at the first instant of the day and do not drift', () => {
  const CAI = 'Africa/Cairo'; // 2026-04-24 00:00 -> 01:00
  const from = Date.parse('2026-04-23T12:00:00Z'), to = Date.parse('2026-04-27T12:00:00Z');
  for (const unit of ['day', 'week', 'month']) {
    const bs = T.buckets(from, to, unit, CAI);
    for (let i = 0; i < bs.length; i++) {
      const b = bs[i];
      assert.equal(T.startOf(b.start_ms, unit, CAI), b.start_ms, `${unit} ${b.key} starts at the start of its unit`);
      assert.equal(T.endOf(b.start_ms, unit, CAI), b.end_ms);
      if (i) assert.equal(b.start_ms, bs[i - 1].end_ms);
      assert.equal(T.bucketKey(b.start_ms, unit, CAI), b.key);
      assert.equal(T.bucketKey(b.end_ms - 1, unit, CAI), b.key);
    }
  }
  const days = T.buckets(from, to, 'day', CAI);
  assert.deepEqual(days.map((b) => T.toIsoZoned(b.start_ms, CAI)), ['2026-04-23T00:00:00+02:00', '2026-04-24T01:00:00+03:00', '2026-04-25T00:00:00+03:00', '2026-04-26T00:00:00+03:00', '2026-04-27T00:00:00+03:00']);
  const t = Date.parse('2026-04-24T21:30:00Z'); // 00:30 on the 25th
  assert.equal(days.find((b) => b.start_ms <= t && t < b.end_ms).key, T.bucketKey(t, 'day', CAI));
  const months = T.buckets(Date.parse('2017-09-15T00:00:00Z'), Date.parse('2017-11-15T00:00:00Z'), 'month', 'America/Asuncion');
  for (const b of months) assert.equal(T.startOf(b.start_ms, 'month', 'America/Asuncion'), b.start_ms);
});

test('times that are not numbers: an empty ISO cell, a dash in text, no throw', () => {
  for (const v of [NaN, Infinity, 'x', '2026-01-01', {}, 8.64e15]) {
    assert.equal(T.toIsoZoned(v, 'UTC'), '');
    assert.equal(T.formatDate(v, 'UTC'), '\u2014');
    assert.equal(T.formatDateTime(v, 'UTC'), '\u2014');
    assert.equal(T.formatTime(v, 'UTC'), '\u2014');
    assert.equal(T.formatWhen(v, 'UTC', 0), '\u2014');
    assert.equal(T.formatRelative(v, 1000), '\u2014');
  }
  assert.equal(T.formatRelative(1000, NaN), '\u2014');
});

test('years 0 to 99 stay in those years', () => {
  assert.equal(new Date(T.dayStart('0050-01-01', 'UTC')).toISOString(), '0050-01-01T00:00:00.000Z');
  assert.equal(new Date(T.dayStart('0099-06-01', 'UTC')).toISOString(), '0099-06-01T00:00:00.000Z');
  assert.equal(T.addDays('0050-01-01', 1), '0050-01-02');
  assert.equal(T.daysBetween('0050-01-01', '0050-01-11'), 10);
});

test('a custom period that starts after now is empty, not backwards', () => {
  const now = Date.UTC(2026, 10, 24), from = Date.UTC(2027, 0, 1);
  const r = T.resolvePeriod({ from }, { now, tz: 'UTC' });
  assert.equal(r.from_ms, from);
  assert.equal(r.to_ms, from);
});

test('a period that ends now moves on, and how often its charts are drawn again', () => {
  for (const p of [null, '24h', { preset: '30d' }, { preset: 'all' }, { from: NOW - 1000 }, { from: NOW - 1000, to: null }]) assert.equal(T.periodMoves(p), true, JSON.stringify(p));
  assert.equal(T.periodMoves({ from: NOW - 2000, to: NOW - 1000 }), false);
  const step = (ms) => T.periodStepMs({ from_ms: NOW - ms, to_ms: NOW });
  assert.equal(step(3600000), 60000);
  assert.equal(step(86400000), 120000);
  assert.equal(step(365 * 86400000), 900000);
  assert.equal(T.periodStepMs({ from_ms: null, to_ms: NOW }), 120000);
});
