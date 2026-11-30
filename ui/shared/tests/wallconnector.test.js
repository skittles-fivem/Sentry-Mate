// Tests for wallconnector.js: the words and rules of the Wall Connector section, the Charging now block and the charge page.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { wcHostProblem, wcHeadline, wcSignal, wcEvse, wcPercent, wcPaceText, wcCarsText, wcBody, wcChanges, wcErrorText, WC_STATE, WC_NOTE } from '../wallconnector.js';

test('an address is an IP or a name: no scheme, port, path or spaces', () => {
  for (const ok of ['192.0.2.10', 'wall-connector.local', 'garage', 'fe80::1', '  192.0.2.10  ']) assert.equal(wcHostProblem(ok), null, ok);
  for (const bad of ['', '  ', 'http://192.0.2.10', '192.0.2.10:8080', '192.0.2.10/api', 'a b', 'x@y', 'host:80']) assert.ok(wcHostProblem(bad), bad);
});

test('the head says off, reading, a problem or paused', () => {
  const c = (state, paused = false) => ({ paused, status: { state } });
  assert.deepEqual(wcHeadline([]), ['Off until one is added', 'plain']);
  assert.deepEqual(wcHeadline([c('ok')]), ['Reading one', 'live']);
  assert.deepEqual(wcHeadline([c('ok'), c('ok')]), ['Reading 2', 'live']);
  assert.deepEqual(wcHeadline([c('ok'), c('no_api')]), ['Reading one', 'warm']);
  assert.deepEqual(wcHeadline([c('no_api')]), ['Problem', 'warm']);
  assert.deepEqual(wcHeadline([c('unreachable'), c('error')]), ['2 problems', 'warm']);
  assert.deepEqual(wcHeadline([c('paused', true)]), ['Paused', 'plain']);
});

test('small words', () => {
  assert.equal(wcSignal(null), null);
  assert.deepEqual(wcSignal({ connected: true, signal_strength_pct: 80 }), ['Strong', 'live']);
  assert.deepEqual(wcSignal({ connected: true, signal_strength_pct: 20 }), ['Weak', 'warm']);
  assert.deepEqual(wcSignal({ connected: false }), ['Not connected', 'warm']);
  assert.equal(wcEvse(11), 'Charging');
  assert.equal(wcEvse(99), 'State 99');
  assert.equal(wcPercent(0.91), 91);
  assert.equal(wcPercent(0.9123), 91.2);
  assert.equal(wcPercent(null), null);
  assert.equal(wcPaceText({ pace_s: 5 }), 'every 5 s (a car is plugged in)');
  assert.equal(wcPaceText({ pace_s: 60 }), 'every minute (nothing plugged in)');
  assert.equal(wcPaceText({}), 'not read now');
  assert.equal(wcCarsText([]), 'Whichever car charges there');
  assert.equal(wcCarsText(['c1', 'c2'], (x) => x.toUpperCase()), 'C1 and C2');
});

test('a Gen 2 is explained, the note says plain HTTP, no password and four GETs', () => {
  assert.match(wcErrorText({ code: 'no_api', message: 'x' }), /Gen 2/);
  assert.equal(wcErrorText({ code: 'weird', message: 'plain words' }), 'plain words');
  assert.ok(WC_STATE.no_api[2].includes('Gen 2'));
  assert.match(WC_NOTE, /plain HTTP/);
  assert.match(WC_NOTE, /no password/);
  assert.match(WC_NOTE, /four GET/);
});

test('a draft becomes a body, and only what changed is sent', () => {
  const saved = { name: 'Garage', host: '192.0.2.10', cars: ['c1'], place: 'p1' };
  assert.deepEqual(wcBody({ name: ' Garage ', host: ' 192.0.2.10 ', cars: [], place: '' }), { name: 'Garage', host: '192.0.2.10', cars: [], place: null });
  assert.deepEqual(wcChanges(saved, { ...saved }), {});
  assert.deepEqual(wcChanges(saved, { ...saved, name: 'Shed', cars: [] }), { name: 'Shed', cars: [] });
  assert.deepEqual(wcChanges(saved, { ...saved, place: '' }), { place: null });
});
