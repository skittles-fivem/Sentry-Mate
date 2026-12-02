// The plugin's live stream (GET /api/v1/deck/live): the event stream read as it comes (pieces cut anywhere, a
// character cut in two), one stream for every car key with no request for their values while it answers, a key
// redrawn only when its picture changes, the stream opened again when the server ends it or it fails, and the
// requests of before against a server without it. Run: node --test ui/streamdeck/tests
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const http = require('http');
const path = require('path');

const DIR = path.join(__dirname, '..', 'com.sentrymate.stats.sdPlugin');
const plugin = require(path.join(DIR, 'bin', 'plugin.js'));

const answer = (inlet, extra = {}) => ({
  at_ms: 1_700_000_000_000, age_s: 0, stale: false, live: true, car: { id: 'c1', name: 'Made-up car' },
  stats: { batteryInletTemp: { label: 'Battery inlet', value: inlet, unit: '°C', text: `${inlet} °C` }, battery: { label: 'Battery', value: 78, unit: '%', text: '78%' } },
  ...extra,
});
const LINK = { server: 'https://sentry.example', token: 't', pin: `cert:${'ab'.repeat(32)}` };
const settle = () => new Promise((r) => setImmediate(r));
const images = (sent) => sent.filter((m) => m.event === 'setImage').map((m) => decodeURIComponent(m.payload.image));

test('an event stream is read whole whichever way its bytes are cut, a character cut in two included', () => {
  const body = Buffer.from(`: keep\n\nevent: now\ndata: ${JSON.stringify(answer(24))}\n\nevent: again\ndata: {}\n\n`);
  const chunked = Buffer.concat([Buffer.from(`${(body.length - 10).toString(16)}\r\n`), body.subarray(0, body.length - 10), Buffer.from(`\r\n${(10).toString(16)}\r\n`), body.subarray(body.length - 10), Buffer.from('\r\n0\r\n\r\n')]);
  for (let cut = 1; cut < chunked.length; cut += 7) {
    const { StringDecoder } = require('string_decoder');
    const events = [];
    const read = plugin.sseReader((n, d) => events.push([n, JSON.parse(d)]));
    const dec2 = new StringDecoder('utf8');
    const feed2 = plugin.dechunker((b) => read(dec2.write(b)));
    for (let i = 0; i < chunked.length; i += cut) feed2(chunked.subarray(i, i + cut));
    assert.equal(events.length, 2, `cut every ${cut}`);
    assert.equal(events[0][0], 'now');
    assert.equal(events[0][1].stats.batteryInletTemp.text, '24 °C', `cut every ${cut}`);
    assert.equal(events[1][0], 'again');
  }
});

function harness() {
  const sent = [];
  const asked = [];
  const streams = [];
  const waits = [];
  const p = plugin.createPlugin({
    send: (m) => sent.push(m),
    fetch: async (cfg) => { asked.push({ ...cfg }); return { data: answer(19) }; },
    setTimer: () => 1,
    clearTimer: () => {},
    watch: true,
    live: (cfg, on) => { const s = { cfg: { ...cfg }, on, closed: false, close() { s.closed = true; } }; streams.push(s); return s; },
    later: (fn, ms) => { waits.push({ fn, ms }); return waits.length; },
  });
  return { p, sent, asked, streams, waits };
}

test('a live key\'s LIVE dot stays steady as its value changes, and LIVE goes when the stream is not live', async () => {
  const k = harness();
  k.p.onMessage({ event: 'didReceiveGlobalSettings', payload: { settings: LINK } });
  k.p.onMessage({ event: 'willAppear', context: 'a', payload: { settings: { stat: 'batteryInletTemp' } } });
  await settle();
  const dot = () => (/<circle[^>]*fill="none"/.test(images(k.sent).at(-1)) ? 'o' : '●');
  k.streams[0].on.onNow(answer(24));
  const first = dot();
  assert.equal(first, '●', 'a solid dot');
  assert.match(images(k.sent).at(-1), />LIVE</);
  k.streams[0].on.onNow(answer(25));
  assert.equal(dot(), first, 'same dot on a new value');
  const n = k.sent.length;
  k.streams[0].on.onNow(answer(25));
  assert.equal(k.sent.length, n, 'the same value: not redrawn');
  k.streams[0].on.onNow(answer(26));
  assert.equal(dot(), first, 'same dot on the next value');
  for (let v = 30; v < 40; v++) { k.streams[0].on.onNow(answer(v)); assert.equal(dot(), first, 'steady across many updates'); }
  // the server says the values are the Now's again (the car's stream stopped): no LIVE
  k.streams[0].on.onNow(answer(26, { live: false }));
  assert.doesNotMatch(images(k.sent).at(-1), /LIVE|<circle/);
});

test('while it streams a key follows the age the server sends: dimmed with its age past 2 minutes and not LIVE, bright again on a fresh one, a stat older than the rest on its own', async () => {
  const k = harness();
  k.p.onMessage({ event: 'didReceiveGlobalSettings', payload: { settings: LINK } });
  k.p.onMessage({ event: 'willAppear', context: 'a', payload: { settings: { stat: 'batteryInletTemp' } } });
  k.p.onMessage({ event: 'willAppear', context: 'b', payload: { settings: { stat: 'battery' } } });
  await settle();
  const asked = k.asked.length;
  const last = (n) => {
    const i = images(k.sent).filter((x) => x.includes(n)).at(-1);
    assert.ok(i, `a picture with ${n}`);
    return i;
  };
  const dimmed = (i) => i.includes('stroke="#1B2740"');
  const at = 1_700_000_000_000;
  k.streams[0].on.onNow(answer(24));
  assert.match(last('>24<'), />LIVE</);
  assert.equal(dimmed(last('>24<')), false);
  // the values stop coming and the server sends the same texts with an older age: nothing but the age changes
  const frame = (age_s, extra = {}) => answer(24, { age_s, live: age_s < 5, stale: age_s > 300, at_ms: at, ...extra });
  k.streams[0].on.onNow(frame(95));
  assert.doesNotMatch(last('>24<'), /LIVE/);
  assert.match(last('>24<'), />2 min ago</);
  assert.equal(dimmed(last('>24<')), false, 'not dimmed up to 2 minutes');
  k.streams[0].on.onNow(frame(121));
  assert.equal(dimmed(last('>24<')), true, 'dimmed past 2 minutes');
  assert.equal(dimmed(last('>78%<')), true, 'the battery key too');
  k.streams[0].on.onNow(frame(310));
  assert.match(last('>24<'), />5 min ago</);
  // fresh values with the same texts: bright and LIVE again
  k.streams[0].on.onNow(answer(24));
  assert.equal(dimmed(last('>24<')), false);
  assert.match(last('>24<'), />LIVE</);
  // one stat that stopped while the car's others go on: dimmed on its own and not LIVE, though the answer is live
  const a = answer(24);
  a.stats.batteryInletTemp.at_ms = at - 200_000;
  a.stats.battery.at_ms = at;
  k.streams[0].on.onNow(a);
  assert.equal(dimmed(last('>24<')), true);
  assert.match(last('>24<'), />3 min ago</);
  assert.equal(dimmed(last('>78%<')), false);
  assert.match(last('>78%<'), />LIVE</);
  assert.equal(k.asked.length, asked, 'no request for the car while it streams');
});

test('one live stream for every car key; its answers draw them, no request asked meanwhile, a key redrawn only when it changes', async () => {
  const k = harness();
  k.p.onMessage({ event: 'didReceiveGlobalSettings', payload: { settings: LINK } });
  k.p.onMessage({ event: 'willAppear', context: 'a', payload: { settings: { stat: 'batteryInletTemp' } } });
  k.p.onMessage({ event: 'willAppear', context: 'b', payload: { settings: { stat: 'battery' } } });
  await settle();
  assert.equal(k.streams.length, 1, 'one stream for both keys');
  assert.equal(k.streams[0].cfg.token, 't');
  const asked = k.asked.length;
  k.streams[0].on.onNow(answer(24));
  await settle();
  assert.match(images(k.sent).join(), />24</);
  const before = k.sent.length;
  // only the inlet changes: one key redrawn
  k.streams[0].on.onNow(answer(25));
  assert.equal(k.sent.length, before + 1);
  assert.match(images(k.sent).at(-1), />25</);
  // nothing changes: nothing redrawn
  k.streams[0].on.onNow(answer(25));
  assert.equal(k.sent.length, before + 1);
  // a press while it streams asks nothing for the car keys
  k.p.onMessage({ event: 'keyDown', context: 'a' });
  await settle();
  assert.equal(k.asked.length, asked);
  assert.equal(k.streams.length, 1);
  // no car key left: the stream is closed
  k.p.onMessage({ event: 'willDisappear', context: 'a' });
  k.p.onMessage({ event: 'willDisappear', context: 'b' });
  assert.equal(k.streams[0].closed, true);
});

test('ended by the server it opens again at once; failed, after a pause that grows; a new link closes the old', async () => {
  const k = harness();
  k.p.onMessage({ event: 'didReceiveGlobalSettings', payload: { settings: LINK } });
  k.p.onMessage({ event: 'willAppear', context: 'a', payload: { settings: { stat: 'batteryInletTemp' } } });
  await settle();
  k.streams[0].on.onNow(answer(24));
  k.streams[0].on.onEnd({ again: true });
  assert.equal(k.streams.length, 2, 'again: at once');
  k.streams[1].on.onEnd({ error: 'can\'t reach' });
  assert.match(images(k.sent).at(-1), /can.{0,8}t reach/);
  assert.equal(k.waits.at(-1).ms, 1000);
  k.waits.at(-1).fn();
  assert.equal(k.streams.length, 3);
  k.streams[2].on.onEnd({ error: 'can\'t reach' });
  assert.equal(k.waits.at(-1).ms, 2000, 'the pause doubles');
  k.waits.at(-1).fn();
  k.streams[3].on.onNow(answer(26));
  k.streams[3].on.onEnd({ error: 'can\'t reach' });
  assert.equal(k.waits.at(-1).ms, 1000, 'an answer starts the pause over');
  k.waits.at(-1).fn();
  k.p.onMessage({ event: 'didReceiveGlobalSettings', payload: { settings: { ...LINK, token: 'new' } } });
  assert.equal(k.streams[4].closed, true, 'the old link\'s stream closed');
  assert.equal(k.streams.at(-1).cfg.token, 'new');
});

test('a server without the live stream: the requests of before, and no stream tried again for that link', async () => {
  const k = harness();
  k.p.onMessage({ event: 'didReceiveGlobalSettings', payload: { settings: LINK } });
  k.p.onMessage({ event: 'willAppear', context: 'a', payload: { settings: { stat: 'battery' } } });
  await settle();
  k.streams[0].on.onEnd({ old: true });
  await settle();
  assert.ok(k.asked.length >= 1);
  assert.match(images(k.sent).at(-1), /78%/);
  k.p.onMessage({ event: 'keyDown', context: 'a' });
  await settle();
  assert.equal(k.streams.length, 1, 'not tried again');
  k.p.stop();
});

/* ---------- against a real local server (plain http to this computer) */

function listen(server) {
  return new Promise((r) => server.listen(0, '127.0.0.1', () => r(server.address().port)));
}

test('the stream against a server: each answer as it comes, the token in the header only, the end said', async () => {
  const seen = [];
  const server = http.createServer((req, res) => {
    seen.push({ url: req.url, auth: req.headers.authorization });
    res.writeHead(200, { 'content-type': 'text/event-stream; charset=utf-8' });
    res.write(`event: now\ndata: ${JSON.stringify(answer(24))}\n\n`);
    setTimeout(() => res.write(': keep\n\n'), 10);
    // a value cut in the middle of its degree sign
    setTimeout(() => {
      const b = Buffer.from(`event: now\ndata: ${JSON.stringify(answer(30))}\n\n`);
      const at = b.indexOf(Buffer.from('°')) + 1;
      res.write(b.subarray(0, at));
      setTimeout(() => res.write(b.subarray(at)), 10);
    }, 20);
    setTimeout(() => res.end('event: again\ndata: {"after_s":0}\n\n'), 60);
  });
  const port = await listen(server);
  try {
    const got = [];
    const end = await new Promise((resolve) => {
      plugin.openLive({ server: `http://127.0.0.1:${port}`, token: 'right-token', car: 'c1', units: 'km' }, {
        onNow: (v) => got.push(v.stats.batteryInletTemp.text),
        onEnd: resolve,
      });
    });
    assert.deepEqual(got, ['24 °C', '30 °C']);
    assert.deepEqual(end, { again: true });
    assert.equal(seen[0].auth, 'Bearer right-token');
    assert.equal(seen[0].url, '/api/v1/deck/live?units=km&car=c1');
    assert.ok(!seen[0].url.includes('right-token'));
  } finally { server.close(); }
});

test('an old server\'s 404 is "no live stream"; a link that is off or a wrong token is a reason for the keys', async () => {
  const cases = [
    [404, { error: { code: 'not_found' } }, { old: true }],
    [404, { error: { code: 'no_link' } }, { error: 'link off?' }],
    [401, { error: { code: 'bad_token' } }, { error: 'link token?' }],
  ];
  for (const [status, body, want] of cases) {
    const server = http.createServer((req, res) => { res.writeHead(status, { 'content-type': 'application/json' }); res.end(JSON.stringify(body)); });
    const port = await listen(server);
    try {
      const end = await new Promise((resolve) => plugin.openLive({ server: `http://127.0.0.1:${port}`, token: 't' }, { onNow: () => {}, onEnd: resolve }));
      assert.deepEqual(end, want, `${status} ${body.error.code}`);
    } finally { server.close(); }
  }
  // plain http elsewhere is never connected to
  const end = await new Promise((resolve) => plugin.openLive({ server: 'http://192.0.2.1:9', token: 't' }, { onNow: () => {}, onEnd: resolve }));
  assert.deepEqual(end, { error: 'https only' });
});
