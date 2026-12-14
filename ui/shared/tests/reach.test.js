// Tests of reach.js: the address given to another device, for every way this page can have been opened. Made-up addresses.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { rhLoopback, rhAddress, rhUrl, rhGuess, rhHint } from '../reach.js';

const names = ['localhost', '192.0.2.57', 'nas.example'];   // the first one an old address
const net = (host, { proxied = false, web = 10101, upload = 10100 } = {}) => ({
  inbound: [{ purpose: 'web', port: web }, { purpose: 'upload', port: upload }], certificate: { names }, reached: { host, proxied } });
const at = (url) => { const u = new URL(url); return { protocol: u.protocol, hostname: u.hostname, host: u.host, port: u.port }; };
const guess = (url, network, kind) => rhGuess({ location: at(url), network, kind });
const texts = (g) => g.choices.map((c) => `${c.host}:${c.port}`);

test('opened straight at the server: that address, never the certificate\'s', () => {
  for (const [url, want] of [['https://192.0.2.3:10101/', 'mqtts://192.0.2.3:10101'], ['https://nas.lan:10101/', 'mqtts://nas.lan:10101'],
    ['https://NAS.lan:10101/', 'mqtts://nas.lan:10101'], ['https://[2001:db8::3]:10101/', 'mqtts://[2001:db8::3]:10101']]) {
    const g = guess(url, net(at(url).host));
    assert.ok(g.sure, url);
    assert.equal(rhUrl('mqtts', g.at), want);
    assert.equal(g.choices.length, 0);
    assert.equal(guess(url, net(at(url).host), 'upload').at.port, 10100);
    assert.equal(guess(url, net(at(url).host), 'upload').mapped, false);
  }
});

test('a mapped port: the outside one for the broker, and the upload port asked about', () => {
  const g = guess('https://192.0.2.3:600/', net('192.0.2.3:600'));
  assert.equal(rhUrl('mqtts', g.at), 'mqtts://192.0.2.3:600');
  const up = guess('https://192.0.2.3:600/', net('192.0.2.3:600'), 'upload');
  assert.ok(up.sure && up.mapped);
  assert.equal(up.at.port, 10100);
});

test('the server on port 443 itself, where browsers leave the port out', () => {
  const g = guess('https://car.example/', net('car.example', { web: 443 }));
  assert.equal(rhUrl('mqtts', g.at), 'mqtts://car.example:443');
  assert.ok(guess('https://car.example/', net('car.example:443', { web: 443 })).sure);
});

test('through a proxy nothing is guessed: the likely ones are offered', () => {
  for (const n of [net('car.example', { proxied: true }), net('127.0.0.1:10101'), net('192.0.2.57:10101'), net('car.example:10101'), net(null)]) {
    const g = guess('https://car.example/', n);
    assert.equal(g.how, 'proxy');
    assert.equal(g.sure, false);
    assert.equal(g.at, null);
    assert.deepEqual(texts(g), ['192.0.2.57:10101', 'nas.example:10101', 'car.example:10101']);
  }
  // a proxy on the server's own port number too
  assert.equal(guess('https://car.example:10101/', net('car.example:10101', { proxied: true })).how, 'proxy');
  assert.deepEqual(texts(guess('https://car.example/', net('car.example', { proxied: true }), 'upload')), ['192.0.2.57:10100', 'nas.example:10100', 'car.example:10100']);
});

test('port 443 in front of another one, and no proxy says so: asked, as it may be a port mapping', () => {
  const g = guess('https://car.example/', net('car.example'));
  assert.equal(g.how, 'unknown');
  assert.deepEqual(texts(g), ['192.0.2.57:10101', 'nas.example:10101', 'car.example:443', 'car.example:10101']);
});

test('on the server itself, over a VPN, or with no answer from the server: asked', () => {
  for (const url of ['https://localhost:10101/', 'https://127.0.0.1:10101/', 'https://[::1]:10101/', 'https://app.localhost:10101/']) {
    const g = guess(url, net(at(url).host));
    assert.equal(g.how, 'local', url);
    assert.deepEqual(texts(g), ['192.0.2.57:10101', 'nas.example:10101']);
  }
  for (const url of ['https://100.101.102.103:10101/', 'https://nas.tail1234.ts.net:10101/', 'https://[fd7a:115c:a1e0::1]:10101/']) {
    const g = guess(url, net(at(url).host));
    assert.equal(g.how, 'vpn', url);
    assert.equal(g.choices.length, 3);
  }
  assert.ok(guess('https://100.20.1.1:10101/', net('100.20.1.1:10101')).sure, 'not the VPN\'s range');
  for (const n of [null, { ...net('x'), reached: undefined }]) {
    const g = guess('https://192.0.2.3:10101/', n);
    assert.equal(g.how, 'unknown');
    assert.ok(texts(g).includes('192.0.2.3:10101'));
  }
});

test('a typed address', () => {
  for (const [t, want] of [['nas.example', 'mqtts://nas.example:8443'], [' NAS ', 'mqtts://nas:8443'], ['https://nas.example/settings', 'mqtts://nas.example:8443'],
    ['192.0.2.7:443', 'mqtts://192.0.2.7:443'], ['2001:db8::7', 'mqtts://[2001:db8::7]:8443'], ['[2001:db8::7]:443', 'mqtts://[2001:db8::7]:443']]) assert.equal(rhUrl('mqtts', rhAddress(t, 8443)), want, t);
  for (const bad of ['', null, 'localhost', '127.0.0.1', '[::1]', '0.0.0.0', 'a b', 'nas:port', 'nas:99999', '-x', 'user@nas', '*.example']) assert.equal(rhAddress(bad, 8443), null, String(bad));
  assert.equal(rhAddress('nas.example', null), null);
  assert.equal(rhUrl('https', { host: 'nas.example', port: 10100 }, '/api/can/logs'), 'https://nas.example:10100/api/can/logs');
  assert.equal(rhUrl('https', null), null);
  assert.ok(rhLoopback('') && !rhLoopback('nas.example'));
  assert.ok(rhHint('nas.local') && rhHint('nas') && !rhHint('nas.example') && !rhHint('192.0.2.3') && !rhHint('2001:db8::7'));
});
