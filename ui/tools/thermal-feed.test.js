// How the Thermal page keeps its readings current (ui/packs/instrument/web/pages/thermal-feed.js): pushed changes are put
// over the state they build on, a missed one is read again, a new event stream starts over, reads are the fallback and
// stop while the page is hidden or left. A made-up clock; needs no browser. Run: node --test ui/tools/thermal-feed.test.js
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { pathToFileURL } = require('url');

const MODULE = pathToFileURL(path.join(path.dirname(__dirname), 'packs', 'instrument', 'web', 'pages', 'thermal-feed.js')).href;
const pair = (value) => ({ value, at_ms: 1, live: true });
const state = (seq, values = { a: pair(seq) }, live = { state: 'live', age_ms: 100 }) => ({ at_ms: 1, seq, live, values });
const event = (seq, prev, values = { a: pair(seq) }, car = 'c1') => ({ car, ...state(seq, values), prev });

/** A feed on a clock of its own. reads: the times it read; answer(body) or answer(Error) ends the oldest open read. */
async function feedOf({ open = true, first = state(10), visible = true, recheck } = {}) {
  const { thermalFeed } = await import(MODULE);
  let t = 0, n = 0;
  const timers = new Map(), reads = [], waiting = [], changes = [];
  let push, status, left = 0;
  const settle = async () => { for (let i = 0; i < 8; i++) await Promise.resolve(); };
  const feed = thermalFeed({
    car: 'c1', first, visible, recheck, now: () => t,
    setTimeout: (f, ms) => { timers.set(++n, [t + ms, f]); return n; }, clearTimeout: (id) => timers.delete(id),
    read: () => { reads.push(t); return new Promise((ok, no) => waiting.push((v) => (v instanceof Error ? no(v) : ok(v)))); },
    events: (onEvent, onStatus) => { push = onEvent; status = (s) => onStatus({ state: s }); if (open) status('open'); return () => { left++; }; },
    onChange: () => changes.push(feed.body.values.a?.value ?? null),
  });
  return {
    feed, reads, changes, push: (...a) => push(event(...a)), status, left: () => left,
    async answer(v) { waiting.shift()(v); await settle(); },
    async pass(ms) {
      const end = t + ms;
      for (;;) {
        const next = [...timers].filter(([, [at]]) => at <= end).sort((a, b) => a[1][0] - b[1][0])[0];
        if (!next) break;
        timers.delete(next[0]);
        t = Math.max(t, next[1][0]);
        next[1][1]();
        await settle();
      }
      t = end;
    },
  };
}

test('a pushed change goes over the readings it builds on; an old one and another car\'s are ignored', async () => {
  const f = await feedOf({ first: state(10, { a: pair(1), b: pair(2) }) });
  f.push(11, 10, { a: pair(5) });
  assert.deepEqual([f.feed.body.seq, f.feed.body.values.a.value, f.feed.body.values.b.value], [11, 5, 2]);
  f.push(11, 10, { a: pair(9) });
  f.push(12, 11, { a: pair(9) }, 'c2');
  f.push(13, 11, { b: null });
  assert.deepEqual([f.feed.body.seq, f.feed.body.values.a.value, f.feed.body.values.b], [13, 5, null]);
  assert.deepEqual([f.changes, f.reads], [[5, 5], []]);
});

test('a missed event: the state is read again, once, at most a second after the last read', async () => {
  const f = await feedOf();
  await f.pass(400);
  f.push(13, 12);
  f.push(14, 13);
  assert.equal(f.feed.body.seq, 10, 'what does not fit is left');
  await f.pass(700);
  assert.deepEqual(f.reads, [1000]);
  // what comes while the read is on its way goes over its answer
  f.push(16, 15);
  await f.answer(state(15));
  assert.equal(f.feed.body.seq, 16);
  await f.pass(1000);
  assert.equal(f.reads.length, 1);
});

test('an answer older than an event taken meanwhile is dropped', async () => {
  const f = await feedOf();
  await f.pass(6900);
  f.push(11, 10);
  await f.pass(5200);
  assert.deepEqual(f.reads, [12000], 'asked again in time to stay watching');
  f.push(12, 11);
  await f.answer(state(11, { a: pair(99) }));
  assert.deepEqual([f.feed.body.seq, f.feed.body.values.a.value], [12, 12]);
});

test('live and silent for 7 s: one read; a stopped stream is only asked every 12 s', async () => {
  const f = await feedOf();
  await f.pass(6900);
  assert.equal(f.reads.length, 0);
  await f.pass(200);
  assert.deepEqual(f.reads, [7000]);
  await f.answer(state(10, undefined, { state: 'stopped', age_ms: null }));
  await f.pass(11_700);
  assert.equal(f.reads.length, 1);
  await f.pass(300);
  assert.deepEqual(f.reads, [7000, 19_000]);
});

test('a new event stream: read at once, the old numbers forgotten, the answer of before it not taken', async () => {
  const f = await feedOf();
  f.status('reconnecting');
  await f.pass(1000);
  assert.deepEqual(f.reads, [1000], 'meanwhile it is read every second');
  f.status('open');
  f.push(3, 2);
  assert.equal(f.reads.length, 1, 'one read at a time');
  await f.answer(state(500));
  assert.deepEqual([f.reads.length, f.feed.body.values.a.value], [2, 10]);
  await f.answer(state(3));
  assert.deepEqual([f.feed.body.seq, f.feed.body.values.a.value], [3, 3], 'the server started anew: its low number is right');
  f.push(4, 3);
  assert.equal(f.feed.body.seq, 4);
});

test('the event stream down: every second while live, every 15 s otherwise; a failed read keeps what is known', async () => {
  const f = await feedOf({ open: false });
  for (let i = 1; i <= 3; i++) { await f.pass(1000); await f.answer(i === 2 ? new Error('away') : state(10 + i)); }
  assert.deepEqual([f.reads, f.feed.body.seq, f.feed.elapsed()], [[1000, 2000, 3000], 13, 0]);
  await f.pass(1000);
  await f.answer(state(14, undefined, { state: 'stopped', age_ms: null }));
  await f.pass(14_900);
  assert.equal(f.reads.length, 4);
  await f.pass(200);
  assert.equal(f.reads.length, 5);
});

test('opened with an answer read a while before, it is read again at once, then as always; hidden, not', async () => {
  const f = await feedOf({ recheck: true });
  assert.deepEqual(f.reads, [0]);
  f.push(11, 10);
  assert.equal(f.feed.body.seq, 11, 'what is pushed meanwhile is taken');
  await f.answer(state(15));
  assert.equal(f.feed.body.seq, 15);
  f.push(16, 15);
  assert.equal(f.feed.body.seq, 16);
  await f.pass(1000);
  assert.equal(f.reads.length, 1);
  const hidden = await feedOf({ recheck: true, visible: false });
  await hidden.pass(60_000);
  assert.deepEqual(hidden.reads, []);
});

test('hidden or left, nothing is asked; seen again, it is read at once', async () => {
  const f = await feedOf();
  f.feed.show(false);
  await f.pass(60_000);
  assert.equal(f.reads.length, 0);
  f.feed.show(true);
  assert.deepEqual(f.reads, [60_000]);
  await f.answer(state(20));
  f.feed.stop();
  f.push(21, 20);
  await f.pass(60_000);
  assert.deepEqual([f.reads.length, f.feed.body.seq, f.left()], [1, 20, 1]);
});
