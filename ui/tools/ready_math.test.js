// The words of "Ready to drive" (packs/instrument/web/pages/ready-math.js): what a plan does now, what holds it up, what
// is typed checked. Run: node --test ui/tools/ready_math.test.js.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import * as M from '../packs/instrument/web/pages/ready-math.js';

const H = 3_600_000, NOW = 10 * H;
const how = { when: (ms) => `Tomorrow, ${ms / H}:00`, now: NOW };
const plan = (o = {}) => ({ ...M.FRESH, id: '1', phase: 'waiting', ready_ms: 17 * H, start_ms: 15 * H, heat_ms: 16 * H, heating: false, why: null, why_not: null, heat_why: null, heat_why_not: null, takes_min: 65, takes_kw: 11, takes_from: 'here', last: null, ...o });

test('what a plan does now', () => {
  const says = (o) => { const { text, tone } = M.nowText(plan(o), how); return [text, tone]; };
  assert.deepEqual(says({}), ['Next: tomorrow, 17:00. Starts to charge at about 15:00.', 'plain']);
  assert.equal(says({ start_ms: 9 * H })[0], 'Next: tomorrow, 17:00. Starts to charge at about 10:00.', 'never in the past');
  assert.deepEqual(says({ why_not: 'set_times_off' }), ['', 'plain'], 'no time is promised that nothing keeps');
  assert.deepEqual(says({ phase: 'starting', why: 'pi_offline' }), ['It should charge now for tomorrow, 17:00, but the Sentry USB is offline. It is tried again by itself.', 'warn']);
  assert.match(says({ phase: 'starting', heating: true })[0], /^Charging starts at about/);
  assert.match(says({ phase: 'charging' })[0], /^Charging to 90% for/);
  assert.equal(says({ phase: 'putting_back' })[0], 'Setting the limit back to 80%.');
  assert.equal(says({ phase: 'putting_back', why: 'not_in_park' })[1], 'plain', 'a car that drives is no trouble');
  assert.equal(says({ phase: 'putting_back', why: 'ble_down' })[1], 'warn');
  assert.equal(says({ phase: 'starting', why: 'something_new' })[0].includes('something_new'), false, 'no code is shown');
});

test('another day is said', () => {
  const when = (ms) => (ms === 15 * H ? 'Today, 11:00 PM' : 'Tomorrow, 1:00 AM');
  assert.equal(M.nowText(plan(), { when, now: NOW }).text, 'Next: tomorrow, 1:00 AM. Starts to charge at about today, 11:00 PM.');
});

test('what the heating does', () => {
  const says = (o) => M.heatText(plan({ heat: true, ...o }), how);
  assert.equal(M.heatText(plan(), how), null);
  assert.equal(says({}).text, 'Heats the battery to 25.0 °C from 16:00, while plugged in.');
  assert.equal(says({ heating: true }).tone, 'ok');
  assert.equal(M.heatText(plan({ heat: true, heat_warm: true, heat_to_dc: 300 }), { ...how, unit: 'f' }).text, 'The battery is warm. It is kept at about 86 °F until it is time.');
  assert.equal(says({ heat_why: 'no_temperature' }).tone, 'warn');
  assert.match(says({ heat_why: 'car_refused' }).text, /may be too old/);
  assert.equal(says({ heat_why_not: 'car_off' }), null, 'said by offText');
  assert.match(M.offText('car_off', 'heat').text, /Climate is off/);
  assert.match(M.offText('car_off').text, /Charging is off/);
  assert.equal(M.offText(null), null);
  assert.equal(M.offText('group_not_granted').fix, false);
});

test('the last time, how long it takes, and what is typed', () => {
  const last = (o) => M.lastText({ ready_ms: 7 * H, soc: 89.6, why: null, ...o }, how.when);
  assert.equal(last({ end: 'ready' }), 'Last time ready at 90% · Tomorrow, 7:00');
  assert.equal(last({ end: 'missed', why: 'not_plugged_in' }), 'Last time not charged: the car is not plugged in · Tomorrow, 7:00');
  assert.equal(last({ end: 'what' }), null);
  const units = { dur: (ms) => `${ms / 60_000} min`, kw: (n) => `${n} kW` };
  assert.equal(M.takesText(plan(), units), 'Takes about 65 min (at 11 kW, as before at this charger)');
  assert.match(M.takesText(plan({ takes_from: 'guess' }), units), /a guess/);
  assert.equal(M.takesText(plan({ takes_min: 0 }), units), null);
  assert.deepEqual(M.check(M.FRESH), { body: { ...M.FRESH }, errors: {} });
  assert.deepEqual(Object.keys(M.check({ ...M.FRESH, minute: null, pct: 101, back_pct: 40, days: 0 }).errors), ['minute', 'pct', 'back_pct', 'days']);
  assert.deepEqual(Object.keys(M.check({ ...M.FRESH, back_pct: 90 }).errors), ['back_pct']);
  assert.deepEqual(M.check({ ...M.FRESH, heat: true, heat_to_dc: 490 }, 'f').errors, { heat_to_dc: 'From 50 °F to 113 °F.' });
  assert.deepEqual(Object.keys(M.check({ ...M.FRESH, heat: true, heat_to_dc: NaN }).errors), ['heat_to_dc']);
  assert.deepEqual(M.check({ ...M.FRESH, days: 0, once: true }).errors, {});
});
