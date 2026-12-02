// The Stream Deck plugin's own logic, without Stream Deck: the link (HTTPS only, the pin), the request (one for every
// key, the token in a header only), the pinned TLS check against a real local server, the keys' faces and the error
// states. Run: node --test ui/streamdeck/tests
// The TLS cases make a throwaway self-signed certificate with openssl, and are skipped without it.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const crypto = require('crypto');
const fs = require('fs');
const http = require('http');
const https = require('https');
const os = require('os');
const path = require('path');
const { execFileSync } = require('child_process');

const DIR = path.join(__dirname, '..', 'com.sentrymate.stats.sdPlugin');
const { DECK_STATS, DECK_WALL_CONNECTOR_STATS } = require(path.join(DIR, 'stats.js'));
const link = require(path.join(DIR, 'link.js'));
const plugin = require(path.join(DIR, 'bin', 'plugin.js'));

const FP = 'ab'.repeat(32);
const NOW = { at_ms: 1_700_000_000_000, age_s: 12, stale: false, car: { id: 'c1', name: 'Made-up car' }, units: { distance: 'km', temperature: 'c', pressure: 'bar', range: 'rated' },
  stats: { battery: { label: 'Battery', value: 78, unit: '%', text: '78%' }, range: { label: 'Range', value: 312, unit: 'km', text: '312 km' }, state: { label: 'State', value: 'Charging', unit: '', text: 'Charging' }, speed: { label: 'Speed', value: null, unit: 'km/h', text: '—' } } };

const WC_NOW = { items: [
  { connector: { id: 'wc1', name: 'Garage' }, at_ms: 1_700_000_000_000, age_s: 4, stale: false, charging: true,
    stats: { power: { label: 'Power', value: 7.7, unit: 'kW', text: '7.7 kW' }, amps: { label: 'Current', value: 32, unit: 'A', text: '32.0 A' }, volts: { label: 'Voltage', value: 240, unit: 'V', text: '240 V' }, sessionEnergy: { label: 'Session', value: 12.3, unit: 'kWh', text: '12.3 kWh' } } },
  { connector: { id: 'wc2', name: 'A rather long connector name' }, at_ms: 1_700_000_000_000, age_s: 3 * 3600, stale: true, charging: false,
    stats: { power: { label: 'Power', value: 0, unit: 'kW', text: '0.0 kW' }, amps: { label: 'Current', value: 0, unit: 'A', text: '0.0 A' }, volts: { label: 'Voltage', value: 241, unit: 'V', text: '241 V' }, sessionEnergy: { label: 'Session', value: null, unit: 'kWh', text: '—' } } },
] };

/* ---------- the link */

test('a link gives the server, the token and the pin', () => {
  assert.deepEqual(link.fromLink(`https://sentry.example:10101/api/v1/deck/now?token=smd_abc&pin=cert:${FP}`), { server: 'https://sentry.example:10101', token: 'smd_abc', pin: `cert:${FP}` });
  // a pin as colon pairs, in capitals: the same pin
  const colons = FP.toUpperCase().match(/../g).join(':');
  assert.equal(link.fromLink(`https://192.0.2.10:10101/api/v1/deck/now?token=t&pin=cert:${colons}`).pin, `cert:${FP}`);
  // without a pin: a certificate this computer trusts
  assert.equal(link.fromLink('https://sentry.example/api/v1/deck/now?token=t').pin, '');
  assert.equal(link.toLink({ server: 'https://sentry.example', token: 't', pin: `cert:${FP}` }), `https://sentry.example/api/v1/deck/now?token=t&pin=cert:${FP}`);
});

test('plain http is refused unless it is this computer by its address', () => {
  assert.deepEqual(link.fromLink('http://192.0.2.10:10101/api/v1/deck/now?token=t'), { error: 'https only' });
  assert.deepEqual(link.fromLink('http://sentry.example/api/v1/deck/now?token=t'), { error: 'https only' });
  // a name that may resolve elsewhere is not loopback
  assert.deepEqual(link.fromLink('http://localhost:8080/api/v1/deck/now?token=t'), { error: 'https only' });
  assert.equal(link.fromLink('http://127.0.0.1:8080/api/v1/deck/now?token=t').server, 'http://127.0.0.1:8080');
  assert.equal(link.fromLink('http://[::1]:8080/api/v1/deck/now?token=t').server, 'http://[::1]:8080');
  assert.equal(link.serverAllowed('http://192.0.2.10'), false);
  assert.equal(link.serverAllowed('http://127.0.0.1:1'), true);
  assert.equal(link.serverAllowed('https://192.0.2.10'), true);
  assert.equal(link.serverAllowed('ftp://192.0.2.10'), false);
});

test('a link without a token, with a wrong pin, or not a link at all says why', () => {
  assert.deepEqual(link.fromLink('https://sentry.example/api/v1/deck/now'), { error: 'no token' });
  assert.deepEqual(link.fromLink('https://sentry.example/api/v1/deck/now?token=t&pin=ca:' + FP), { error: 'bad pin' });
  assert.deepEqual(link.fromLink('https://sentry.example/api/v1/deck/now?token=t&pin=cert:abc'), { error: 'bad pin' });
  assert.deepEqual(link.fromLink('not a link'), { error: 'not a link' });
  assert.deepEqual(link.fromLink('ftp://sentry.example/?token=t'), { error: 'not a link' });
});

test('the request names the units and the car, never the token', () => {
  const u = new URL('https://sentry.example:10101');
  assert.equal(plugin.nowPath(u, { units: 'km', car: 'Made-up car', token: 'secret' }), '/api/v1/deck/now?units=km&car=Made-up+car');
  assert.equal(plugin.nowPath(u, { units: '', car: '' }), '/api/v1/deck/now');
  assert.equal(plugin.nowPath(u, { units: 'furlongs' }), '/api/v1/deck/now');
});

test('the Wall Connector request names the link\'s connectors only: no token, no connector, no units', () => {
  const u = new URL('https://sentry.example:10101');
  assert.equal(plugin.wallConnectorPath(u), '/api/v1/deck/wall-connector');
  assert.equal(plugin.wallConnectorPath(new URL('https://sentry.example/sm/')), '/sm/api/v1/deck/wall-connector');
  assert.equal(link.DECK_WALL_CONNECTOR_PATH, '/api/v1/deck/wall-connector');
});

test('a plain http server that is not this computer is never connected to', async () => {
  const t0 = Date.now();
  // 192.0.2.1 is the documentation range: a connection attempt would hang until the timeout
  assert.deepEqual(await plugin.fetchNow({ server: 'http://192.0.2.1:9', token: 'secret' }), { error: 'https only' });
  assert.ok(Date.now() - t0 < 1000);
  assert.deepEqual(await plugin.fetchNow({ server: 'https://192.0.2.1:9', token: 'secret', pin: 'cert:12' }), { error: 'bad link' });
});

/* ---------- the answers */

test('error answers are short reasons for the key', () => {
  const body = (code) => JSON.stringify({ error: { code, message: 'x' } });
  assert.equal(plugin.answerError(401, body('bad_token')), 'link token?');
  assert.equal(plugin.answerError(404, body('no_link')), 'link off?');
  assert.equal(plugin.answerError(404, body('no_such_car')), 'car?');
  assert.equal(plugin.answerError(404, body('no_such_wall_connector')), 'connector?');
  assert.equal(plugin.answerError(429, body('throttled')), 'busy');
  assert.equal(plugin.answerError(403, body('https_only')), 'https only');
  assert.equal(plugin.answerError(503, 'not json'), 'not ready');
  assert.equal(plugin.answerError(500, 'not json'), 'HTTP 500');
});

test('the pin check compares the certificate\'s SHA-256', () => {
  const der = Buffer.from('a made-up certificate');
  const fp = crypto.createHash('sha256').update(der).digest('hex');
  assert.equal(plugin.pinMatches(der, { fp }), true);
  assert.equal(plugin.pinMatches(der, { fp: FP }), false);
  assert.equal(plugin.pinMatches(Buffer.alloc(0), { fp }), false);
  assert.equal(plugin.pinMatches(der, { fp: 'ab' }), false);
});

/* ---------- the keys */

test('a key shows the stat\'s name, its value big, its unit and age small', () => {
  const cfg = { server: 'https://sentry.example', token: 't' };
  assert.deepEqual(plugin.keyFace(cfg, 'range', { data: NOW }), { title: 'Range', value: '312', unit: 'km', foot: 'now', dim: false, ink: null, live: false });
  // a percentage stays one piece
  assert.deepEqual(plugin.keyFace(cfg, 'battery', { data: NOW }).value, '78%');
  // the state word in the state's colour
  assert.equal(plugin.keyFace(cfg, 'state', { data: NOW }).ink, '#F5B54A');
  // stale: dimmed, with how old
  const stale = plugin.keyFace(cfg, 'battery', { data: { ...NOW, stale: true, age_s: 3 * 3600 } });
  assert.equal(stale.dim, true);
  assert.equal(stale.foot, '3 h ago');
  // no value yet
  assert.deepEqual(plugin.keyFace(cfg, 'speed', { data: NOW }), { title: 'Speed', value: '—', unit: '', foot: 'no value', dim: true });
  assert.equal(plugin.keyFace(cfg, 'speed', { data: { stats: {}, at_ms: null } }).foot, 'no data yet');
});

test('a live key says LIVE with a steady dot; a key from the logs does not', () => {
  const cfg = { server: 'https://sentry.example', token: 't' };
  const live = plugin.keyFace(cfg, 'range', { data: { ...NOW, live: true } });
  assert.equal(live.live, true);
  assert.equal(live.foot, 'LIVE');
  const svg = (face) => decodeURIComponent(plugin.picture(face));
  assert.match(svg(live), /<circle[^>]*fill="#3FE0D0"/);
  assert.doesNotMatch(svg(live), /<circle[^>]*fill="none"/);
  assert.equal(svg({ ...live, pulse: true }), svg(live), 'no pulse: the dot does not depend on the values');
  assert.match(svg(live), />LIVE</);
  assert.doesNotMatch(svg(plugin.keyFace(cfg, 'range', { data: NOW })), /LIVE|<circle/);
  // a stale answer is never shown as live
  assert.equal(plugin.keyFace(cfg, 'range', { data: { ...NOW, live: true, stale: true } }).live, false);
});

test('a key without a link says Set up; an error says ! and why', () => {
  assert.deepEqual(plugin.keyFace({}, 'battery', null), { title: 'Battery', value: 'Set up', unit: '', foot: 'open this key', warn: true });
  const cfg = { server: 'https://sentry.example', token: 't' };
  assert.deepEqual(plugin.keyFace(cfg, 'battery', { error: 'cert changed' }), { title: 'Battery', value: '!', unit: '', foot: 'cert changed', error: true });
  assert.deepEqual(plugin.keyFace(cfg, 'battery', null).value, '…');
  // a saved http server (an older setting, or typed by hand) is refused on the key too
  assert.deepEqual(plugin.keyFace({ server: 'http://192.0.2.10', token: 't' }, 'battery', null).foot, 'https only');
});

test('the picture is an SVG with the words escaped', () => {
  const img = plugin.picture({ title: 'A<b>', value: '1 & 2', unit: 'km', foot: 'now' });
  assert.match(img, /^data:image\/svg\+xml;charset=utf8,/);
  const svg = decodeURIComponent(img.split(',')[1]);
  assert.match(svg, /A&lt;b&gt;/);
  assert.match(svg, /1 &amp; 2/);
  assert.doesNotMatch(svg, /<b>/);
});

/* ---------- the Wall Connector key */

test('a Wall Connector key shows the connector\'s name, the value big, its unit and age small', () => {
  const cfg = { server: 'https://sentry.example', token: 't' };
  const face = (key, last = { data: WC_NOW }) => plugin.wallConnectorFace(cfg, key, last);
  // no connector picked: the first on the link; power is the default value
  assert.deepEqual(face({ connector: '' }), { title: 'Garage', value: '7.7', unit: 'kW', foot: 'now', dim: false, ink: null });
  assert.deepEqual(face({ connector: 'wc1', value: 'amps' }), { title: 'Garage', value: '32.0', unit: 'A', foot: 'now', dim: false, ink: null });
  assert.equal(face({ connector: 'wc1', value: 'volts' }).value, '240');
  assert.deepEqual([face({ connector: 'wc1', value: 'sessionEnergy' }).value, face({ connector: 'wc1', value: 'sessionEnergy' }).unit], ['12.3', 'kWh']);
  // an unknown value is the default; a connector by its name, in any case
  assert.equal(face({ connector: 'wc1', value: 'nonsense' }).unit, 'kW');
  assert.equal(face({ connector: 'GARAGE' }).title, 'Garage');
  // stale: dimmed, with how old; a long name is cut to fit the key
  const old = face({ connector: 'wc2' });
  assert.deepEqual([old.dim, old.foot, old.title], [true, '3 h ago', 'A rather long…']);
  assert.ok(old.title.length <= 14);
  // no value (an idle connector has no session)
  assert.deepEqual(face({ connector: 'wc2', value: 'sessionEnergy' }), { title: 'A rather long…', value: '—', unit: '', foot: 'no value', dim: true });
});

test('a Wall Connector key says Set up, ! and why, like the stat keys', () => {
  const key = { connector: 'wc1', value: 'power' };
  assert.deepEqual(plugin.wallConnectorFace({}, key, null), { title: 'Wall Connector', value: 'Set up', unit: '', foot: 'open this key', warn: true });
  const cfg = { server: 'https://sentry.example', token: 't' };
  assert.equal(plugin.wallConnectorFace(cfg, key, null).value, '…');
  assert.deepEqual(plugin.wallConnectorFace(cfg, key, { error: 'link token?' }), { title: 'Wall Connector', value: '!', unit: '', foot: 'link token?', error: true });
  assert.equal(plugin.wallConnectorFace({ server: 'http://192.0.2.10', token: 't' }, key, null).foot, 'https only');
  // a connector that is not on the link (or none is): the same words whoever it is
  assert.deepEqual(plugin.wallConnectorFace(cfg, { connector: 'wc9' }, { data: WC_NOW }), { title: 'Wall Connector', value: '!', unit: '', foot: 'connector?', error: true });
  assert.equal(plugin.wallConnectorFace(cfg, { connector: '' }, { data: { items: [] } }).foot, 'no connector');
  assert.equal(plugin.wallConnectorFace(cfg, key, { data: {} }).foot, 'connector?');
});

test('a Wall Connector key\'s picture is a key of the same style, its words escaped', () => {
  const face = plugin.wallConnectorFace({ server: 'https://sentry.example', token: 't' }, { connector: 'wc1' }, { data: { items: [{ ...WC_NOW.items[0], connector: { id: 'wc1', name: 'G<&>' } }] } });
  const svg = decodeURIComponent(plugin.picture(face).split(',')[1]);
  for (const part of ['G&lt;&amp;&gt;', '>7.7<', '>kW<', '>now<']) assert.ok(svg.includes(part), part);
  assert.doesNotMatch(svg, /G<&>/);
});

test('a value older than two minutes is drawn dimmed with its own age, by the server\'s clock', () => {
  const cfg = { server: 'https://sentry.example', token: 't' };
  const at = NOW.at_ms;
  // the answer is 12 s old; the battery's own value 10 min older than the answer's newest, the range's 30 s older
  const d = { ...NOW, stats: { ...NOW.stats, battery: { ...NOW.stats.battery, at_ms: at - 600_000 }, range: { ...NOW.stats.range, at_ms: at - 30_000 } } };
  const old = plugin.keyFace(cfg, 'battery', { data: d });
  assert.deepEqual([old.value, old.dim, old.foot], ['78%', true, '10 min ago']);
  assert.equal(plugin.statAge(d, d.stats.battery), 612);
  const fresh = plugin.keyFace(cfg, 'range', { data: d });
  assert.deepEqual([fresh.dim, fresh.foot], [false, 'now']);
  // the limit itself, and a stat that does not say when (the answer's own age counts then)
  assert.equal(plugin.OLD_S, 120);
  const edge = (ms) => plugin.keyFace(cfg, 'battery', { data: { ...d, age_s: 0, stats: { battery: { ...NOW.stats.battery, at_ms: at - ms } } } }).dim;
  assert.equal(edge(120_000), false);
  assert.equal(edge(121_000), true);
  assert.equal(plugin.keyFace(cfg, 'battery', { data: { ...NOW, age_s: 200 } }).dim, true);
  // the state word of an old value loses its colour with the rest
  const state = plugin.picture(plugin.keyFace(cfg, 'state', { data: { ...NOW, stats: { state: { ...NOW.stats.state, at_ms: at - 600_000 } } } }));
  assert.doesNotMatch(decodeURIComponent(state), /#F5B54A/);
  // a Wall Connector reading older than the limit, too
  const wc = plugin.wallConnectorFace(cfg, { connector: 'wc1' }, { data: { items: [{ ...WC_NOW.items[0], age_s: 180 }] } });
  assert.deepEqual([wc.dim, wc.foot], [true, '3 min ago']);
});

test('how old: now, minutes, hours, days', () => {
  assert.equal(plugin.age(null), '');
  assert.equal(plugin.age(30), 'now');
  assert.equal(plugin.age(600), '10 min ago');
  assert.equal(plugin.age(7200), '2 h ago');
  assert.equal(plugin.age(3 * 86400), '3 d ago');
});

/* ---------- the plugin: one request for every key */

function harness(answer = { data: NOW }) {
  const sent = [];
  const asked = [];
  let tick = null;
  const p = plugin.createPlugin({
    send: (m) => sent.push(m),
    fetch: async (cfg) => { asked.push({ ...cfg }); return answer; },
    setTimer: (fn) => { tick = fn; return 1; },
    clearTimer: () => { tick = null; },
  });
  return { p, sent, asked, tick: () => tick && tick() };
}
const settle = () => new Promise((r) => setImmediate(r));

test('every key shares one request; a press asks again; no link, no request', async () => {
  const k = harness();
  k.p.onMessage({ event: 'willAppear', context: 'a', payload: { settings: { stat: 'battery' } } });
  k.p.onMessage({ event: 'willAppear', context: 'b', payload: { settings: { stat: 'range' } } });
  await settle();
  assert.equal(k.asked.length, 0, 'no link: nothing asked');
  assert.match(decodeURIComponent(k.sent.at(-1).payload.image), /Set up/);
  k.p.onMessage({ event: 'didReceiveGlobalSettings', payload: { settings: { server: 'https://sentry.example', token: 't', pin: `cert:${FP}` } } });
  await settle();
  assert.equal(k.asked.length, 1, 'one request for both keys');
  const images = k.sent.filter((m) => m.event === 'setImage').slice(-2).map((m) => decodeURIComponent(m.payload.image));
  assert.match(images.join(), /78%/);
  assert.match(images.join(), /312/);
  k.p.onMessage({ event: 'keyDown', context: 'a' });
  await settle();
  assert.equal(k.asked.length, 2);
  k.tick();
  await settle();
  assert.equal(k.asked.length, 3);
  k.p.onMessage({ event: 'willDisappear', context: 'a' });
  k.p.onMessage({ event: 'willDisappear', context: 'b' });
  k.tick();
  await settle();
  assert.equal(k.asked.length, 3, 'no keys: nothing asked');
});

test('how often a key asks: every 1 to 300 s, 5 s by default, never faster than once a second', async () => {
  const gaps = async (every) => {
    const delays = [];
    const p = plugin.createPlugin({
      send: () => {},
      fetch: async () => ({ data: NOW }),
      setTimer: (fn, ms) => { delays.push(ms); return 1; },
      clearTimer: () => {},
    });
    p.onMessage({ event: 'willAppear', context: 'a', payload: { settings: { stat: 'battery' } } });
    p.onMessage({ event: 'didReceiveGlobalSettings', payload: { settings: { server: 'https://sentry.example', token: 't', pin: `cert:${FP}`, ...(every === undefined ? {} : { every }) } } });
    await settle();
    return delays.at(-1);
  };
  assert.equal(await gaps(1), 1000, 'one second is allowed');
  assert.equal(await gaps(2), 2000);
  assert.equal(await gaps(0.2), 1000, 'faster than a second is a second');
  assert.equal(await gaps(0), 5000, 'none: the default 5 s');
  assert.equal(await gaps(undefined), 5000);
  assert.equal(await gaps(1000), 300_000, 'at most 300 s');
});

test('a new link replaces the whole old one, its pin with it', async () => {
  const k = harness();
  k.p.onMessage({ event: 'willAppear', context: 'a', payload: { settings: { stat: 'battery' } } });
  k.p.onMessage({ event: 'didReceiveGlobalSettings', payload: { settings: { server: 'https://sentry.example', token: 't', pin: `cert:${FP}` } } });
  await settle();
  k.p.onMessage({ event: 'didReceiveGlobalSettings', payload: { settings: { server: 'https://other.example', token: 'u' } } });
  await settle();
  assert.equal(k.asked.at(-1).pin, '');
  assert.equal(k.asked.at(-1).server, 'https://other.example');
});

test('an error answer draws ! on every key', async () => {
  const k = harness({ error: 'link off?' });
  k.p.onMessage({ event: 'didReceiveGlobalSettings', payload: { settings: { server: 'https://sentry.example', token: 't' } } });
  k.p.onMessage({ event: 'willAppear', context: 'a', payload: { settings: { stat: 'battery' } } });
  await settle();
  assert.match(decodeURIComponent(k.sent.at(-1).payload.image), /link off\?/);
});

function wcHarness(answer = { data: NOW }, wcAnswer = { data: WC_NOW }) {
  const sent = [];
  const asked = { now: 0, wc: 0 };
  const p = plugin.createPlugin({
    send: (m) => sent.push(m),
    fetch: async () => { asked.now++; return answer; },
    fetchWc: async () => { asked.wc++; return wcAnswer; },
    setTimer: () => 1,
    clearTimer: () => {},
  });
  const image = (context) => decodeURIComponent(sent.filter((m) => m.event === 'setImage' && m.context === context).at(-1).payload.image);
  return { p, sent, asked, image };
}
const WC = 'com.sentrymate.stats.wallconnector';
const STAT = 'com.sentrymate.stats.stat';
const LINK = { event: 'didReceiveGlobalSettings', payload: { settings: { server: 'https://sentry.example', token: 't' } } };

test('Wall Connector keys share one request, and no car request is made for them (nor theirs for a car key)', async () => {
  const k = wcHarness();
  k.p.onMessage(LINK);
  k.p.onMessage({ event: 'willAppear', action: WC, context: 'a', payload: { settings: { connector: 'wc1', value: 'amps' } } });
  k.p.onMessage({ event: 'willAppear', action: WC, context: 'b', payload: { settings: { connector: 'wc1', value: 'volts' } } });
  await settle();
  assert.deepEqual(k.asked, { now: 0, wc: 1 }, 'one Wall Connector request, no car request');
  assert.match(k.image('a'), />32\.0</);
  assert.match(k.image('b'), />240</);
  // a car key beside them: its own request
  k.p.onMessage({ event: 'willAppear', action: STAT, context: 'c', payload: { settings: { stat: 'battery' } } });
  await settle();
  assert.match(k.image('c'), /78%/);
  assert.match(k.image('a'), />32\.0</);
  // a car key turned into a Wall Connector key is drawn with the Wall Connector's values
  k.p.onMessage({ event: 'didReceiveSettings', action: WC, context: 'c', payload: { settings: { connector: 'wc1', value: 'power' } } });
  assert.match(k.image('c'), />7\.7</);
  // an error answer draws ! on a Wall Connector key too
  const bad = wcHarness({ data: NOW }, { error: 'link off?' });
  bad.p.onMessage(LINK);
  bad.p.onMessage({ event: 'willAppear', action: WC, context: 'a', payload: { settings: {} } });
  await settle();
  assert.match(bad.image('a'), /link off\?/);
});

test('the key settings are told the connectors on the link, by id and name only', async () => {
  const k = wcHarness({ data: NOW }, { data: { items: [{ ...WC_NOW.items[0], serial_number: 'never', host: '192.0.2.50' }, WC_NOW.items[1]] } });
  // without a link nothing is asked
  k.p.onMessage({ event: 'sendToPlugin', action: WC, context: 'pi', payload: { request: 'connectors' } });
  await settle();
  assert.deepEqual(k.sent.at(-1), { event: 'sendToPropertyInspector', action: WC, context: 'pi', payload: { error: 'no link' } });
  assert.equal(k.asked.wc, 0);
  k.p.onMessage(LINK);
  k.p.onMessage({ event: 'sendToPlugin', action: WC, context: 'pi', payload: { request: 'connectors' } });
  await settle();
  assert.deepEqual(k.sent.at(-1), { event: 'sendToPropertyInspector', action: WC, context: 'pi', payload: { connectors: [{ id: 'wc1', name: 'Garage' }, { id: 'wc2', name: 'A rather long connector name' }] } });
  assert.doesNotMatch(JSON.stringify(k.sent), /never|192\.0\.2/);
  // a plain http link is never asked
  k.p.onMessage({ event: 'didReceiveGlobalSettings', payload: { settings: { server: 'http://192.0.2.10', token: 't' } } });
  k.p.onMessage({ event: 'sendToPlugin', action: WC, context: 'pi', payload: { request: 'connectors' } });
  await settle();
  assert.deepEqual(k.sent.at(-1).payload, { error: 'https only' });
  assert.equal(k.asked.wc, 1);
  // another request is no business of the plugin's
  const n = k.sent.length;
  k.p.onMessage({ event: 'sendToPlugin', action: WC, context: 'pi', payload: { request: 'something else' } });
  await settle();
  assert.equal(k.sent.length, n);
});

/* ---------- a real server: the pin, the header, http to this computer */

function listen(server) {
  return new Promise((resolve) => server.listen(0, '127.0.0.1', () => resolve(server.address().port)));
}
function answerWith(seen) {
  return (req, res) => {
    seen.push({ url: req.url, auth: req.headers.authorization || null });
    if (req.headers.authorization !== 'Bearer right-token') {
      res.writeHead(401, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ error: { code: 'bad_token', message: 'x' } }));
      return;
    }
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end(JSON.stringify(req.url.startsWith('/api/v1/deck/wall-connector') ? WC_NOW : NOW));
  };
}

let cert = null;
try {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'sm-deck-'));
  execFileSync('openssl', ['req', '-x509', '-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:prime256v1', '-nodes', '-days', '2', '-subj', '/CN=localhost',
    '-addext', 'subjectAltName=IP:127.0.0.1', '-keyout', path.join(tmp, 'key.pem'), '-out', path.join(tmp, 'cert.pem')], { stdio: 'ignore' });
  const pem = fs.readFileSync(path.join(tmp, 'cert.pem'), 'utf8');
  cert = { key: fs.readFileSync(path.join(tmp, 'key.pem')), pem, fp: new crypto.X509Certificate(pem).fingerprint256.replace(/:/g, '').toLowerCase() };
  fs.rmSync(tmp, { recursive: true, force: true });
} catch { cert = null; }
const NO_OPENSSL = !cert && 'openssl is not installed';

test('the pinned certificate is trusted; the token goes in the header only', { skip: NO_OPENSSL }, async () => {
  const seen = [];
  const server = https.createServer({ key: cert.key, cert: cert.pem, minVersion: 'TLSv1.3' }, answerWith(seen));
  const port = await listen(server);
  try {
    const r = await plugin.fetchNow({ server: `https://127.0.0.1:${port}`, token: 'right-token', pin: `cert:${cert.fp}`, units: 'km', car: 'c1' });
    assert.deepEqual(r, { data: NOW });
    assert.deepEqual(seen, [{ url: '/api/v1/deck/now?units=km&car=c1', auth: 'Bearer right-token' }]);
    assert.deepEqual(await plugin.fetchNow({ server: `https://127.0.0.1:${port}`, token: 'wrong', pin: `cert:${cert.fp}` }), { error: 'link token?' });
    // the Wall Connector request: the same pin and header, its own path, none of the car and units
    seen.length = 0;
    assert.deepEqual(await plugin.fetchWallConnectors({ server: `https://127.0.0.1:${port}`, token: 'right-token', pin: `cert:${cert.fp}`, units: 'km', car: 'c1' }), { data: WC_NOW });
    assert.deepEqual(seen, [{ url: '/api/v1/deck/wall-connector', auth: 'Bearer right-token' }]);
  } finally { server.close(); }
});

test('another certificate than the pin: cert changed, and nothing is sent', { skip: NO_OPENSSL }, async () => {
  const seen = [];
  let bytes = 0;
  const server = https.createServer({ key: cert.key, cert: cert.pem }, answerWith(seen));
  server.on('secureConnection', (s) => s.on('data', (d) => { bytes += d.length; }));
  const port = await listen(server);
  try {
    assert.deepEqual(await plugin.fetchNow({ server: `https://127.0.0.1:${port}`, token: 'right-token', pin: `cert:${FP}` }), { error: 'cert changed' });
    // and without a pin, a certificate this computer does not trust is refused by Node's own checks
    assert.deepEqual(await plugin.fetchNow({ server: `https://127.0.0.1:${port}`, token: 'right-token' }), { error: 'cert?' });
    await new Promise((r) => setTimeout(r, 50));
    assert.deepEqual(seen, []);
    assert.equal(bytes, 0, 'not a byte of the request went out');
  } finally { server.close(); }
});

test('plain http to this computer works', async () => {
  const seen = [];
  const server = http.createServer(answerWith(seen));
  const port = await listen(server);
  try {
    assert.deepEqual(await plugin.fetchNow({ server: `http://127.0.0.1:${port}`, token: 'right-token' }), { data: NOW });
  } finally { server.close(); }
});

test('nothing answers: can\'t reach', async () => {
  const server = http.createServer();
  const port = await listen(server);
  server.close();
  await new Promise((r) => setTimeout(r, 20));
  assert.deepEqual(await plugin.fetchNow({ server: `http://127.0.0.1:${port}`, token: 't' }), { error: 'can\'t reach' });
});

/* ---------- the plugin's files */

test('the manifest is this plugin\'s own, beside Sentry Six Manager\'s', () => {
  const m = JSON.parse(fs.readFileSync(path.join(DIR, 'manifest.json'), 'utf8'));
  assert.equal(m.SDKVersion, 2);
  assert.equal(m.Version, '1.3.1.0', 'a new plugin version updates installed ones');
  // how often to ask: the key settings' field and clamp are the plugin's (every 1 s at the fastest)
  assert.match(fs.readFileSync(path.join(DIR, 'pi.html'), 'utf8'), /id="every" type="number" min="1" max="300"/);
  assert.match(fs.readFileSync(path.join(DIR, 'pi.js'), 'utf8'), /every: Math\.max\(1, Math\.min\(300,/);
  assert.equal(m.Category, 'Sentry Mate');
  assert.equal(m.Nodejs.Version, '20');
  assert.deepEqual(m.Actions.map((a) => a.UUID), [STAT, WC]);
  for (const a of m.Actions) assert.ok(a.UUID.startsWith(`${path.basename(DIR, '.sdPlugin')}.`));
  for (const f of [m.CodePath, m.PropertyInspectorPath]) assert.ok(fs.existsSync(path.join(DIR, f)), f);
  for (const img of [m.Icon, m.CategoryIcon, ...m.Actions.flatMap((a) => [a.Icon, a.States[0].Image])]) {
    for (const suffix of ['.png', '@2x.png']) assert.ok(fs.existsSync(path.join(DIR, `${img}${suffix}`)), `${img}${suffix}`);
  }
  // no packages: only node's own modules and the plugin's files
  const src = fs.readFileSync(path.join(DIR, m.CodePath), 'utf8');
  for (const [, mod] of src.matchAll(/require\('([^']+)'\)/g)) assert.ok(['crypto', 'http', 'https', 'net', 'string_decoder', 'tls', '../stats.js', '../link.js'].includes(mod), mod);
});

test('the key picker lists the stats of stats.js, each once', () => {
  const ids = DECK_STATS.map((s) => s[0]);
  assert.equal(new Set(ids).size, ids.length);
  for (const [id, label] of DECK_STATS) {
    assert.match(id, /^[a-z][A-Za-z0-9]*$/);
    assert.ok(label && label.length <= 14, `${id}: a label that fits a key`);
  }
  const html = fs.readFileSync(path.join(DIR, 'pi.html'), 'utf8');
  assert.ok(html.indexOf('stats.js') < html.indexOf('pi.js') && html.indexOf('link.js') < html.indexOf('pi.js'));
  // the battery's coolant inlet right after the battery's own temperature
  assert.equal(ids.indexOf('batteryInletTemp'), ids.indexOf('batteryTemp') + 1);
  assert.equal(Object.fromEntries(DECK_STATS).batteryInletTemp, 'Battery inlet');
  // every stat Sentry Six Manager's plugin has, but its elevation (no position on this link)
  for (const id of ['speed', 'battery', 'range', 'gear', 'batteryVoltage', 'batteryCurrent', 'batteryTemp', 'outsideTemp', 'insideTemp',
    'batteryInletTemp', 'powertrainInletTemp', 'rearMotorPower', 'frontMotorPower', 'rearMotorTemp', 'frontMotorTemp', 'lv12',
    'lv12Current', 'lv12Power', 'lv12State', 'tyreFL', 'tyreFR', 'tyreRL', 'tyreRR', 'chargeStatus', 'chargePower', 'timeToFull',
    'energyLeft', 'odometer', 'setSpeed', 'speedLimit']) assert.ok(ids.includes(id), id);
  // no position on this link, ever
  assert.ok(!ids.some((id) => /lat|lon|location|place|address|elevation|heading/i.test(id)));
});

test('watching: each answer asks again with its at_ms, and the server\'s newer values show at once', async () => {
  const sent = [];
  const asked = [];
  let at = NOW.at_ms;
  let clock = 0;
  const p = plugin.createPlugin({
    send: (m) => sent.push(m),
    // the server: newer values for the first two waiting requests, then a wait that ends with nothing newer, then
    // (an older server) an answer at once with nothing newer
    fetch: async (cfg, after) => {
      asked.push(after);
      if (after !== undefined && asked.length <= 3) at += 1000;
      else if (after !== undefined && asked.length === 4) clock += 6000;
      return { data: { ...NOW, at_ms: at } };
    },
    setTimer: () => 1,
    clearTimer: () => {},
    watch: true,
    now: () => clock,
  });
  p.onMessage({ event: 'willAppear', context: 'a', payload: { settings: { stat: 'battery' } } });
  p.onMessage({ event: 'didReceiveGlobalSettings', payload: { settings: { server: 'https://sentry.example', token: 't' } } });
  for (let i = 0; i < 10; i++) await settle();
  assert.deepEqual(asked, [undefined, NOW.at_ms, NOW.at_ms + 1000, NOW.at_ms + 2000, NOW.at_ms + 2000],
    'the first ask, two newer answers, a wait with nothing newer, then an answer at once: watching stops');
  assert.equal(plugin.nowPath(new URL('https://sentry.example'), {}, 5), '/api/v1/deck/now?after_ms=5&wait=6');
  assert.equal(plugin.nowPath(new URL('https://sentry.example'), {}), '/api/v1/deck/now');
});

test('watching a car with no values yet waits for its first ones, never asks again at once without waiting', async () => {
  const asked = [];
  let clock = 0;
  const p = plugin.createPlugin({
    send: () => {},
    // the server: no values (at_ms null) for the first ask and a wait that ends with none (6 s), then the first values,
    // then (an older server) an answer at once with nothing newer
    fetch: async (cfg, after) => {
      asked.push(after);
      if (asked.length === 2) clock += 6000;
      return { data: { ...NOW, at_ms: asked.length >= 3 ? NOW.at_ms : null } };
    },
    setTimer: () => 1,
    clearTimer: () => {},
    watch: true,
    now: () => clock,
  });
  p.onMessage({ event: 'willAppear', context: 'a', payload: { settings: { stat: 'battery' } } });
  p.onMessage({ event: 'didReceiveGlobalSettings', payload: { settings: { server: 'https://sentry.example', token: 't' } } });
  for (let i = 0; i < 10; i++) await settle();
  assert.deepEqual(asked, [undefined, 0, 0, NOW.at_ms],
    'a plain ask, a wait for the first values (after_ms=0) that ends with none, a wait that gets them, then one answered at once: watching stops');
  assert.equal(plugin.nowPath(new URL('https://sentry.example'), {}, 0), '/api/v1/deck/now?after_ms=0&wait=6');
});

test('the Wall Connector values are their own list, each once, and no position', () => {
  const ids = DECK_WALL_CONNECTOR_STATS.map((s) => s[0]);
  assert.deepEqual(ids, ['power', 'amps', 'volts', 'sessionEnergy'], 'the default (power) first');
  for (const [id, label] of DECK_WALL_CONNECTOR_STATS) {
    assert.match(id, /^[a-z][A-Za-z0-9]*$/);
    assert.ok(label && label.length <= 14, `${id}: a label that fits a key`);
  }
  // the key settings list them and ask the plugin for the connectors
  const html = fs.readFileSync(path.join(DIR, 'pi.html'), 'utf8');
  assert.match(html, /id="connector"/);
  assert.match(html, /id="value"/);
  const pi = fs.readFileSync(path.join(DIR, 'pi.js'), 'utf8');
  assert.ok(pi.includes(WC) && pi.includes("request: 'connectors'"));
});

/* ---------- as soon as the car reports: kept connections, retries, each kind drawn on its own answer */

test('an answer is read by its length or its chunks, so the connection can carry the next request', () => {
  const b = (s) => Buffer.from(s, 'latin1');
  const whole = plugin.parseAnswer(b('HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Type: application/json\r\n\r\n{}'), false);
  assert.deepEqual([whole.status, whole.body, whole.keep], [200, '{}', true]);
  assert.equal(plugin.parseAnswer(b('HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n{}'), false), null, 'not all of it yet');
  assert.throws(() => plugin.parseAnswer(b('HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n{}'), true), /cut short/);
  // chunks, with an extension and trailers, in any pieces
  const chunked = 'HTTP/1.1 429 Too Many\r\nTransfer-Encoding: chunked\r\nRetry-After: 7\r\n\r\n3;x=y\r\nabc\r\n2\r\nde\r\n0\r\nX-T: 1\r\n\r\n';
  for (let cut = 1; cut < chunked.length; cut++) assert.equal(plugin.parseAnswer(b(chunked.slice(0, cut)), false), null, `${cut}`);
  const c = plugin.parseAnswer(b(chunked), false);
  assert.deepEqual([c.status, c.body, c.keep, c.headers['retry-after']], [429, 'abcde', true, '7']);
  // the server closes it, or says so, or sends more than the answer: not kept
  assert.equal(plugin.parseAnswer(b('HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 2\r\n\r\n{}'), false).keep, false);
  assert.equal(plugin.parseAnswer(b('HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}HTTP'), false).keep, false);
  assert.equal(plugin.parseAnswer(b('HTTP/1.0 200 OK\r\nContent-Length: 2\r\n\r\n{}'), false).keep, false);
  // no length: until the connection ends
  assert.equal(plugin.parseAnswer(b('HTTP/1.1 200 OK\r\n\r\n{"a"'), false), null);
  assert.deepEqual(plugin.parseAnswer(b('HTTP/1.1 200 OK\r\n\r\n{"a":1}'), true).body, '{"a":1}');
  // an interim answer first; no answer at all
  assert.equal(plugin.parseAnswer(b('HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 204 No Content\r\n\r\n'), false).status, 204);
  assert.throws(() => plugin.parseAnswer(b(''), true), /no answer/);
  assert.throws(() => plugin.parseAnswer(b('nonsense\r\n\r\n'), false), /no answer/);
});

function retryHarness(answers) {
  const sent = [];
  const waits = [];
  let n = 0;
  const p = plugin.createPlugin({
    send: (m) => sent.push(m),
    fetch: async () => answers[Math.min(n++, answers.length - 1)],
    setTimer: () => 1,
    clearTimer: () => {},
    later: (fn, ms) => { waits.push({ fn, ms }); return waits.length; },
    cancel: () => {},
  });
  return { p, sent, waits, asked: () => n };
}

test('after an error that may pass the keys are asked again soon: 0.5 s doubling to 5 s, or the server\'s Retry-After', async () => {
  const down = { error: 'can\'t reach' };
  const k = retryHarness([down, down, down, down, down, down, { error: 'busy', retryAfter: 7 }, { data: NOW }, down]);
  k.p.onMessage(LINK);
  k.p.onMessage({ event: 'willAppear', action: STAT, context: 'a', payload: { settings: { stat: 'battery' } } });
  await settle();
  for (let i = 0; i < 7; i++) {
    // while it waits, neither the timer nor a press asks
    k.p.ask();
    k.p.onMessage({ event: 'keyDown', context: 'a' });
    await settle();
    assert.equal(k.asked(), i + 1);
    k.waits.at(-1).fn();
    await settle();
  }
  assert.deepEqual(k.waits.map((w) => w.ms), [500, 1000, 2000, 4000, 5000, 5000, 7000]);
  assert.match(decodeURIComponent(k.sent.at(-1).payload.image), /78%/);
  // an answer resets the wait: the next error waits 0.5 s again
  k.p.ask();
  await settle();
  assert.equal(k.waits.at(-1).ms, 500);
  // an error that will not pass by itself is asked again on the timer only
  const off = retryHarness([{ error: 'link token?' }]);
  off.p.onMessage(LINK);
  off.p.onMessage({ event: 'willAppear', action: STAT, context: 'a', payload: { settings: { stat: 'battery' } } });
  await settle();
  assert.deepEqual(off.waits, []);
  for (const e of ['can\'t reach', 'busy', 'not ready', 'HTTP 502', 'HTTP 408']) assert.equal(plugin.passing(e), true, e);
  for (const e of ['link token?', 'link off?', 'car?', 'cert changed', 'cert?', 'https only', 'bad link', 'HTTP 404']) assert.equal(plugin.passing(e), false, e);
});

test('a retry asks only its own kind: a car error does not ask the Wall Connectors again, nor the other way round', async () => {
  const down = { error: 'not ready' };
  for (const failing of ['car', 'wc']) {
    const waits = [];
    const count = { car: 0, wc: 0 };
    const p = plugin.createPlugin({
      send: () => {},
      fetch: async () => { count.car++; return failing === 'car' ? down : { data: NOW }; },
      fetchWc: async () => { count.wc++; return failing === 'wc' ? down : { data: WC_NOW }; },
      setTimer: () => 1,
      clearTimer: () => {},
      later: (fn, ms) => { waits.push({ fn, ms }); return waits.length; },
      cancel: () => {},
    });
    p.onMessage(LINK);
    p.onMessage({ event: 'willAppear', action: STAT, context: 'car', payload: { settings: { stat: 'battery' } } });
    p.onMessage({ event: 'willAppear', action: WC, context: 'wc', payload: { settings: { connector: 'wc1' } } });
    await settle();
    assert.deepEqual(count, { car: 1, wc: 1 }, `${failing}: each kind asked once at first`);
    assert.equal(waits.length, 1, `${failing}: only the failing kind waits to be asked again`);
    // the failing kind's retries (0.5 s, 1 s, 2 s) ask that kind only: the other keeps to its own timer
    for (let i = 1; i <= 3; i++) {
      waits.at(-1).fn();
      await settle();
      assert.equal(count[failing], 1 + i, `${failing}: its own retry ${i} asked it`);
      const other = failing === 'car' ? 'wc' : 'car';
      assert.equal(count[other], 1, `${failing}: retry ${i} did not ask the ${other} kind`);
    }
    assert.deepEqual(waits.map((w) => w.ms), [500, 1000, 2000, 4000]);
  }
});

test('the Wall Connector keys are drawn as soon as their own answer comes, while the car\'s request still waits', async () => {
  const sent = [];
  let release = null;
  const p = plugin.createPlugin({
    send: (m) => sent.push(m),
    fetch: () => new Promise((r) => { release = r; }),
    fetchWc: async () => ({ data: WC_NOW }),
    setTimer: () => 1,
    clearTimer: () => {},
  });
  const image = (context) => decodeURIComponent(sent.filter((m) => m.event === 'setImage' && m.context === context).at(-1).payload.image);
  p.onMessage(LINK);
  p.onMessage({ event: 'willAppear', action: STAT, context: 'car', payload: { settings: { stat: 'battery' } } });
  p.onMessage({ event: 'willAppear', action: WC, context: 'wc', payload: { settings: { connector: 'wc1' } } });
  await settle();
  assert.match(image('wc'), />7\.7</, 'drawn before the car answers');
  assert.match(image('car'), /…/);
  release({ data: NOW });
  await settle();
  assert.match(image('car'), /78%/);
});

test('a key\'s picture is sent only when it changed, and again when the key is shown again', async () => {
  const k = harness();
  k.p.onMessage({ event: 'didReceiveGlobalSettings', payload: { settings: { server: 'https://sentry.example', token: 't' } } });
  k.p.onMessage({ event: 'willAppear', context: 'a', payload: { settings: { stat: 'battery' } } });
  await settle();
  const images = () => k.sent.filter((m) => m.event === 'setImage').length;
  const n = images();
  k.tick();
  await settle();
  k.p.onMessage({ event: 'keyDown', context: 'a' });
  await settle();
  assert.equal(k.asked.length, 3);
  assert.equal(images(), n, 'the same values: nothing sent');
  k.p.onMessage({ event: 'willAppear', context: 'a', payload: { settings: { stat: 'battery' } } });
  assert.equal(images(), n + 1, 'shown again (another page): drawn whatever it showed');
});

test('one kept connection carries request after request, the pin checked once when it was opened', { skip: NO_OPENSSL }, async () => {
  const seen = [];
  let connections = 0;
  const server = https.createServer({ key: cert.key, cert: cert.pem, minVersion: 'TLSv1.3', keepAliveTimeout: 5000 }, answerWith(seen));
  server.on('secureConnection', () => { connections++; });
  const port = await listen(server);
  const cfg = { server: `https://127.0.0.1:${port}`, token: 'right-token', pin: `cert:${cert.fp}` };
  try {
    for (let i = 0; i < 3; i++) assert.deepEqual(await plugin.fetchNow(cfg), { data: NOW });
    assert.deepEqual(await plugin.fetchNow({ ...cfg, token: 'wrong' }), { error: 'link token?' });
    assert.deepEqual(await plugin.fetchWallConnectors(cfg), { data: WC_NOW });
    assert.equal(seen.length, 5);
    assert.equal(connections, 1, 'one connection for all five');
    // the server closes it while it waits unused: the next request opens a new one, and is answered
    server.closeIdleConnections();
    await new Promise((r) => setTimeout(r, 50));
    assert.deepEqual(await plugin.fetchNow(cfg), { data: NOW });
    assert.equal(connections, 2);
    // a 429's Retry-After reaches the plugin
    const busy = https.createServer({ key: cert.key, cert: cert.pem }, (req, res) => {
      res.writeHead(429, { 'content-type': 'application/json', 'retry-after': '7' });
      res.end(JSON.stringify({ error: { code: 'throttled', message: 'x' } }));
    });
    const p2 = await listen(busy);
    try {
      assert.deepEqual(await plugin.fetchNow({ ...cfg, server: `https://127.0.0.1:${p2}` }), { error: 'busy', retryAfter: 7 });
    } finally { busy.closeAllConnections(); busy.close(); }
  } finally { server.closeAllConnections(); server.close(); }
});

test('plain http to this computer keeps its connection too', async () => {
  const seen = [];
  let connections = 0;
  const server = http.createServer({ keepAliveTimeout: 5000 }, answerWith(seen));
  server.on('connection', () => { connections++; });
  const port = await listen(server);
  try {
    for (let i = 0; i < 3; i++) assert.deepEqual(await plugin.fetchNow({ server: `http://127.0.0.1:${port}`, token: 'right-token' }), { data: NOW });
    assert.equal(connections, 1);
  } finally { server.closeAllConnections(); server.close(); }
});
