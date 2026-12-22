// Tests for live.js: a figure follows its events while the stream is open, reads its endpoint once at the start and
// after a reconnect, and polls only while the stream is down (never while it is paused); rows bursts are folded; text is set only when changed.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { follow, onRows, jobOf, carOf, setText, patchFigures, liveWords, usualRows, mergeRows, rowsSignature, rowsWait } from '../live.js';
import * as F from '../fullrebuild.js';

function fakeTimers() {
  let now = 0, seq = 0;
  const due = new Map();
  return {
    setTimeout(f, ms) { const id = ++seq; due.set(id, { at: now + ms, f }); return id; },
    clearTimeout(id) { due.delete(id); },
    async advance(ms) {
      const end = now + ms;
      for (;;) {
        const next = [...due.entries()].sort((a, b) => a[1].at - b[1].at)[0];
        if (!next || next[1].at > end) break;
        now = next[1].at;
        due.delete(next[0]);
        next[1].f();
        await new Promise((r) => setImmediate(r));
      }
      now = end;
    },
    pending: () => due.size,
  };
}

function fakeApi(state = 'connecting') {
  const subs = new Set();
  const api = {
    state,
    events(onEvent, opts) {
      const sub = { onEvent, opts };
      subs.add(sub);
      opts.onStatus?.({ state: api.state });
      return () => subs.delete(sub);
    },
    setState(s) { api.state = s; for (const x of subs) x.opts.onStatus?.({ state: s }); },
    fire(type, data) { for (const x of subs) if (!x.opts.types || x.opts.types.includes(type)) x.onEvent({ type, data }); },
    subs,
  };
  return api;
}

const tick = () => new Promise((r) => setImmediate(r));

test('open stream: one read, then events only, no polling', async () => {
  const api = fakeApi('open');
  const t = fakeTimers();
  let loads = 0;
  const seen = [];
  const f = follow(api, {
    type: 'job', match: jobOf('full_rebuild'), pick: (d) => d.status, timers: t,
    load: async () => { loads++; return { state: 'running', logs: { done: 1, total: 10 } }; },
    onValue: (v, how) => seen.push([how, v.logs.done]), pollMs: 2000,
  });
  await tick();
  assert.equal(loads, 1, 'read once at the start');
  api.fire('job', { kind: 'compaction', id: '', status: {} });
  api.fire('job', { kind: 'full_rebuild', id: '', status: { state: 'running', logs: { done: 5, total: 10 } } });
  await t.advance(60000);
  assert.equal(loads, 1, 'no polling while the stream is open');
  assert.deepEqual(seen, [['load', 1], ['event', 5]]);
  assert.equal(f.live, true);
  f.stop();
  assert.equal(api.subs.size, 0);
});

test('a read started before an event applied does not overwrite it', async () => {
  const api = fakeApi('open');
  const t = fakeTimers();
  let finish;
  const seen = [];
  const f = follow(api, {
    type: 'job', timers: t, pollMs: null,
    load: () => new Promise((r) => { finish = r; }),
    onValue: (v, how) => seen.push([how, v.progress]),
  });
  api.fire('job', { progress: 90 });
  finish({ progress: 10 });
  await tick();
  assert.deepEqual(seen, [['event', 90]]);
  assert.equal(f.value.progress, 90);
  f.stop();
});

test('a read an event overtook is kept with the event put over it (overtaken), and read once', async () => {
  const api = fakeApi('open');
  const t = fakeTimers();
  let finish, loads = 0;
  const seen = [];
  const f = follow(api, {
    type: 'job', timers: t, pollMs: null,
    load: () => { loads++; return new Promise((r) => { finish = r; }); },
    overtaken: (read, ev) => ({ ...read, progress: ev.progress }),
    onValue: (v, how) => seen.push([how, v.progress, v.categories]),
  });
  api.fire('job', { progress: 90 });
  finish({ progress: 10, categories: 5 });
  await tick();
  assert.deepEqual(seen, [['event', 90, undefined], ['load', 90, 5]]);
  assert.equal(loads, 1);
  f.stop();
});

test('stream down: polls; back up: reads once to catch up and stops polling', async () => {
  const api = fakeApi('reconnecting');
  const t = fakeTimers();
  let loads = 0;
  const f = follow(api, { type: 'health', match: carOf('c1'), pick: (d) => d.health, timers: t,
    load: async () => { loads++; return { logs_waiting: loads }; }, pollMs: 1000 });
  await tick();
  assert.equal(loads, 1);
  await t.advance(3500);
  assert.equal(loads, 4, 'the fallback reads every second');
  api.setState('open');
  await tick();
  assert.equal(loads, 5, 'one read after the reconnect');
  await t.advance(10000);
  assert.equal(loads, 5, 'then none');
  api.fire('health', { car: 'c2', health: { logs_waiting: 99 } });
  assert.notEqual(f.value.logs_waiting, 99, 'another car is not this one');
  api.fire('health', { car: 'c1', health: { logs_waiting: 42 } });
  assert.equal(f.value.logs_waiting, 42);
  f.stop();
});

test('initial: the value the page has just read is the first one, not read again', async () => {
  for (const state of ['open', 'connecting']) {
    const api = fakeApi(state);
    const t = fakeTimers();
    let loads = 0;
    const seen = [];
    const f = follow(api, { type: 'job', timers: t, load: async () => { loads++; return { n: loads }; }, initial: { n: 0 },
      onValue: (v, how) => seen.push([how, v.n]), pollMs: 1000 });
    await tick();
    assert.equal(loads, 0, `${state}: no read at the start`);
    assert.deepEqual(f.value, { n: 0 });
    assert.deepEqual(seen, [], `${state}: the page painted it already`);
    if (state === 'connecting') {
      await t.advance(1000);
      assert.equal(loads, 1, 'the fallback reads go on as before');
      api.setState('open');
      await tick();
      assert.equal(loads, 2, 'and the read after the stream comes up');
    }
    f.stop();
  }
});

test('the Overview\'s Now: read only as the stream opens again, never while it is down, dropped when the car\'s now came first', async () => {
  // as pages/car.js follows it: the page has read /now, the stream is open
  const api = fakeApi('open');
  const t = fakeTimers();
  let loads = 0, finish = null;
  const seen = [];
  const f = follow(api, {
    type: 'now', match: (d) => d?.car === 'c1' && !!d.now, timers: t, initial: { soc: 50 }, pollMs: () => null,
    load: () => { loads++; return new Promise((r) => { finish = r; }); },
    onValue: (v, how) => { if (how === 'load') seen.push(v.soc); },
  });
  await tick();
  assert.equal(loads, 0, 'the page has just read it');
  // a server restart: no read while the stream is down, however long
  api.setState('reconnecting');
  await t.advance(120000);
  api.setState('connecting');
  await t.advance(5000);
  assert.equal(loads, 0, 'nothing read while the stream is down');
  // open again: read once, and shown
  api.setState('open');
  assert.equal(loads, 1, 'read as the stream opens again');
  api.fire('now', { car: 'c2', now: { soc: 1 } });
  finish({ soc: 61 });
  await tick();
  assert.deepEqual(seen, [61], 'another car\'s now overtakes nothing');
  await t.advance(60000);
  assert.equal(loads, 1, 'never read while the stream is open');
  // again, with the car's own now (its whole one, the first on a new stream) in before the read: the read is older
  api.setState('reconnecting');
  api.setState('open');
  api.fire('now', { car: 'c1', now: { soc: 70 } });
  finish({ soc: 65 });
  await tick();
  assert.equal(loads, 2);
  assert.deepEqual(seen, [61], 'a read the car\'s now overtook is dropped');
  f.stop();
});

test('the Overview\'s Now with the stream\'s Nows as it opens: no read when the car\'s came, a read when not, or when `nows` never comes', async () => {
  // as pages/car.js follows it: the page has read /now, the stream is open
  const api = fakeApi('open');
  const t = fakeTimers();
  let loads = 0;
  const seen = [];
  const f = follow(api, {
    type: 'now', match: (d) => d?.car === 'c1' && !!d.now, timers: t, initial: { soc: 50 }, pollMs: () => null,
    settle: 'nows', settleMs: 10000,
    load: async () => { loads++; return { soc: 60 + loads }; },
    onValue: (v, how) => seen.push([how, how === 'event' ? v.now.soc : v.soc]),
  });
  await tick();
  assert.equal(loads, 0, 'the page has just read it');
  // a server restart; the stream opens again and sends the car's newest Now, then `nows`: nothing read
  api.setState('reconnecting');
  api.setState('open');
  await tick();
  assert.equal(loads, 0, 'not read before `nows`');
  api.fire('now', { car: 'c2', now: { soc: 1 } });
  api.fire('now', { car: 'c1', now: { soc: 70 } });
  api.fire('nows', { complete: true });
  await t.advance(60000);
  assert.equal(loads, 0, 'the car\'s Now came as the stream opened: no read');
  assert.deepEqual(seen, [['event', 70]]);
  // again, the server just started (it had no Now of the car to send): read once `nows` came
  api.setState('reconnecting');
  api.setState('open');
  api.fire('now', { car: 'c2', now: { soc: 2 } });
  api.fire('nows', { complete: false });
  await tick();
  assert.equal(loads, 1, 'read: none of the car came');
  assert.deepEqual(seen.at(-1), ['load', 61]);
  api.fire('nows', { complete: true });
  await t.advance(60000);
  assert.equal(loads, 1, 'a later `nows` (a car list changed) reads nothing');
  // and a stream that never says `nows`: read after the wait
  api.setState('reconnecting');
  api.setState('open');
  await t.advance(9999);
  assert.equal(loads, 1);
  await t.advance(1);
  assert.equal(loads, 2, 'read once the wait is over');
  // down before `nows`: nothing read for that opening
  api.setState('reconnecting');
  api.setState('open');
  api.setState('reconnecting');
  await t.advance(60000);
  assert.equal(loads, 2, 'down again before `nows`: no read');
  f.stop();
  assert.equal(t.pending(), 0, 'nothing left waiting');
});

test('`settleRead` reads once `nows` came even though its own now came first (more on the endpoint)', async () => {
  const api = fakeApi('open');
  const t = fakeTimers();
  let loads = 0;
  let plugged = true;
  const seen = [];
  const f = follow(api, {
    type: 'now', match: (d) => d?.car === 'c1' && !!d.now, timers: t, initial: { soc: 50 }, pollMs: () => null,
    settle: 'nows', settleMs: 10000, settleRead: () => plugged,
    load: async () => { loads++; return { soc: 60 + loads, wall_connector: { amps: 16 } }; },
    onValue: (v, how) => seen.push(how),
  });
  await tick();
  api.setState('reconnecting');
  api.setState('open');
  api.fire('now', { car: 'c1', now: { soc: 70 } });
  api.fire('nows', { complete: true });
  await tick();
  assert.equal(loads, 1, 'plugged in: read for what only the endpoint carries');
  assert.deepEqual(seen, ['event', 'load']);
  // unplugged: the car's now came, nothing read
  plugged = false;
  api.setState('reconnecting');
  api.setState('open');
  api.fire('now', { car: 'c1', now: { soc: 71 } });
  api.fire('nows', { complete: true });
  await t.advance(60000);
  assert.equal(loads, 1, 'unplugged: no read');
  f.stop();
});

test('a read that fails while the stream is open is made again until it is answered, however many events come', async () => {
  const api = fakeApi('open');
  const t = fakeTimers();
  let loads = 0, status = 503;
  const seen = [], errors = [];
  const f = follow(api, { type: 'now', timers: t, pollMs: () => null, onValue: (v, how) => seen.push([how, v.n]), onError: (e) => errors.push(e.status),
    load: async () => { loads++; if (status) throw Object.assign(new Error('made up'), { status }); return { n: loads }; } });
  await tick();
  assert.equal(loads, 1);
  for (let i = 0; i < 4; i++) { await t.advance(1000); api.fire('now', { n: 0 }); }
  assert.equal(loads, 1);
  await t.advance(1000);
  assert.equal(loads, 2, 'after 5 s, though events came');
  await t.advance(9999);
  assert.equal(loads, 2);
  status = 0;
  await t.advance(1);
  assert.equal(loads, 3, 'and 10 s after that');
  assert.deepEqual(seen.at(-1), ['load', 3]);
  assert.deepEqual(errors, [503, 503]);
  await t.advance(600000);
  assert.equal(loads, 3, 'answered: no more');
  // what is not there is not asked for again
  status = 404;
  await f.refresh();
  await t.advance(600000);
  assert.equal(loads, 4);
  f.stop();
  assert.equal(t.pending(), 0);
});

test('status updates while still down keep the planned read', async () => {
  const api = fakeApi('connecting');
  const t = fakeTimers();
  let loads = 0;
  follow(api, { type: 'health', timers: t, load: async () => { loads++; return {}; }, pollMs: 5000 });
  await tick();
  for (let i = 0; i < 6; i++) { await t.advance(2000); api.setState(i % 2 ? 'connecting' : 'reconnecting'); }
  assert.equal(loads, 3, 'a read every 5 s however often the stream retries');
});

test('pollMs as a function: slower when idle, none when null', async () => {
  const api = fakeApi('closed');
  const t = fakeTimers();
  let loads = 0, state = 'running';
  follow(api, { type: 'job', timers: t, load: async () => { loads++; return { state }; },
    pollMs: (s) => (s?.state === 'running' ? 2000 : null) });
  await tick();
  await t.advance(4100);
  assert.equal(loads, 3);
  state = 'done';
  await t.advance(2000);
  assert.equal(loads, 4);
  await t.advance(60000);
  assert.equal(loads, 4, 'nothing to poll for once done');
});

test('a paused stream (a tab nobody looks at): nothing is read, and once it opens again one read', async () => {
  const api = fakeApi('open');
  const t = fakeTimers();
  let loads = 0;
  const f = follow(api, { type: 'job', timers: t, load: async () => { loads++; return {}; }, pollMs: 1000 });
  await tick();
  assert.equal(loads, 1);
  api.setState('paused');
  await t.advance(60 * 60_000);
  assert.equal(loads, 1);
  assert.equal(t.pending(), 0, 'nothing is left waiting');
  api.setState('connecting');
  api.setState('open');
  await tick();
  assert.equal(loads, 2);
  // paused in an outage: the reads that stood in for the stream end too, and go on when it is looked at again
  api.setState('reconnecting');
  await t.advance(2500);
  assert.equal(loads, 4);
  api.setState('paused');
  await t.advance(60_000);
  assert.equal(loads, 4);
  api.setState('reconnecting');
  await t.advance(1000);
  assert.equal(loads, 5);
  f.stop();
  assert.equal(t.pending(), 0);
  assert.equal(liveWords({ state: 'paused' }).text, 'Connecting');
});

test('rows of a log alone, and several events taken as one', () => {
  const log = (from_ms, to_ms) => ({ car: 'c1', kinds: ['drives', 'charges', 'states', 'visits'], from_ms, to_ms });
  const price = { car: 'c1', kinds: ['charges'], from_ms: 40, to_ms: 50 };
  assert.equal(usualRows(log(1, 2)), true);
  assert.equal(usualRows({ kinds: ['visits', 'states', 'charges', 'drives'] }), true, 'in any order');
  for (const d of [price, { kinds: ['drives', 'charges', 'states', 'visits', 'updates'] }, { kinds: ['drives', 'states'] }, {}, null]) assert.equal(usualRows(d), false);
  assert.deepEqual(mergeRows(mergeRows(null, log(100, 200)), log(50, 300)), { usual: true, from_ms: 50, to_ms: 300 });
  // a price change among the logs is not lost, wherever it came
  assert.deepEqual([log(100, 200), price, log(100, 210)].reduce(mergeRows, null), { usual: false, from_ms: 40, to_ms: 210 });
  assert.deepEqual([price, log(100, 200)].reduce(mergeRows, null), { usual: false, from_ms: 40, to_ms: 200 });
  assert.deepEqual([{ kinds: ['drives'] }, log(100, 200)].reduce(mergeRows, null), { usual: false, from_ms: null, to_ms: null });
});

test('what today\'s rows say has started or ended', () => {
  const drive = { id: 'drive:5', kind: 'drive', flags: { in_progress: true }, distance_km: 3 };
  const parked = { id: 'parked:1', kind: 'parked', flags: null };
  const was = rowsSignature([drive, parked]);
  assert.equal(rowsSignature([{ ...drive, distance_km: 9 }, { id: 'gap:7', kind: 'gap' }, parked]), was, 'the drive goes on, and a log is being added');
  assert.notEqual(rowsSignature([{ ...drive, flags: { in_progress: false } }, parked]), was, 'it ended');
  assert.notEqual(rowsSignature([{ id: 'charge:8', kind: 'charge', flags: { in_progress: true } }, drive, parked]), was, 'a charge began');
  assert.ok(rowsSignature([]), 'an empty day is an answer too');
});

test('when the charts of a period are drawn again for rows', () => {
  const MIN = 60_000, HOUR = 60 * MIN, NOW = 1_800_000_000_000;
  const day = { period: { from_ms: NOW - 24 * HOUR, to_ms: NOW }, moves: true, stepMs: 2 * MIN };
  const log = { usual: true, from_ms: NOW - 6 * HOUR, to_ms: NOW };
  assert.equal(rowsWait({ ...day, rows: log, news: false, sinceMs: 30_000 }), 90_000, 'a log alone waits, however far back its span starts');
  assert.equal(rowsWait({ ...day, rows: log, news: false, sinceMs: 10 * MIN }), 0);
  assert.equal(rowsWait({ ...day, rows: log, news: true, sinceMs: 0 }), 0, 'something started or ended');
  assert.equal(rowsWait({ ...day, rows: { ...log, usual: false }, news: false, sinceMs: 0 }), 0, 'a price');
  // a period between two fixed times: only what reaches it
  const past = { period: { from_ms: NOW - 72 * HOUR, to_ms: NOW - 48 * HOUR }, moves: false, stepMs: 2 * MIN, sinceMs: 0 };
  assert.equal(rowsWait({ ...past, rows: log, news: true }), null);
  assert.equal(rowsWait({ ...past, rows: { usual: false, from_ms: NOW - 90 * HOUR, to_ms: NOW - 72 * HOUR }, news: true }), null);
  assert.equal(rowsWait({ ...past, rows: { usual: false, from_ms: NOW - 50 * HOUR, to_ms: NOW }, news: false }), 0);
  assert.equal(rowsWait({ ...past, rows: { usual: true, from_ms: null, to_ms: null }, news: false }), 2 * MIN);
  assert.equal(rowsWait({ ...past, rows: { usual: false, from_ms: 0, to_ms: Number.MAX_SAFE_INTEGER }, news: false }), 0, 'after a time without a stream');
});

test('rows bursts are folded into one read', async () => {
  const api = fakeApi('open');
  const t = fakeTimers();
  const runs = [];
  onRows(api, { car: 'c1', kinds: ['drives'], waitMs: 1000, run: (d) => runs.push(d.kinds), timers: t });
  api.fire('rows', { car: 'c1', kinds: ['drives'] });
  api.fire('rows', { car: 'c2', kinds: ['drives'] });
  api.fire('rows', { car: 'c1', kinds: ['charges'] });
  await t.advance(500);
  api.fire('rows', { car: 'c1', kinds: ['states', 'drives'] });
  await t.advance(999);
  assert.equal(runs.length, 0);
  await t.advance(1);
  assert.deepEqual(runs, [['states', 'drives']]);
});

test('text is set only when it changed', () => {
  const el = { textContent: '1 of 2', writes: 0 };
  const proxy = new Proxy(el, { set(o, k, v) { if (k === 'textContent') o.writes++; o[k] = v; return true; } });
  assert.equal(setText(proxy, '1 of 2'), false);
  assert.equal(setText(proxy, '2 of 2'), true);
  assert.equal(el.writes, 1);
  const a = { textContent: 'x', getAttribute: () => 'a' };
  const b = { textContent: 'y', getAttribute: () => 'b' };
  assert.equal(patchFigures({ querySelectorAll: () => [a, b] }, { a: 'x', b: 'z' }), 1);
  assert.equal(b.textContent, 'z');
  assert.equal(liveWords({ state: 'open' }).tone, 'live');
  assert.equal(liveWords({ state: 'reconnecting' }).tone, 'wait');
});

test('the rebuild panel from the screenshot: the bar follows the logs, days and data fill in, speed and time left show', () => {
  const NOW = Date.UTC(2026, 10, 22, 12);
  // what the server sent before the fix: no bytes of the decoded logs, no days yet
  const old = { state: 'running', phase: 'decoding', cars_total: 1, car: 'c1', logs: { done: 634, total: 20494 },
    days: { done: 0, total: 0 }, bytes: { done: 0, total: 134e6 }, rate_bytes_per_s: null, eta_ms: null,
    last_progress_ms: NOW - 1000, errors: [] };
  assert.equal(F.percent(old), 3, 'the logs, not the bytes, give the percent');
  assert.equal(F.fraction(old), 0.03);
  const by = (s) => Object.fromEntries(F.lines(s, NOW).map((l) => [l.key, l.text]));
  assert.equal(by(old).days, 'Counted as each day’s logs are decoded', 'never blank while running');
  assert.equal(by(old).rate, 'Working out the speed');
  // what it sends now
  const now = { ...old, percent: 3, days: { done: 0, total: 412 }, bytes: { done: 4.1e6, total: 134e6 },
    rate_bytes_per_s: 410e3, rate_logs_per_s: 63.4, eta_ms: 313000 };
  assert.equal(F.percent(now), 3);
  assert.equal(by(now).logs, '634 of 20,494');
  assert.equal(by(now).days, '0 of 412', 'each day counted once its logs are decoded: no note that it waits');
  assert.equal(by({ ...now, days: { done: 12, total: 412 } }).days, '12 of 412', 'climbing while the logs are decoded');
  assert.equal(F.percent({ ...now, days: { done: 400, total: 412 } }), 3, 'the logs still give the percent while decoding');
  assert.equal(by({ ...now, phase: 'days', days: { done: 5, total: 412 } }).days, '5 of 412');
  assert.equal(by(now).bytes, '4.1 MB of 134 MB');
  assert.equal(by(now).rate, '410 kB/s · 63 logs/s · about 5 min left');
  const days = { ...now, phase: 'days', percent: undefined, days: { done: 103, total: 412 }, rate_bytes_per_s: null,
    rate_logs_per_s: null, rate_days_per_s: 2.5, eta_ms: 124000 };
  assert.equal(F.percent(days), 25, 'then the days give it');
  assert.equal(by(days).rate, '2.5 days/s · about 2 min left');
});

test('the rebuild panel is the same in the instrument pack: its copy of fullrebuild.js is identical', async () => {
  const { readFileSync } = await import('node:fs');
  const here = (p) => new URL(p, import.meta.url);
  const own = readFileSync(here('../fullrebuild.js'), 'utf8');
  assert.equal(readFileSync(here('../../packs/instrument/web/shared/fullrebuild.js'), 'utf8'), own);
  assert.ok(!own.includes('counted once the logs are decoded'), 'the days count while the logs are decoded');
});
