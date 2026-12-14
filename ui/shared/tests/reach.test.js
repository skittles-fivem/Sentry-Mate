// Tests of reach.js: the address given to another device, for every way this page can have been opened. Made-up addresses.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { rhLoopback, rhAddress, rhUrl, rhGuess, rhHint } from '../reach.js';

const names = ['localhost', '192.0.2.57', 'nas.example'];   // the first one an old address
const net = (host, { proxied = false, http2 = true, web = 10101, upload = 10100 } = {}) => ({
  inbound: [{ purpose: 'web', port: web }, { purpose: 'upload', port: upload }], certificate: { names }, reached: { host, proxied, http2 } });
const at = (url) => { const u = new URL(url); return { protocol: u.protocol, hostname: u.hostname, host: u.host, port: u.port }; };
const guess = (url, network, kind, inside) => rhGuess({ location: at(url), network, kind, inside });
const texts = (g) => g.choices.map((c) => `${c.host}:${c.port}`);

test('opened straight at the server: that address, and the certificate\'s only offered as maybe old', () => {
  for (const [url, want] of [['https://192.0.2.3:10101/', 'mqtts://192.0.2.3:10101'], ['https://nas.lan:10101/', 'mqtts://nas.lan:10101'],
    ['https://NAS.lan:10101/', 'mqtts://nas.lan:10101'], ['https://[2001:db8::3]:10101/', 'mqtts://[2001:db8::3]:10101']]) {
    const g = guess(url, net(at(url).host));
    assert.ok(g.sure, url);
    assert.equal(g.how, 'direct');
    assert.equal(rhUrl('mqtts', g.at), want);
    assert.deepEqual(texts(g), ['192.0.2.57:10101', 'nas.example:10101']);
    for (const c of g.choices) assert.match(c.why, /certificate: may be an old address/);
    const up = guess(url, net(at(url).host), 'upload');
    assert.ok(up.sure);
    assert.deepEqual([up.assumed, g.assumed], [true, false], 'the upload port outside is not proven: the page asks');
    assert.equal(up.web, 10101);
    assert.deepEqual([up.at.host, up.at.port, up.port, up.inside], [g.at.host, 10100, 10100, 10100]);
    assert.deepEqual(texts(up), ['192.0.2.57:10100', 'nas.example:10100']);
  }
  // the certificate's own name opened: not offered twice
  assert.deepEqual(texts(guess('https://nas.example:10101/', net('nas.example:10101'))), ['192.0.2.57:10101']);
});

test('a mapped port: the outside one for the broker, and the upload port asked for', () => {
  const n = net('192.0.2.3:600');
  const g = guess('https://192.0.2.3:600/', n);
  assert.equal(rhUrl('mqtts', g.at), 'mqtts://192.0.2.3:600');
  assert.equal(g.port, 600);
  assert.deepEqual(texts(g), ['192.0.2.57:600', 'nas.example:600']);
  const up = guess('https://192.0.2.3:600/', n, 'upload');
  assert.deepEqual([up.sure, up.how, up.at, up.port, up.inside], [false, 'mapped', null, null, 10100]);
  assert.deepEqual(texts(up), ['192.0.2.3:10100', '192.0.2.57:10100', 'nas.example:10100'], 'the page\'s own first');
  assert.match(up.choices[0].why, /if the upload port is not mapped/);
});

test('the server on port 443 itself, where browsers leave the port out', () => {
  const g = guess('https://car.example/', net('car.example', { web: 443 }));
  assert.equal(rhUrl('mqtts', g.at), 'mqtts://car.example:443');
  assert.ok(guess('https://car.example/', net('car.example:443', { web: 443 })).sure);
});

test('through a proxy nothing is guessed: the likely ones are offered', () => {
  for (const n of [net('car.example', { proxied: true, http2: false }), net('car.example', { proxied: true }), net('127.0.0.1:10101'), net('192.0.2.57:10101'), net('car.example:10101'), net(null)]) {
    const g = guess('https://car.example/', n);
    assert.equal(g.how, 'proxy');
    assert.equal(g.sure, false);
    assert.equal(g.at, null);
    assert.equal(g.port, 10101);
    assert.deepEqual(texts(g), ['car.example:10101', '192.0.2.57:10101', 'nas.example:10101']);
  }
  // a proxy on the server's own port number too
  assert.equal(guess('https://car.example:10101/', net('car.example:10101', { proxied: true })).how, 'proxy');
  assert.deepEqual(texts(guess('https://car.example/', net('car.example', { proxied: true }), 'upload')), ['car.example:10100', '192.0.2.57:10100', 'nas.example:10100']);
});

test('a proxy that says nothing speaks HTTP/1.1 to the server: asked', () => {
  for (const url of ['https://car.example:10101/', 'https://car.example/', 'https://192.0.2.3:600/']) {
    for (const kind of ['web', 'upload']) {
      const g = guess(url, net(at(url).host, { http2: false }), kind);
      assert.deepEqual([g.how, g.sure, g.at], ['unknown', false, null], `${url} ${kind}`);
    }
  }
  // a server that does not say the version proves nothing either
  assert.equal(guess('https://nas.lan:10101/', { ...net('x'), reached: { host: 'nas.lan:10101', proxied: false } }).how, 'unknown');
});

test('port 443 in front of another one, and no proxy says so: asked, as it may be a port mapping', () => {
  const g = guess('https://car.example/', net('car.example'));
  assert.equal(g.how, 'unknown');
  assert.equal(g.port, null, 'the inside port can be another server outside');
  assert.deepEqual(texts(g), ['car.example:443', 'car.example:10101', '192.0.2.57:443', '192.0.2.57:10101', 'nas.example:443', 'nas.example:10101']);
});

test('on the server itself, over a VPN, or with no answer from the server: asked', () => {
  for (const url of ['https://localhost:10101/', 'https://127.0.0.1:10101/', 'https://[::1]:10101/', 'https://app.localhost:10101/']) {
    const g = guess(url, net(at(url).host));
    assert.deepEqual([g.how, g.at, g.port], ['local', null, 10101], url);
    assert.deepEqual(texts(g), ['192.0.2.57:10101', 'nas.example:10101']);
  }
  // localhost:600 says that the web port is mapped: the outside one first, and no port is filled in
  const l = guess('https://localhost:600/', net('localhost:600'));
  assert.deepEqual([l.how, l.at, l.port], ['local', null, null]);
  assert.deepEqual(texts(l).slice(0, 2), ['192.0.2.57:600', '192.0.2.57:10101']);
  assert.equal(guess('https://localhost:600/', net('localhost:600'), 'upload').port, null);
  for (const url of ['https://100.101.102.103:10101/', 'https://nas.tail1234.ts.net:10101/', 'https://[fd7a:115c:a1e0::1]:10101/', 'https://nas.netbird.cloud:10101/', 'https://nas.netbird.selfhosted:10101/']) {
    const g = guess(url, net(at(url).host));
    assert.deepEqual([g.how, g.at], ['vpn', null], url);
    assert.equal(g.choices.length, 3);
    assert.equal(g.choices[0].host, at(url).hostname.replace(/[[\]]/g, ''));
    assert.match(g.choices[0].why, /only for a device on that VPN/);
  }
  assert.ok(guess('https://100.20.1.1:10101/', net('100.20.1.1:10101')).sure, 'not the VPN\'s range');
  for (const n of [null, { ...net('x'), reached: undefined }]) {
    const g = guess('https://192.0.2.3:10101/', n);
    assert.equal(g.how, 'unknown');
    assert.equal(texts(g)[0], '192.0.2.3:10101');
  }
  assert.deepEqual(texts(guess('https://192.0.2.3:10101/', null, 'upload')), ['192.0.2.3:10100']);
  assert.deepEqual(texts(guess('https://192.0.2.3:10101/', null, 'upload', 10200)), ['192.0.2.3:10200'], 'the port the caller knows');
});

test('a typed address', () => {
  for (const [t, want] of [['nas.example', 'mqtts://nas.example:8443'], [' NAS ', 'mqtts://nas:8443'], ['https://nas.example/settings', 'mqtts://nas.example:8443'],
    ['192.0.2.7:443', 'mqtts://192.0.2.7:443'], ['2001:db8::7', 'mqtts://[2001:db8::7]:8443'], ['[2001:db8::7]:443', 'mqtts://[2001:db8::7]:443']]) assert.equal(rhUrl('mqtts', rhAddress(t, 8443)), want, t);
  for (const bad of ['', null, 'localhost', '127.0.0.1', '[::1]', '0.0.0.0', 'a b', 'nas:port', 'nas:99999', 'nas:0', '-x', 'user@nas', '*.example',
    '192', '192.0.2', '192.0.2.300', '192.0.2.7.1', 'nas.7']) assert.equal(rhAddress(bad, 8443), null, String(bad));
  assert.equal(rhAddress('nas.example', null), null);
  // a program on this computer may use this computer's own address
  assert.deepEqual(rhAddress('localhost:600', 443, { loopback: true }), { host: 'localhost', port: 600 });
  assert.deepEqual(rhAddress('[::1]', 443, { loopback: true }), { host: '::1', port: 443 });
  assert.equal(rhUrl('https', { host: 'nas.example', port: 10100 }, '/api/can/logs'), 'https://nas.example:10100/api/can/logs');
  assert.equal(rhUrl('https', null), null);
  assert.ok(rhLoopback('') && !rhLoopback('nas.example'));
  for (const x of ['host.docker.internal', 'gateway.docker.internal', 'localhost.localdomain', '[::ffff:7f00:1]', '::ffff:7fab:0102', '::ffff:127.0.0.1']) assert.ok(rhLoopback(x), x);
  for (const x of ['::ffff:c000:203', 'docker.internal.example', '2001:db8::7f00:1']) assert.ok(!rhLoopback(x), x);
});

test('what to know about an address', () => {
  for (const x of ['nas.local', 'nas']) assert.match(rhHint(x), /some devices can’t find a name/);
  for (const x of ['192.168.0.9', '10.0.0.9', '172.16.0.9', '172.31.0.9', 'fd00::9', 'fe80::9']) assert.match(rhHint(x), /connected over a VPN now/, x);
  assert.match(rhHint('nas.example'), /the other device must be able to find it/);
  for (const x of ['nas.tail1234.ts.net', 'nas.netbird.cloud', 'nas.netbird.selfhosted', '100.101.102.103']) assert.match(rhHint(x), /same VPN/, x);
  for (const x of ['192.0.2.3', '172.32.0.9', '2001:db8::7', '']) assert.equal(rhHint(x), null, x);
  // for a device in a car: where an address of the home network stops working, and what to do about it
  for (const x of ['nas.local', 'nas', '192.168.0.9']) assert.match(rhHint(x, { car: true }), /only while the car is on your home network.*VPN/, x);
  assert.equal(rhHint('192.0.2.3', { car: true }), null);
  assert.doesNotMatch(rhHint('nas.example', { car: true }), /home network/);
});
