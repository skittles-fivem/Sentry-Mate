// The words for how good the SMO app's connection is (ui/packs/instrument/web/pages/link-words.js): every state of
// GET /cars/{car}/link, the last signal, a state that goes on by the clock (an app no longer heard is lost, a start is
// told of for two minutes), and why it was offline. Made-up figures; needs no browser.
// Run: node --test ui/tools/link_words.test.js
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { pathToFileURL } = require('url');

const PAGES = path.join(path.dirname(__dirname), 'packs', 'instrument', 'web', 'pages');
const load = () => import(pathToFileURL(path.join(PAGES, 'link-words.js')).href);
const plain = (s) => (typeof s === 'string' ? s.replace(/\u00a0/g, ' ') : s);
const T = 1_800_000_000_000, MIN = 60_000;

/** An answer: heard `ago` ms before T, with its last reading's fields and its own. */
const link = (state, { ago = 8000, since = 10 * MIN, last = {}, ...more } = {}) => ({
  state, state_since_ms: T - since, heard_ms: T - ago, reasons: [], rebooted: false, recent: [], outages: [],
  last: { t: T - ago, received_ms: T - ago, net: 'wifi', rssi_dbm: -71, internet: true, rtt_ms: 84, logs_waiting: 0, upload_error: null, ...last }, ...more });

test('every state in a few words', async () => {
  const { linkNote } = await load();
  const words = (v) => { const n = linkNote(v, T); assert.ok(n.title); return [n.tone, plain(n.text)]; };
  assert.deepEqual(words(link('ok')), ['live', 'Connected · -71 dBm Wi-Fi']);
  assert.deepEqual(words(link('weak', { last: { net: 'cellular', rssi_dbm: -118 } })), ['warm', 'Weak signal · -118 dBm mobile']);
  assert.deepEqual(words(link('no_internet')), ['warm', 'No internet · -71 dBm Wi-Fi']);
  assert.deepEqual(words(link('lost', { ago: 4 * MIN, since: 4 * MIN, last: { rssi_dbm: -86 } })), ['danger', 'Signal lost 4 min ago · last -86 dBm Wi-Fi']);
  assert.deepEqual(words(link('asleep', { ago: 240 * MIN, since: 240 * MIN })), ['plain', 'Unit went to sleep 4 h ago']);
  assert.deepEqual(words(link('off', { ago: 240 * MIN, since: 240 * MIN })), ['plain', 'Unit switched off 4 h ago']);
  assert.deepEqual(words(link('restarted', { since: MIN })), ['warm', 'SMO app restarted 1 min ago']);
  assert.deepEqual(words(link('restarted', { since: MIN, rebooted: true })), ['warm', 'Unit restarted 1 min ago']);
  assert.deepEqual(words(link('can_quiet', { since: 12 * MIN })), ['plain', 'Connected · no CAN data for 12 min']);
  assert.deepEqual(words(link('uploads_stuck', { last: { logs_waiting: 3, upload_error: 'timeout' } })), ['warm', 'Uploads stuck · 3 logs waiting, timed out']);
  assert.deepEqual(words(link('uploads_stuck', { last: { logs_waiting: 1, upload_error: 'http_503' } })), ['warm', 'Uploads stuck · 1 log waiting, server said 503']);
  assert.deepEqual(words(link('uploads_stuck', { last: { logs_waiting: 4, upload_error: 'http_507' } })), ['warm', 'Uploads stuck · 4 logs waiting, the server has no room']);
  // never sent, not read, or a state from a newer server
  for (const none of [null, undefined, { state: 'none', last: null }, link('dancing')]) assert.equal(linkNote(none, T), null);
});

test('what helps, and how many logs wait', async () => {
  const { linkHelp, queueWords } = await load();
  assert.equal(linkHelp(link('lost', { ago: 4 * MIN, since: 4 * MIN }), T), 'Check that the unit in the car has power and a network. Logs it recorded come in when it is back.');
  assert.match(linkHelp(link('ok', { ago: 4 * MIN }), T), /^Check that the unit/, 'one no longer heard is lost');
  assert.equal(linkHelp(link('no_internet'), T), 'Check the hotspot or the Wi-Fi in the car.');
  assert.equal(linkHelp(link('uploads_stuck'), T, { logs: true }), 'The logs are safe on the unit and are sent again by themselves. If this lasts, open Logs.');
  assert.equal(linkHelp(link('uploads_stuck'), T), 'The logs are safe on the unit and are sent again by themselves.', 'an account without the Logs page');
  for (const state of ['ok', 'weak', 'can_quiet', 'asleep', 'off', 'restarted']) assert.equal(linkHelp(link(state, { since: MIN }), T), null, state);
  assert.equal(linkHelp(null, T), null);

  const queue = (state, n) => queueWords(link(state, { last: { logs_waiting: n } }), T);
  assert.equal(queue('ok', 12), '12 logs waiting');
  assert.equal(queue('weak', 2), '2 logs waiting');
  for (const [state, n] of [['ok', 1], ['ok', 0], ['ok', null], ['uploads_stuck', 5], ['asleep', 5]]) assert.equal(queue(state, n), null, `${state} ${n}`);
  assert.equal(queueWords(null, T), null);
});

test('how warm the unit is, while its app is heard', async () => {
  const { tempWords, lastWords } = await load();
  const temp = (state, temp_c, more) => plain(tempWords(link(state, { last: { temp_c }, ...more }), T));
  for (const state of ['ok', 'weak', 'no_internet', 'uploads_stuck', 'can_quiet']) assert.match(temp(state, 41.2), /^41 ?°C$/, state);
  assert.match(temp('ok', 0), /^0 ?°C$/);
  for (const none of [null, undefined]) assert.equal(temp('ok', none), null, 'an app that does not say');
  for (const state of ['asleep', 'off', 'lost']) assert.equal(temp(state, 41.2), null, state);
  assert.equal(temp('ok', 41.2, { ago: 4 * MIN, live_ms: T }), null, 'as old as its reading');
  assert.equal(tempWords(null, T), null);
  assert.match(plain(lastWords(link('ok', { last: { temp_c: 41.2 } }), T)), /answer in 84 ms, unit at 41 ?°C$/);
});

test('no signal is made up', async () => {
  const { linkNote, signalWords } = await load();
  assert.equal(signalWords({ net: 'wifi', rssi_dbm: null }), 'Wi-Fi');
  assert.equal(signalWords({ net: 'ethernet' }), 'wired');
  assert.equal(signalWords({}), null);
  assert.equal(signalWords(null), null);
  assert.equal(plain(linkNote(link('lost', { ago: 5 * MIN, since: 5 * MIN, last: { net: null, rssi_dbm: null } }), T).text), 'Signal lost 5 min ago');
});

test('a state goes on by the clock without a new answer', async () => {
  const { linkNote, linkState } = await load();
  for (const state of ['ok', 'weak', 'can_quiet', 'uploads_stuck', 'no_internet', 'restarted']) {
    const v = link(state, { ago: 0, since: 0 });
    assert.equal(linkState(v, T + MIN).state, state);
    assert.deepEqual(linkState(v, T + 3 * MIN + 1), { state: 'lost', since: T }, state);
  }
  assert.equal(plain(linkNote(link('ok', { ago: 7 * MIN }), T).text), 'Signal lost 7 min ago · last -71 dBm Wi-Fi');
  assert.equal(linkState(link('asleep', { ago: 60 * MIN }), T).state, 'asleep');
  // a start is news for two minutes; what is wrong stays
  const v = link('restarted', { since: 2 * MIN + 1, reasons: ['weak'] });
  assert.equal(linkState(v, T).state, 'weak');
  assert.equal(linkState({ ...v, reasons: [] }, T).state, 'ok');
});

test('the last reading and the spells offline', async () => {
  const { lastWords, outageWords } = await load();
  assert.equal(plain(lastWords(link('ok'), T)), 'Last reading just now: -71 dBm Wi-Fi, internet, answer in 84 ms');
  assert.equal(plain(lastWords(link('lost', { ago: 9 * MIN, last: { net: 'none', rssi_dbm: null, internet: false, rtt_ms: null, logs_waiting: 2 } }), T)), 'Last reading 9 min ago: no network, 2 logs waiting');
  assert.equal(lastWords({ last: null }, T), null);
  const o = { start_ms: T, end_ms: T + 12 * MIN, why: 'signal', alive: true, net: 'wifi', rssi_dbm: -86 };
  const w = outageWords(o);
  assert.deepEqual([plain(w.text), w.why], ['Offline for 12 min', 'No network. The app kept running. Before it: -86 dBm Wi-Fi.']);
  for (const why of ['no_internet', 'server', 'app', 'unit', 'paused']) assert.match(outageWords({ ...o, why, net: null, rssi_dbm: null }).why, /\w\.$/, why);
  assert.equal(outageWords({ ...o, why: 'new', net: null, rssi_dbm: null }).why, '');
});

test('readings that stopped while the live stream comes: connected, with no old signal; an answer the page read long ago says nothing', async () => {
  const { linkNote, linkState, queueWords, tooOld } = await load();
  const v = link('ok', { ago: 540 * MIN, since: null, last: { logs_waiting: 9 }, live_ms: T - 1000 });
  assert.deepEqual([linkNote(v, T).tone, linkNote(v, T).text], ['live', 'Connected']);
  assert.equal(queueWords(v, T), null, 'the count is as old as the reading');
  assert.deepEqual(linkState(v, T + 4 * MIN), { state: 'lost', since: T - 1000 }, 'the stream stopped too');
  assert.deepEqual([tooOld(null, T), tooOld(T - 3 * MIN, T), tooOld(T - 3 * MIN - 1, T)], [false, false, true]);
});
