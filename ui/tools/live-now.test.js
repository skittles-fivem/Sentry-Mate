// A car's live stream on its Overview (ui/packs/instrument/web/pages/live-now.js and car.js, the switch in
// settings-cars.js), on the dev API server (made-up cars):
//   - the words: green "Live · 4 s ago" while a frame came in the last 15 s by the server's clock (the Stream Deck's window too), amber "Live stream
//     stopped 1 min ago · showing Tesla API / SMO" after (the car's other inputs); without a stream the same place
//     says near-live, not live, asleep or offline, by the server's clock only; the note says the values are live
//     instead of how long the logs take;
//   - in Chromium, on a desktop (1440 x 900) and a phone (390 x 844): the pill on the Now, each value of the stream
//     not marked one by one, the note replaced, nothing wider than the screen; stopped, the amber pill and the logs'
//     note again, no value marked; the Overview switch under the Live stream switch (disabled with a note while the
//     stream is off, on with it, off and on at a click, off with the stream), and the Overview's pill once a frame came
//     ("Live stream not shown here", linking to the switch, while it is off).
// SHOTS=<folder> saves livenow-desktop.png, livenow-phone.png and livenow-setting.png there.
// Run: node --test ui/tools/live-now.test.js. The page part is skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { pathToFileURL } = require('url');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
const MODULE = pathToFileURL(path.join(UI_DIR, 'packs', 'instrument', 'web', 'pages', 'live-now.js')).href;
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const SHOTS = process.env.SHOTS || null;
const H = { 'X-Sentry-Mate': '1' };
const PASSWORD = 'sentry-mate-dev';
const T = 1_800_000_000_000;
const INPUTS = [{ kind: 'tesla_api' }, { kind: 'smo' }];

test('the pill says live while a frame is fresh by the server clock, stopped after, and nothing without a stream', async () => {
  const { livePill, liveNote, isLive, LIVE_FRESH_MS } = await import(MODULE);
  const live = (age, state = 'live') => ({ state, last_frame_ms: T - age, arrived_ms: T - age, age_s: Math.floor(age / 1000), every_s: 5 });
  assert.equal(livePill(null, T, INPUTS), null);
  assert.equal(livePill(undefined, T, INPUTS), null);
  assert.deepEqual([livePill(live(4000), T, INPUTS).tone, livePill(live(4000), T, INPUTS).text], ['live', 'Live · 4 s ago']);
  // the boundary: 15 s (the server's window, the Stream Deck's too) is live, a millisecond more is not, even before
  // the server's "stopped" Now came
  assert.equal(LIVE_FRESH_MS, 15_000);
  assert.equal(isLive(live(15_000), T), true);
  assert.equal(isLive(live(15_001), T), false);
  assert.equal(livePill(live(15_001), T, INPUTS).state, 'stopped');
  // stopped: amber, how long ago, and what is shown instead (the car's other inputs, in their order)
  const s = livePill(live(65_000, 'stopped'), T, [{ kind: 'smo_live' }, ...INPUTS]);
  assert.deepEqual([s.tone, s.text], ['warm', 'Live stream stopped 1 min ago · showing Tesla API / SMO']);
  assert.equal(livePill(live(30_000, 'stopped'), T, []).text, 'Live stream stopped 30 s ago · showing the stored values');
  // a stream the server says stopped is not live however recent its frame
  assert.equal(isLive(live(2000, 'stopped'), T), false);
  // the server's clock, never the browser's: an arrival in "the future" is 0 s ago, not negative
  assert.equal(livePill(live(-3000), T, INPUTS).text, 'Live · 0 s ago');
  // the note replaces the logs' delay only while live
  assert.match(liveNote(live(1000), T), /^Live from the car's stream, about every 5 s;/);
  assert.match(liveNote({ ...live(1000), every_ms: 250, every_s: 1 }, T), /^Live from the car's stream, as the values change, up to 4 times a second;/);
  assert.equal(liveNote(live(20_000, 'stopped'), T), null);
  assert.equal(liveNote(null, T), null);
});

test('a stream the Overview does not show: a neutral "not shown here" while it sends, then the status without a stream', async () => {
  const { livePill, liveStatus, hiddenPill, isLive, liveNote, liveOverdue, LIVE_FRESH_MS } = await import(MODULE);
  const hidden = (age) => ({ state: 'hidden', last_frame_ms: T - age, arrived_ms: T - age, age_s: Math.floor(age / 1000), every_ms: 250, every_s: 1 });
  const p = livePill(hidden(3000), T, INPUTS);
  assert.deepEqual([p.tone, p.state, p.text, p.age, p.spoken], ['plain', 'hidden', 'Live stream not shown here · showing Tesla API / SMO', null, 'Live stream not shown here']);
  assert.match(p.title, /Show on the Overview/);
  assert.match(p.title, /Settings: Cars/);
  // the values are not live, the note stays the logs', and no "stopped" read is asked for
  assert.equal(isLive(hidden(3000), T), false);
  assert.equal(liveNote(hidden(3000), T), null);
  assert.equal(liveOverdue(hidden(60_000), T), false);
  // the status beside the name says it, whatever the inputs
  const n = { state: 'parked', at_ms: T - 3000, inputs: [{ kind: 'smo', last_ms: T - 70_000, received_ms: T - 60_000 }], live: hidden(3000) };
  assert.equal(liveStatus(n, T).state, 'hidden');
  // up to the window by the server's clock; after it, as without a stream (the frame is old: not known to send)
  assert.equal(hiddenPill(hidden(LIVE_FRESH_MS), T).state, 'hidden');
  assert.equal(hiddenPill(hidden(LIVE_FRESH_MS + 1), T), null);
  assert.equal(livePill(hidden(LIVE_FRESH_MS + 1), T, INPUTS), null);
  assert.notEqual(liveStatus({ ...n, live: hidden(LIVE_FRESH_MS + 1) }, T).state, 'hidden');
  assert.equal(hiddenPill({ state: 'live', arrived_ms: T }, T), null);
});

test('while the page\'s push stream is down, /now is read every live window while the Now has a live part, else never', async () => {
  const { livePollMs, LIVE_FRESH_MS } = await import(MODULE);
  assert.equal(livePollMs(null), null);
  assert.equal(livePollMs(undefined), null);
  for (const state of ['live', 'stopped', 'hidden']) assert.equal(livePollMs({ state, arrived_ms: T }), LIVE_FRESH_MS, state);
  // follow() asks pollMs after each read: the car page's Now held then (a stream that stopped for good: no more reads)
  const { follow } = await import(pathToFileURL(path.join(UI_DIR, 'packs', 'instrument', 'web', 'shared', 'live.js')).href);
  const timers = [];
  const fake = { setTimeout: (f, ms) => { timers.push({ f, ms }); return timers.length; }, clearTimeout: () => {} };
  let now = { live: { state: 'live', arrived_ms: T } };
  let reads = 0;
  // (the push stream down: no status, no events)
  const api = { events: () => () => {}, signal: null };
  follow(api, { type: 'now', match: () => true, load: async () => { reads += 1; return {}; }, initial: now,
    pollMs: () => livePollMs(now?.live), timers: fake });
  assert.ok(timers.some((t) => t.ms === LIVE_FRESH_MS), `a read every ${LIVE_FRESH_MS} ms: ${JSON.stringify(timers.map((t) => t.ms))}`);
  now = { live: null };
  const n = timers.length;
  await timers.find((t) => t.ms === LIVE_FRESH_MS).f();
  await new Promise((r) => setImmediate(r));
  assert.ok(reads >= 1, 'read');
  assert.ok(!timers.slice(n).some((t) => t.ms === LIVE_FRESH_MS), 'no more reads once the Now has no live part');
});

test('the car page: a hidden stream links an admin to its switch, and its Now is polled by livePollMs while the stream is down', () => {
  const fs = require('fs');
  const car = fs.readFileSync(path.join(UI_DIR, 'packs', 'instrument', 'web', 'pages', 'car.js'), 'utf8');
  assert.match(car, /lp\.state === 'hidden' && ctx\.admin \? panelLink\(`\$\{state\.buildUrl\('settings-cars', \{ car: cid \}\)\}#live-overview`/);
  assert.match(car, /pollMs: \(\) => livePollMs\(now\?\.live\)/);
  assert.ok(!/pollMs: \(\) => null/.test(car), 'never "no fallback read" for the Now');
  // the settings page's "Streaming now" and its note keep the same window
  const settings = fs.readFileSync(path.join(UI_DIR, 'packs', 'instrument', 'web', 'pages', 'settings-cars.js'), 'utf8');
  assert.match(settings, /const LIVE_NOW_MS = LIVE_FRESH_MS;/);
  assert.match(settings, /id: 'live-overview'/);
});

test('the status beside the name says whether the values are live in every case, stream or not', async () => {
  const { liveStatus, livePill, behindWords, lagSentence, logLagS, NEAR_LIVE_MS, NEAR_HOLD_MS } = await import(MODULE);
  const live = (age, state = 'live') => ({ state, last_frame_ms: T - age, arrived_ms: T - age, age_s: Math.floor(age / 1000), every_ms: 250, every_s: 1 });
  // a parked, plugged-in car with SMO logs 11 s behind and the Tesla API and TeslaFi just now (the owner's case): SMO's
  // newest value recorded 12 s ago, its log in 1 s ago (the server's clock)
  const base = {
    state: 'parked', stale: false, since_ms: T - 3_600_000, at_ms: T - 2000, received_ms: T - 1000, delay_s: 11.2,
    inputs: [{ kind: 'smo', last_ms: T - 12_000, received_ms: T - 1000 }, { kind: 'tesla_api', last_ms: T - 2000, received_ms: T - 1500 },
      { kind: 'teslafi_api', last_ms: T - 3000, received_ms: T - 2500 }],
    live: null,
  };
  // (the ages in the inputs line's words, whose spaces before a unit do not break: compared with plain ones here)
  const plain = (s) => (typeof s === 'string' ? s.replace(/\u00a0/g, ' ') : s);
  const at = (over, opts) => { const s = liveStatus({ ...base, ...over }, T, opts); return { ...s, text: plain(s.text), age: plain(s.age), title: plain(s.title) }; };
  const smoAt = (last, rcv) => ({ kind: 'smo', last_ms: last, received_ms: rcv });
  // the live stream: exactly the pill it always was, green while fresh, amber once stopped
  assert.deepEqual(at({ live: live(2000) }), livePill(live(2000), T, base.inputs));
  assert.deepEqual([at({ live: live(2000) }).state, at({ live: live(2000) }).tone, at({ live: live(2000) }).text, at({ live: live(2000) }).age], ['live', 'live', 'Live · 2 s ago', '2 s ago']);
  const stopped = at({ live: live(65_000, 'stopped') });
  assert.deepEqual([stopped.state, stopped.tone, stopped.text, stopped.age], ['stopped', 'warm', 'Live stream stopped 1 min ago · showing SMO / Tesla API / TeslaFi', '1 min ago']);
  // no stream shown (never switched on, or no frame in 10 min): never nothing. SMO's log came lately: near-live, by
  // how far behind its arrival (the server's clock) the logs' newest value is
  const near = at({});
  assert.deepEqual([near.state, near.tone, near.text, near.age, near.spoken], ['near', 'live', 'Near-live · SMO logs 11 s behind', '11 s', 'Near-live']);
  assert.match(near.title, /^Not a live stream: the values come from the car's SMO logs, which arrive about 11 s after the car records them/);
  assert.match(near.title, /no live stream from the car's CAN Bridge/);
  assert.match(near.title, /The top bar's "Connected" only says this page is connected to the server\./);
  // the ages in the inputs line's words ("just now"), the inputs by its names
  assert.match(near.title, /SMO just now, Tesla API just now, TeslaFi just now\.$/);
  // the lag is the log's own, not stretched by an API reading that came after it (the Now's delay_s is)
  assert.equal(at({ delay_s: 70, received_ms: T - 500 }).text, 'Near-live · SMO logs 11 s behind');
  assert.equal(logLagS({ ...base, delay_s: 70 }), 11);
  // an older server without SMO's own arrival: the Now's
  assert.equal(at({ inputs: [{ kind: 'smo', last_ms: T - 12_000, received_ms: null }], received_ms: T - 1000 }).text, 'Near-live · SMO logs 11 s behind');
  assert.equal(logLagS({ ...base, inputs: [] }), 11.2);
  // the car's clock an hour ahead and its logs stopped two hours ago, while the Tesla API still reads: never near-live
  // from SMO (its "newest value" an hour old by the car's clock, its log two hours old by the server's)
  const ahead = at({ inputs: [smoAt(T - 3_600_000, T - 7_200_000), { kind: 'tesla_api', last_ms: T - 600_000, received_ms: T - 600_000 }], delay_s: -3600 });
  assert.equal(ahead.state, 'not', JSON.stringify(ahead));
  // ... and with the logs still coming: a log recorded an hour "after" it arrived is not trusted either
  assert.equal(at({ inputs: [smoAt(T + 3_600_000, T - 1000)], delay_s: -3600 }).state, 'not');
  assert.equal(logLagS({ inputs: [smoAt(T + 3_600_000, T - 1000)], delay_s: -3600 }), null);
  // a log far behind (83 min) is not near-live however lately it arrived
  assert.equal(at({ inputs: [smoAt(T - 5_000_000, T - 1000)] }).state, 'not');
  // the boundary, by SMO's arrival: a minute ago is near, a millisecond more is not
  assert.equal(at({ inputs: [smoAt(T - NEAR_LIVE_MS - 5000, T - NEAR_LIVE_MS)] }).state, 'near');
  const not = at({ inputs: [smoAt(T - NEAR_LIVE_MS - 5000, T - NEAR_LIVE_MS - 1)], at_ms: T - NEAR_LIVE_MS - 5000 });
  assert.deepEqual([not.state, not.tone, not.text, not.age, not.spoken], ['not', 'plain', 'Not live · newest value from SMO, 1 min ago', '1 min ago', 'Not live']);
  // once near-live it holds a little longer (uploads a little over a minute apart do not flip it each time)
  const late = { inputs: [smoAt(T - 80_000, T - 75_000)] };
  assert.equal(at(late).state, 'not');
  assert.equal(at(late, { prev: 'near' }).state, 'near');
  assert.equal(at({ inputs: [smoAt(T - NEAR_HOLD_MS - 6000, T - NEAR_HOLD_MS - 1)] }, { prev: 'near' }).state, 'not');
  // SMO slow, but an API's reading came in the last minute: near-live from it, never "Not live · just now"
  const api = at({ inputs: [smoAt(T - 600_000, T - 590_000), { kind: 'teslafi_api', last_ms: T - 20_000, received_ms: T - 5000 }] });
  assert.deepEqual([api.state, api.tone, api.text], ['near', 'live', 'Near-live · TeslaFi just now']);
  assert.match(api.title, /read from TeslaFi in the last minute/);
  assert.match(api.title, /SMO logs are not coming in quickly now/);
  // TeslaFi's times read in the wrong zone (dated an hour ahead) while SMO is old: not near-live, and never the newest
  const fiAhead = at({ inputs: [smoAt(T - 600_000, T - 590_000), { kind: 'teslafi_api', last_ms: T + 3_600_000, received_ms: T - 5000 }], at_ms: T + 3_600_000 });
  assert.deepEqual([fiAhead.state, fiAhead.text], ['not', 'Not live · newest value from SMO, 10 min ago']);
  // a newest value stamped under a minute ago that did not come lately: no age after "Not live"
  const odd = at({ inputs: [{ kind: 'tesla_api', last_ms: T - 30_000, received_ms: T - 3_600_000 }] });
  assert.deepEqual([odd.state, odd.text, odd.age], ['not', 'Not live · newest value from Tesla API', null]);
  assert.match(odd.title, /clock may be off/);
  assert.equal(at({ inputs: [{ kind: 'tesla_api', last_ms: T - 240_000, received_ms: T - 239_000 }], at_ms: T - 240_000 }).text, 'Not live · newest value from Tesla API, 4 min ago');
  // no inputs listed: the Now's own newest time
  assert.equal(at({ inputs: [], at_ms: T - 7_200_000 }).text, 'Not live · newest value 2 h ago');
  // asleep and offline: "Not live", and the newest value's age (the header already says since when)
  const asleep = at({ state: 'asleep', since_ms: T - 600_000, inputs: [smoAt(T - 600_000, T - 590_000)], at_ms: T - 600_000 });
  assert.deepEqual([asleep.state, asleep.tone, asleep.text, asleep.spoken], ['asleep', 'plain', 'Not live · car asleep, newest value 10 min ago', 'Not live, car asleep']);
  const off = at({ stale: true, at_ms: T - 7_200_000, inputs: [smoAt(T - 7_200_000, T - 7_190_000)] });
  assert.deepEqual([off.state, off.tone, off.text, off.spoken], ['offline', 'warm', 'Not live · offline, newest value 2 h ago', 'Not live, car offline']);
  // nothing yet
  const none = at({ at_ms: null, inputs: [], state: 'unknown' });
  assert.deepEqual([none.state, none.text, none.age ?? null], ['none', 'Not live · no data yet', null]);
  // the stream wins over everything else while it is shown, asleep or not
  assert.equal(at({ state: 'asleep', live: live(1000) }).state, 'live');
  // one spoken text per state: the ages counting never change what a screen reader is told
  assert.equal(at({ inputs: [smoAt(T - 40_000, T - 1000)] }).spoken, near.spoken);
  assert.equal(api.spoken, near.spoken);
  // every age is a part of the text (the page boxes it so the pill keeps its width as it counts); no null, NaN
  for (const s of [near, not, api, odd, asleep, off, none, stopped]) {
    assert.ok(s.title && !/\bnull\b|undefined|NaN/.test(s.text + s.title), JSON.stringify(s));
    if (s.age) assert.ok(s.text.includes(s.age), JSON.stringify(s));
  }
  // the logs' delay in words
  assert.deepEqual([behindWords(11.4), behindWords(119), behindWords(150), behindWords(null), behindWords(-1)], ['11 s', '119 s', '3 min', null, null]);
  // from two hours on in hours and days, and a log that came that late is not how long logs take
  assert.deepEqual([behindWords(12000), behindWords(3 * 86400 + 7200)].map((s) => s.replace(/\u00a0/g, ' ')), ['3 h 20 min', '3 d 2 h']);
  assert.match(lagSentence(150), /^Logs arrive about 3 min after/);
  assert.match(lagSentence(null), /^Logs arrive about 75 s after/);
  assert.match(lagSentence(3 * 86400), /^The newest log came 3\sd after the car recorded it$/);
  // an older page's call without a Now
  assert.equal(liveStatus(null, T).state, 'none');
});

test('the values come as they change, up to four a second; the panels drawn between whole draws are those whose fields changed', async () => {
  const { liveRate, panelsFor, liveOverdue, LIVE_FAST_MS, LIVE_FRESH_MS } = await import(MODULE);
  assert.equal(liveRate({ every_ms: 250, every_s: 1 }), 'as the values change, up to 4 times a second');
  assert.equal(liveRate({ every_s: 5 }), 'about every 5 s', 'an older server');
  assert.equal(liveRate({ every_ms: 2000, every_s: 2 }), 'about every 2 s');
  assert.equal(liveRate(null), 'about every 5 s');
  assert.equal(LIVE_FAST_MS, 250);
  const set = (keys) => [...panelsFor(keys)].sort();
  // a frame's change: the speed, the inlet, the newest time, the inputs and the live part
  assert.deepEqual(set(['speed_kph', 'battery_inlet_c', 'at_ms', 'inputs', 'live']), ['gauge', 'inputs', 'live']);
  // what only ages waits for the next whole draw (once a second)
  assert.deepEqual(set(['at_ms', 'received_ms']), []);
  assert.deepEqual(set(['live']), ['inputs']);
  assert.deepEqual(set(['location']), ['live', 'marker', 'place']);
  // (what was left open or low, on the gauge; the route and the charge schedule, on the place card)
  assert.deepEqual(set(['tyres_kpa']), ['gauge', 'live']);
  assert.deepEqual(set(['off_can']), ['gauge', 'head', 'live', 'place']);
  // (the gauge's big %: what can be used now)
  assert.deepEqual(set(['usable_soc_pct']), ['gauge', 'live']);
  // (the gauge too: its cold snowflake)
  assert.deepEqual(set(['battery_c']), ['cold', 'gauge', 'live']);
  assert.deepEqual(set(['state']), ['banner', 'gauge', 'head', 'live', 'marker', 'place']);
  assert.deepEqual(set([]), []);
  // a page whose Now still says live long after its newest frame (the stopped Now lost) reads /now again
  const live = (age, state = 'live') => ({ state, last_frame_ms: T - age, arrived_ms: T - age, age_s: Math.floor(age / 1000), every_ms: 250, every_s: 1 });
  assert.equal(liveOverdue(live(LIVE_FRESH_MS + 5000), T), false);
  assert.equal(liveOverdue(live(LIVE_FRESH_MS + 5001), T), true);
  assert.equal(liveOverdue(live(60_000, 'stopped'), T), false, 'the server said so: nothing to read');
  assert.equal(liveOverdue(null, T), false);
});

test('the panels drawn between whole draws follow the values that changed, not the times a live Now restamps', async () => {
  const { changedKeys, panelsFor } = await import(MODULE);
  const held = {
    at_ms: 1000, speed_kph: { value: 50, at_ms: 1000, sources: [{ kind: 'smo_live' }] },
    battery_c: { value: 21, at_ms: 1000, sources: [{ kind: 'smo_live' }] },
    charge: { limit_pct: { value: 80, at_ms: 900 }, power_kw: null },
    live: { state: 'live', last_frame_ms: 1000, arrived_ms: 1100, age_s: 0, every_ms: 250, every_s: 1 },
    inputs: [{ kind: 'smo_live', last_ms: 1000, received_ms: 1100 }],
  };
  // a frame later, the same values: only the times moved
  const later = {
    at_ms: 1250, speed_kph: { value: 50, at_ms: 1250, sources: [{ kind: 'smo_live' }] },
    battery_c: { value: 21, at_ms: 1250, sources: [{ kind: 'smo_live' }] },
    live: { last_frame_ms: 1250, arrived_ms: 1350 },
    inputs: [{ kind: 'smo_live', last_ms: 1250, received_ms: 1350 }],
  };
  assert.deepEqual(changedKeys(held, later), []);
  assert.deepEqual([...panelsFor(changedKeys(held, later))], []);
  // the speed changed, a charge figure (merged by key) and the stream stopped
  const moved = { ...later, speed_kph: { value: 51, at_ms: 1250, sources: [{ kind: 'smo_live' }] }, charge: { limit_pct: { value: 90, at_ms: 1200 } }, live: { state: 'stopped' } };
  assert.deepEqual(changedKeys(held, moved).sort(), ['charge', 'live', 'speed_kph']);
  // a charge figure whose time alone moved, a value gone (null), a new field
  assert.deepEqual(changedKeys(held, { charge: { limit_pct: { value: 80, at_ms: 1250 } } }), []);
  assert.deepEqual(changedKeys(held, { battery_c: null, cabin_c: { value: 19, at_ms: 1250 } }).sort(), ['battery_c', 'cabin_c']);
  assert.deepEqual(changedKeys(null, { speed_kph: { value: 1, at_ms: 1 } }), ['speed_kph']);
});


function devServer(extra = []) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'),
      '--port', '0', '--freeze-clock', ...extra], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
    let out = '', err = '';
    const timer = setTimeout(() => { child.kill('SIGKILL'); reject(new Error(`no dev server in 60 s: ${err}`)); }, 60000);
    child.stderr.on('data', (d) => { err = (err + d).slice(-5000); });
    child.stdout.on('data', (d) => {
      out += d;
      const m = /listening on (http:\/\/\S+?)\/?\s/.exec(out);
      if (m) {
        clearTimeout(timer);
        resolve({ origin: m[1], stop: () => new Promise((r) => { child.once('exit', r); child.kill('SIGTERM'); }) });
      }
    });
    child.once('exit', (code) => { clearTimeout(timer); reject(new Error(`the dev server stopped (${code}): ${err}`)); });
  });
}

async function overview(context, origin) {
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.goto(`${origin}/cars/c1`);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 });
  return { page, errors };
}

// what the Now shows of the live stream: the pill, any value marked "Live stream", the Vehicle panel's note
const shown = (page) => page.evaluate(() => {
  const p = document.querySelector('.now-live');
  const note = [...document.querySelectorAll('.note')].find((n) => /Every signal/.test(n.textContent || ''));
  return {
    state: p?.dataset.state ?? null,
    // (the pill's age sits in a box with unseen copies of its widest shape: those are not its words)
    text: p ? (() => { const c = p.cloneNode(true); c.querySelectorAll('.steady-size').forEach((x) => x.remove()); return c.textContent.trim(); })() : '',
    // (the words "Live stream" beside a value: the pill and the inputs line say it once for the page)
    marked: [...document.querySelectorAll('.aged, dd')].filter((n) => /Live stream/.test(n.textContent)).length,
    titled: [...document.querySelectorAll('.aged[title]')].filter((n) => /live stream/i.test(n.title)).length,
    note: (note?.textContent || '').trim(),
    wide: document.scrollingElement.scrollWidth > window.innerWidth + 1,
  };
});

const VIEWS = [['desktop', { width: 1440, height: 900 }], ['phone', { width: 390, height: 844 }]];

test('a screen reader is told when the stream starts or stops, not each second the pill counts', async () => {
  const { livePill } = await import(MODULE);
  const live = (age, state = 'live') => ({ state, last_frame_ms: T - age, arrived_ms: T - age, age_s: Math.floor(age / 1000), every_s: 5 });
  const at = (age, state) => livePill(live(age, state), T, INPUTS);
  assert.notEqual(at(1000).text, at(4000).text);
  assert.equal(at(1000).spoken, 'Live stream on');
  assert.equal(at(4000).spoken, at(1000).spoken);
  assert.equal(at(30_000, 'stopped').spoken, 'Live stream stopped');
  assert.equal(at(90_000, 'stopped').spoken, at(30_000, 'stopped').spoken);
  // one text per state: what is shown instead (the car's inputs) changes the pill, never what is said
  const stopped = (inputs) => livePill(live(30_000, 'stopped'), T, inputs);
  assert.notEqual(stopped([{ kind: 'smo' }]).text, stopped(INPUTS).text);
  assert.equal(stopped([{ kind: 'smo' }]).spoken, stopped(INPUTS).spoken);
  assert.equal(stopped([]).spoken, stopped(INPUTS).spoken);
});

test('a car whose Overview shows its live stream: the green pill alone says so, the note replaced (desktop and phone)', { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer(['--live-now', 'live']);
  try {
    for (const [name, viewport] of VIEWS) {
      const context = await browser.newContext({ viewport, deviceScaleFactor: 1 });
      const { page, errors } = await overview(context, server.origin);
      await page.waitForSelector('.now-live[data-state="live"]', { timeout: 15000 });
      const s = await shown(page);
      assert.match(s.text, /^Live · [0-4] s ago$/, `${name}: ${JSON.stringify(s)}`);
      assert.equal(s.marked, 0, `${name}: no value repeats what the pill says: ${JSON.stringify(s)}`);
      assert.ok(s.titled >= 3, `${name}: a value of the stream says so when pointed at: ${JSON.stringify(s)}`);
      assert.match(s.note, /^Live from the car's stream, as the values change, up to 4 times a second;/, `${name}: ${s.note}`);
      assert.ok(!/Logs arrive about/.test(s.note), `${name}: not the logs' note: ${s.note}`);
      assert.ok(!/\bnull\b|undefined|NaN/.test(s.text + s.note), `${name}: ${JSON.stringify(s)}`);
      assert.equal(s.wide, false, `${name}: nothing wider than the screen`);
      // the inputs line names the stream first
      const first = await page.$eval('.now-inputs .src .src-text', (n) => n.textContent.trim());
      assert.equal(first, 'Live stream', `${name}`);
      // a screen reader: the pill is no live region (it counts each second); one that stays says the stream is on
      const said = () => page.evaluate(() => ({ pill: document.querySelector('.now-live')?.getAttribute('role') ?? null,
        status: document.querySelector('.now-live-say[role="status"]')?.textContent ?? null }));
      // (nothing is told as the page opens, the pill says it: only a change after, the stream coming on say)
      const sayNow = await said();
      assert.equal(sayNow.pill, null, `${name}`);
      assert.ok(['', 'Live stream on'].includes(sayNow.status), `${name}: ${sayNow.status}`);
      await page.evaluate(() => { window.__say = document.querySelector('.now-live-say'); window.__sayChanged = 0;
        new MutationObserver(() => { window.__sayChanged += 1; }).observe(window.__say, { childList: true, characterData: true, subtree: true }); });
      await page.waitForTimeout(2500);
      assert.deepEqual(await page.evaluate(() => [window.__sayChanged, document.querySelector('.now-live-say') === window.__say]), [0, true], `${name}`);
      if (SHOTS) {
        // (on the phone the server's notices fill the first screen: the Now's top is brought up, under the bar)
        if (name === 'phone') await page.$eval('.now-head', (n) => { n.scrollIntoView({ block: 'start' }); window.scrollBy(0, -64); });
        await page.screenshot({ path: path.join(SHOTS, `livenow-${name}.png`) });
      }
      assert.deepEqual(errors, [], `${name}`);
      await context.close();
    }
  } finally {
    await server.stop();
    await browser.close();
  }
});

test('a stream that stopped: the amber pill names what is shown instead, no value is marked, the logs\' note is back', { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer(['--live-now', 'stopped']);
  try {
    for (const [name, viewport] of VIEWS) {
      const context = await browser.newContext({ viewport, deviceScaleFactor: 1 });
      const { page, errors } = await overview(context, server.origin);
      await page.waitForSelector('.now-live[data-state="stopped"]', { timeout: 15000 });
      const s = await shown(page);
      assert.match(s.text, /^Live stream stopped 1 min ago · showing (SMO|Tesla API)( \/ (SMO|Tesla API))?$/, `${name}: ${JSON.stringify(s)}`);
      assert.equal(s.marked, 0, `${name}: no value of the stream once it stopped`);
      assert.match(s.note, /^Logs arrive about/, `${name}: ${s.note}`);
      assert.equal(s.wide, false, `${name}: the long pill wraps on the phone`);
      assert.deepEqual(errors, [], `${name}`);
      await context.close();
    }
  } finally {
    await server.stop();
    await browser.close();
  }
});

test('on a phone the status has the same room with and without its age, so what is below does not move', { skip: !playwright && 'Playwright is not installed', timeout: 120000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  try {
    const context = await browser.newContext({ viewport: { width: 390, height: 844 }, deviceScaleFactor: 3, isMobile: true, hasTouch: true });
    const { page } = await overview(context, server.origin);
    await page.waitForSelector('.now-live .steady');
    // (in one go: the page draws it again each second)
    const heights = await page.evaluate(() => {
      const box = document.querySelector('.now-inputs'), was = box.innerHTML;
      const of = (change) => { box.innerHTML = was; change(box.querySelector('.now-live .steady')); return box.getBoundingClientRect().height; };
      const all = [of(() => {}), of((el) => el.remove()), ...['just now', '59 min ago', '1 h ago'].map((t) => of((el) => { el.textContent = t; }))];
      box.innerHTML = was;
      return all;
    });
    assert.equal(new Set(heights).size, 1, heights.join());
  } finally {
    await server.stop();
    await browser.close();
  }
});

test('the Overview switch: under the Live stream switch, disabled until the stream is on, on with it, off and on at a click, off with the stream', { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  try {
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1 });
    const base = `${server.origin}/api/v1`;
    // no stream on: the Overview has no pill
    {
      const { page } = await overview(context, server.origin);
      assert.equal(await page.$('.now-live[data-state="live"], .now-live[data-state="stopped"]'), null, 'no stream pill without a stream');
      assert.match(await page.$eval('.now-live', (e) => e.dataset.state), /^(near|not|asleep|offline|none)$/, 'the status says what is shown instead');
      await page.close();
    }
    const page = await context.newPage();
    const errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    await page.goto(`${server.origin}/settings/cars/c1#live-stream`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-cars', null, { timeout: 30000 });
    await page.waitForSelector('#ll-overview-c1');
    const ov = () => page.evaluate(() => ({ checked: document.querySelector('#ll-overview-c1').checked, disabled: document.querySelector('#ll-overview-c1').disabled,
      label: (document.querySelector('label[for="ll-overview-c1"]')?.textContent || '').trim(), note: (document.querySelector('#live-overview .setting-note')?.textContent || '').trim() }));
    let o = await ov();
    assert.deepEqual([o.checked, o.disabled, o.label, o.note], [false, true, 'Show on the Overview (updates as the values change)', 'Turn the live stream on first.'], JSON.stringify(o));
    // the server refuses it too while the stream is off
    const r = await context.request.patch(`${base}/integrations/live-links/c1`, { headers: H, data: { overview: true } });
    assert.equal(r.status(), 409, await r.text());
    assert.equal((await r.json()).error.code, 'live_off');
    // the stream on (its password), then the Overview at a click: no password again
    const on = await context.request.patch(`${base}/integrations/live-links/c1`, { headers: H, data: { stream: true, confirm_password: PASSWORD } });
    assert.equal(on.status(), 200, await on.text());
    await page.reload();
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-cars', null, { timeout: 30000 });
    await page.waitForSelector('#ll-overview-c1:not([disabled])');
    // on with the stream
    assert.equal(await page.$eval('#ll-overview-c1', (e) => e.checked), true, 'on with the stream');
    // off at a click (no password), and the Overview says the stream is not shown there, linking an admin to the switch
    await page.click('label[for="ll-overview-c1"]');
    await page.waitForFunction(() => document.querySelector('#ll-overview-c1')?.checked === false, null, { timeout: 10000 });
    assert.equal(await page.$('dialog[open]'), null, 'no password asked');
    const f0 = await context.request.post(`${server.origin}/__dev/live-frame`, { data: { car: 'c1' } });
    assert.equal(f0.status(), 200, await f0.text());
    {
      const { page: p, errors: e } = await overview(context, server.origin);
      await p.waitForSelector('.now-live[data-state="hidden"]', { timeout: 15000 });
      const s = await p.$eval('.now-live', (n) => ({ text: n.querySelector('.pill')?.textContent.trim(), href: n.querySelector('a')?.getAttribute('href') }));
      assert.match(s.text, /^Live stream not shown here · showing (SMO|Tesla API)( \/ (SMO|Tesla API))?$/, JSON.stringify(s));
      assert.match(s.href || '', /\/settings\/cars\/c1.*#live-overview$/, JSON.stringify(s));
      assert.equal((await shown(p)).marked, 0, 'no value of the stream');
      assert.deepEqual(e, []);
      await p.close();
    }
    // on again at a click
    await page.click('label[for="ll-overview-c1"]');
    await page.waitForFunction(() => document.querySelector('#ll-overview-c1')?.checked === true, null, { timeout: 10000 });
    o = await ov();
    assert.match(o.note, /up to four times a second/, JSON.stringify(o));
    // (the switch shows the click at once, and the server has it a moment later)
    let got;
    for (let i = 0; i < 50; i += 1) {
      got = await (await context.request.get(`${base}/integrations/live-links`, { headers: H })).json();
      if (got.streams.find((x) => x.car.id === 'c1').overview) break;
      await page.waitForTimeout(100);
    }
    assert.equal(got.streams.find((x) => x.car.id === 'c1').overview, true, JSON.stringify(got));
    if (SHOTS) {
      // (the note that confirmed the change closed first: the panel alone)
      await page.$$eval('.flash-note', (l) => l.forEach((n) => n.remove()));
      await (await page.$('#live-stream')).screenshot({ path: path.join(SHOTS, 'livenow-setting.png') });
    }
    // a frame arrives: the Overview shows it live
    const frame = async (usable) => {
      const f = await context.request.post(`${server.origin}/__dev/live-frame`, { data: { car: 'c1', values: { soc_pct: 79.8, usable_soc_pct: usable } } });
      assert.equal(f.status(), 200, await f.text());
    };
    await frame(78.46);
    {
      const { page: p, errors: e } = await overview(context, server.origin);
      await p.waitForSelector('.now-live[data-state="live"]', { timeout: 15000 });
      // the gauge's big % is what a cold battery can give now, and follows the stream
      const big = (want) => p.waitForFunction((w) => document.querySelector('.gauge-soc')?.innerText.replace(/\s+/g, '') === w, want, { timeout: 15000 });
      await big('78%');
      await frame(76.2);
      await big('76%');
      assert.deepEqual(e, []);
      await p.close();
    }
    // the stream off: the Overview's switch goes off with it, and on again with it; no frame since, so no pill
    const off = await context.request.patch(`${base}/integrations/live-links/c1`, { headers: H, data: { stream: false } });
    assert.equal(off.status(), 200, await off.text());
    const again = await context.request.patch(`${base}/integrations/live-links/c1`, { headers: H, data: { stream: true, confirm_password: PASSWORD } });
    assert.equal((await again.json()).streams.find((x) => x.car.id === 'c1').overview, true);
    {
      const { page: p } = await overview(context, server.origin);
      assert.equal(await p.$('.now-live[data-state="live"], .now-live[data-state="stopped"]'), null, 'no stream pill: no frame since the stream came on again');
      await p.close();
    }
    assert.deepEqual(errors, []);
    await context.close();
  } finally {
    await server.stop();
    await browser.close();
  }
});
