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
const { DECK_STATS } = require(path.join(DIR, 'stats.js'));
const link = require(path.join(DIR, 'link.js'));
const plugin = require(path.join(DIR, 'bin', 'plugin.js'));

const FP = 'ab'.repeat(32);
const NOW = { at_ms: 1_700_000_000_000, age_s: 12, stale: false, car: { id: 'c1', name: 'Made-up car' }, units: { distance: 'km', temperature: 'c', pressure: 'bar', range: 'rated' },
  stats: { battery: { label: 'Battery', value: 78, unit: '%', text: '78%' }, range: { label: 'Range', value: 312, unit: 'km', text: '312 km' }, state: { label: 'State', value: 'Charging', unit: '', text: 'Charging' }, speed: { label: 'Speed', value: null, unit: 'km/h', text: '—' } } };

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
  assert.deepEqual(plugin.keyFace(cfg, 'range', { data: NOW }), { title: 'Range', value: '312', unit: 'km', foot: 'now', dim: false, ink: null });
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
    res.end(JSON.stringify(NOW));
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
  assert.equal(m.Category, 'Sentry Mate');
  assert.equal(m.Nodejs.Version, '20');
  assert.deepEqual(m.Actions.map((a) => a.UUID), ['com.sentrymate.stats.stat']);
  assert.ok(m.Actions[0].UUID.startsWith(`${path.basename(DIR, '.sdPlugin')}.`));
  for (const f of [m.CodePath, m.PropertyInspectorPath]) assert.ok(fs.existsSync(path.join(DIR, f)), f);
  for (const img of [m.Icon, m.CategoryIcon, m.Actions[0].Icon, m.Actions[0].States[0].Image]) {
    for (const suffix of ['.png', '@2x.png']) assert.ok(fs.existsSync(path.join(DIR, `${img}${suffix}`)), `${img}${suffix}`);
  }
  // no packages: only node's own modules and the plugin's files
  const src = fs.readFileSync(path.join(DIR, m.CodePath), 'utf8');
  for (const [, mod] of src.matchAll(/require\('([^']+)'\)/g)) assert.ok(['crypto', 'http', 'https', 'net', 'tls', '../stats.js', '../link.js'].includes(mod), mod);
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
