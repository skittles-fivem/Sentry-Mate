// Tests for mqttbroker.js: the words and rules of the built-in MQTT broker's page.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { MB_BASE, MB_ACCESS, MB_DEFAULT, mbPrefixProblem, mbCarPrefixProblem, mbUrl, mbPin, mbPinHex, mbTopics, mbAccessText, mbClientsText, mbErrorText, mbUsbPrefixHint } from '../mqttbroker.js';

test('prefixes follow Sentry USB\'s rule', () => {
  for (const ok of ['screenmate', 'sentrymate/red-car', 'a_b-c/d9', 'x'.repeat(64)]) assert.equal(mbPrefixProblem(ok), null, ok);
  for (const bad of ['', '  ', '/screenmate', 'screenmate/', 'a//b', 'a+b', 'a#', 'a b', 'x'.repeat(65), '$SYS']) assert.ok(mbPrefixProblem(bad), bad);
  assert.equal(mbCarPrefixProblem('sentrymate/red-car'), null);
  assert.ok(mbCarPrefixProblem('screenmate'));
  assert.ok(mbCarPrefixProblem('sentrymate'));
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
  assert.deepEqual(MB_DEFAULT.read, ['screenmate', 'sentrymate']);
  assert.equal(mbAccessText({ access: 'bridge', prefix: 'screenmate' }), 'Publish and read under screenmate');
  assert.equal(mbAccessText({ access: 'read', read: ['screenmate', 'sentrymate/red-car'] }), 'Read only under screenmate, sentrymate/red-car');
  assert.equal(mbAccessText({ access: 'read', read: [] }), 'Read only under screenmate, sentrymate');
  assert.equal(mbClientsText(0), 'No client connected');
  assert.equal(mbClientsText(1), '1 client connected');
  assert.equal(mbClientsText(3), '3 clients connected');
  const t = mbTopics('sentrymate/red-car').map(([x]) => x);
  assert.ok(t.includes('sentrymate/red-car/json/BMSminPackTemperature') && t.includes('sentrymate/red-car/status'));
  assert.equal(mbErrorText({ code: 'mqtt_broker_off' }), 'Turn the built-in MQTT broker on first.');
  assert.equal(mbErrorText({ code: 'other', message: 'Said so.' }), 'Said so.');
  assert.equal(mbErrorText(null), '');
});

test('the hint under Sentry USB\'s prefix warns when its login may not read it', () => {
  assert.equal(mbUsbPrefixHint(null), null);
  assert.equal(mbUsbPrefixHint({ prefix: 'screenmate', prefixes: ['screenmate'], prefix_readable: true, username: 'sentry-usb' }), null);
  assert.equal(mbUsbPrefixHint({ prefix: 'screenmate', prefixes: ['screenmate', 'sentrymate/red-car'], prefix_readable: true }), 'or sentrymate/red-car');
  assert.match(mbUsbPrefixHint({ prefix: 'screenmate-2', prefixes: [], prefix_readable: false, username: 'sentry-usb' }), /may not read this prefix/);
  // (no read-only login yet: nothing to warn of)
  assert.equal(mbUsbPrefixHint({ prefix: 'screenmate-2', prefixes: ['screenmate-2'], prefix_readable: false, username: null }), null);
});
