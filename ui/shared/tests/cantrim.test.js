// Tests for cantrim.js: how the trimming of old CAN logs stands, in words, when it asks for the password and what it says then.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import * as T from '../cantrim.js';
import { setLocale } from '../i18n.js';

setLocale('en-US');
const bytes = (n) => `${n} B`;
const st = (over) => ({ enabled: true, days: 30, state: 'running', why: null, trimmed_logs: 0, before_bytes: 0, after_bytes: 0, saved_bytes: 0,
  left_logs: null, left_bytes: null, whole_logs: 0, whole: {}, progress_ms: null, finished_ms: null, last_error: null, ...over });
const line = (over) => T.trimLine(st(over), { bytes });

test('off: every log whole, or what was trimmed stays trimmed', () => {
  assert.equal(line({ enabled: false, state: 'off' }), 'Off: every log is kept whole.');
  assert.equal(line({ enabled: false, state: 'off', trimmed_logs: 1200, saved_bytes: 7 }), 'Off. Logs already trimmed stay trimmed. Saved 7 B in 1,200 logs.');
  assert.match(T.trimLine(null), /did not say/);
});

test('on: saved so far, left to do, running, waiting or up to date', () => {
  assert.equal(line({}), 'Nothing trimmed yet. Looking for old logs.');
  assert.equal(line({ trimmed_logs: 1, saved_bytes: 5, left_logs: 3050 }), 'Saved 5 B in 1 log. 3,050 logs left. Running.');
  assert.equal(line({ trimmed_logs: 41200, saved_bytes: 5, left_logs: 1, state: 'waiting', why: 'rebuild' }), 'Saved 5 B in 41,200 logs. 1 log left. Waiting: a rebuild runs.');
  assert.equal(line({ state: 'waiting', left_logs: 0, finished_ms: 1 }), 'Nothing trimmed yet. Up to date.');
  assert.equal(line({ state: 'waiting' }), 'Nothing trimmed yet. It goes on by itself.');
  assert.equal(line({ state: 'waiting', why: 'solar_flare' }), 'Nothing trimmed yet. Waiting: solar flare.', 'a word this page does not know');
  assert.match(line({ last_error: 'No space left on the disk.' }), /Last problem: No space left on the disk\.$/);
});

test('every reason the server gives has words', () => {
  for (const why of ['starting', 'moved', 'rebuild', 'repair', 'compaction', 'busy', 'import', 'export', 'move', 'clock']) assert.ok(T.TRIM_WAIT[why], why);
  for (const why of ['too_new', 'not_read', 'not_written', 'not_verified', 'not_decoded', 'no_sidecar', 'profile_unknown', 'bus_unknown', 'unreadable', 'too_large', 'not_worth', 'not_same']) assert.ok(T.TRIM_WHOLE[why], why);
});

test('the logs kept whole and why, the most first', () => {
  assert.equal(T.trimWhole(st({})), '');
  assert.equal(T.trimWhole(null), '');
  assert.equal(T.trimWhole(st({ whole: { too_new: 3, not_read: 1 } })), 'Kept whole: 3 logs that came in too recently; 1 log that could not be read this time and is tried again.');
  assert.equal(T.trimWhole(st({ whole: { no_sidecar: 1, not_worth: 12, too_large: 0 } })), 'Kept whole: 12 logs that would hardly get smaller; 1 log that has no sidecar.');
});

test('the typed days: whole numbers of 30 to 3650 only', () => {
  assert.equal(T.trimDays(' 30 '), 30);
  assert.equal(T.trimDays('3650'), 3650);
  for (const t of ['29', '3651', '', '30.5', '-40', '1e3', 'x', null]) assert.equal(T.trimDays(t), null, String(t));
});

test('the password is asked where more can be removed', () => {
  const on = (days) => ({ enabled: true, days }), off = (days) => ({ enabled: false, days });
  assert.equal(T.trimRemovesMore(off(30), on(30)), true);
  assert.equal(T.trimRemovesMore(off(30), on(90)), true);
  assert.equal(T.trimRemovesMore(on(90), on(60)), true);
  assert.equal(T.trimRemovesMore(on(60), on(90)), false);
  assert.equal(T.trimRemovesMore(on(60), off(60)), false);
  assert.equal(T.trimRemovesMore(off(60), off(30)), false);
});

test('the dialog says what is lost', () => {
  const text = T.trimAsk(45).map((p) => `${p.strong} ${p.text}`).join(' ');
  assert.match(text, /older than 45 days/);
  assert.match(text, /gone for good/);
  assert.match(text, /can't be found in those logs later/);
  assert.match(text, /no longer match their original signatures/);
  assert.match(text, /download an export file first/);
});
