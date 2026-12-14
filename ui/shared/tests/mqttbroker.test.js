// Tests for mqttbroker.js: the words and rules of the built-in MQTT broker's page.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { MB_BASE, MB_ACCESS, MB_DEFAULT, mbPrefixProblem, mbCarPrefixProblem, mbUrl, mbPin, mbPinHex, mbTopics, mbAccessText, mbClientsText, mbErrorText, mbUsbPrefixHint, mbHereHost, mbAtHere, mbOverlap, mbNewReaders, mbManaged, MB_CAR_LEVELS } from '../mqttbroker.js';

test('prefixes follow Sentry USB\'s rule', () => {
  for (const ok of ['screenmate', 'sentrymate/red-car', 'a_b-c/d9', 'x'.repeat(64)]) assert.equal(mbPrefixProblem(ok), null, ok);
  for (const bad of ['', '  ', '/screenmate', 'screenmate/', 'a//b', 'a+b', 'a#', 'a b', 'x'.repeat(65), '$SYS']) assert.ok(mbPrefixProblem(bad), bad);
});

test('the addresses to paste, IPv6 in brackets', () => {
  assert.equal(mbUrl('mqtts', 'sentrymate.example', 8443), 'mqtts://sentrymate.example:8443');
  assert.equal(mbUrl('ssl', '192.0.2.7', 443), 'ssl://192.0.2.7:443');
  assert.equal(mbUrl('mqtts', '2001:db8::7', 8443), 'mqtts://[2001:db8::7]:8443');
  assert.equal(mbUrl('mqtts', '[2001:db8::7]', 8443), 'mqtts://[2001:db8::7]:8443');
  assert.equal(mbUrl('mqtts', null, 8443), null);
  assert.equal(mbUrl('mqtts', 'h', null), null);
});

test('the pin in both forms', () => {
  const hex = 'ab'.repeat(32);
  const colons = hex.match(/../g).join(':');
  assert.equal(mbPin(colons), 'AB:'.repeat(31) + 'AB');
  assert.equal(mbPin(hex.toUpperCase()), mbPin(colons));
  assert.equal(mbPinHex(colons.toUpperCase()), hex);
  assert.equal(mbPin('abcd'), null);
  assert.equal(mbPinHex(null), null);
});

test('words for access, clients, topics and errors', () => {
  assert.equal(MB_BASE, 'integrations/mqtt-broker');
  assert.deepEqual(Object.keys(MB_ACCESS), ['bridge', 'read']);
  assert.deepEqual(MB_DEFAULT.read, ['sentrymate']);
  assert.equal(MB_DEFAULT.bridge, 'canbridge');
  assert.equal(mbAccessText({ access: 'bridge', prefix: 'screenmate' }), 'Publish and read under screenmate');
  assert.equal(mbAccessText({ access: 'read', read: ['screenmate', 'sentrymate/red-car'] }), 'Read only under screenmate, sentrymate/red-car');
  assert.equal(mbAccessText({ access: 'read', read: [] }), 'Read only under sentrymate');
  assert.equal(mbClientsText(0), 'No client connected');
  assert.equal(mbClientsText(1), '1 client connected');
  assert.equal(mbClientsText(3), '3 clients connected');
  const t = mbTopics('sentrymate/red-car').map(([x]) => x);
  assert.ok(t.includes('sentrymate/red-car/json/BMSminPackTemperature') && t.includes('sentrymate/red-car/status'));
  assert.equal(mbErrorText({ code: 'mqtt_broker_off' }), 'Turn the built-in MQTT broker on first.');
  assert.equal(mbErrorText({ code: 'other', message: 'Said so.' }), 'Said so.');
  assert.equal(mbErrorText(null), '');
});

test('a login car control made is shown, not changed here', () => {
  const link = { id: 'b3', kind: 'carlink', car: 'c1', access: 'carlink', prefix: null, read: [] };
  assert.ok(mbManaged(link));
  for (const other of [{ kind: null, access: 'read', read: [] }, { access: 'bridge' }, null, undefined]) assert.equal(mbManaged(other), false);
  assert.match(mbAccessText(link, 'Comet'), /^Car control of Comet only/);
  assert.match(mbAccessText(link), /^Car control of c1 only/);
  assert.deepEqual(mbNewReaders([{ name: 'Link', ...link }], 'sentrymate/red-car'), []);
  assert.match(mbErrorText({ code: 'car_control_login' }), /Car control made this login/);
});

test('no login and no car takes car control\'s topics', () => {
  for (const bad of ['sentrymate-cmd', 'sentrymate-cmd/c1', ' sentrymate-cmd/x ']) {
    assert.match(mbPrefixProblem(bad), /kept for car control/, bad);
    assert.match(mbCarPrefixProblem(bad), /kept for car control/, bad);
  }
  assert.equal(mbPrefixProblem('sentrymate-cmd2'), null, 'a name that only begins the same');
});

test('the hint under Sentry USB\'s prefix warns when its login may not read it', () => {
  assert.equal(mbUsbPrefixHint(null), null);
  assert.equal(mbUsbPrefixHint({ prefix: 'screenmate', prefixes: ['screenmate'], prefix_readable: true, username: 'sentry-usb' }), null);
  assert.equal(mbUsbPrefixHint({ prefix: 'screenmate', prefixes: ['screenmate', 'sentrymate/red-car'], prefix_readable: true }), 'or sentrymate/red-car');
  assert.match(mbUsbPrefixHint({ prefix: 'screenmate-2', prefixes: [], prefix_readable: false, username: 'sentry-usb' }), /may not read this prefix/);
  // (no read-only login yet: nothing to warn of)
  assert.equal(mbUsbPrefixHint({ prefix: 'screenmate-2', prefixes: ['screenmate-2'], prefix_readable: false, username: null }), null);
});

test('the paste address is the host the page was opened at, unless it is a loopback one', () => {
  assert.equal(mbHereHost('192.0.2.20'), '192.0.2.20');
  assert.equal(mbHereHost('Sentry.Example'), 'sentry.example');
  for (const loop of ['localhost', 'app.localhost', '127.0.0.1', '[::1]', '', null, undefined]) assert.equal(mbHereHost(loop), null, String(loop));
});

test('a car\'s prefix is any valid prefix that overlaps no other car\'s nor a bridge\'s', () => {
  for (const ok of ['sentrymate/red-car', 'screenmate', 'garage/red', 'home_a/cars/one-1', 'x', `${'a/'.repeat(MB_CAR_LEVELS - 1)}a`]) assert.equal(mbCarPrefixProblem(ok), null, ok);
  for (const bad of ['', 'sentrymate', '/red', 'red/', 'a//b', '$SYS/red', 'a b', 'a+b', 'x'.repeat(65), `${'a/'.repeat(MB_CAR_LEVELS)}a`]) assert.ok(mbCarPrefixProblem(bad), bad);
  assert.equal(mbCarPrefixProblem(' garage/red '), null, 'trimmed');
  const others = { cars: ['garage/red', 'sentrymate/blue-car'], bridges: ['canbridge'] };
  assert.equal(mbCarPrefixProblem('garage/green', others), null);
  assert.equal(mbCarPrefixProblem('sentrymate/blue-car-2', others), null, 'a name that only begins the same');
  assert.match(mbCarPrefixProblem('garage/red', others), /Another car is under garage\/red/);
  assert.match(mbCarPrefixProblem('garage', others), /Another car/);
  assert.match(mbCarPrefixProblem('garage/red/x', others), /Another car/);
  assert.match(mbCarPrefixProblem('canbridge/red', others), /bridge login publishes under canbridge/);
  assert.match(mbCarPrefixProblem('canbridge', others), /bridge/);
});

test('prefixes overlap when one is the other or under it', () => {
  assert.ok(mbOverlap('a', 'a') && mbOverlap('a', 'a/b') && mbOverlap('a/b/c', 'a'));
  assert.ok(!mbOverlap('a', 'ab') && !mbOverlap('a/b', 'a/c') && !mbOverlap('red-car', 'red-car-2'));
});

test('a car moved to another prefix names the read-only logins newly handed it', () => {
  const logins = [
    { name: 'R1', access: 'read', read: ['sentrymate/red-car'] },
    { name: 'All', access: 'read', read: ['sentrymate'] },
    { name: 'Garage', access: 'read', read: ['garage'] },
    { name: 'Bridge', access: 'bridge', prefix: 'sentrymate/red-car' },
  ];
  assert.deepEqual(mbNewReaders(logins, 'sentrymate/red-car', 'garage/blue'), ['R1', 'All']);
  assert.deepEqual(mbNewReaders(logins, 'sentrymate/red-car', 'sentrymate/blue'), ['R1']);
  assert.deepEqual(mbNewReaders(logins, 'garage/red', 'sentrymate/red-car'), ['Garage']);
  assert.deepEqual(mbNewReaders(logins, 'home/red', 'sentrymate/red-car'), []);
  assert.deepEqual(mbNewReaders(null, 'x'), []);
});

test('an address to enter elsewhere has the host the page was opened at', () => {
  assert.equal(mbAtHere('mqtts://192.0.2.57:10101', '192.0.2.3'), 'mqtts://192.0.2.3:10101');
  assert.equal(mbAtHere('https://old.example:10100/api/can/logs', 'Nas.Example'), 'https://nas.example:10100/api/can/logs');
  assert.equal(mbAtHere('mqtts://[2001:db8::1]:10101', '192.0.2.3'), 'mqtts://192.0.2.3:10101');
  assert.equal(mbAtHere('mqtts://192.0.2.57:10101', '[2001:db8::3]'), 'mqtts://[2001:db8::3]:10101');
  for (const loop of ['localhost', '127.0.0.1', '[::1]', '']) assert.equal(mbAtHere('mqtts://192.0.2.57:10101', loop), 'mqtts://192.0.2.57:10101');
  assert.equal(mbAtHere(null, '192.0.2.3'), null);
});
