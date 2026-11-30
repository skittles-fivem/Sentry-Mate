// Tests for streamdeck.js: the Stream Deck link's words and rules (docs/ui-api.md, "Integrations: Stream Deck"),
// and that the page's link is the one the plugin reads (ui/streamdeck/com.sentrymate.stats.sdPlugin/link.js).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { DECK_BASE, DECK_PLUGIN_HREF, deckLink, deckCars, deckBody, deckPinShort, deckCarNames, deckErrorText } from '../streamdeck.js';

const require = createRequire(import.meta.url);
const link = require('../../streamdeck/com.sentrymate.stats.sdPlugin/link.js');
const FP = '0123456789abcdef'.repeat(4);

test('the routes', () => {
  assert.equal(DECK_BASE, 'integrations/stream-deck');
  assert.equal(DECK_PLUGIN_HREF, '/api/v1/integrations/stream-deck/plugin');
});

test('the page\'s link is the server\'s path behind this address, and the plugin reads it', () => {
  const made = { link_path: `/api/v1/deck/now?token=smd_madeUp&pin=cert:${FP}` };
  const l = deckLink('https://192.0.2.10:10101/', made);
  assert.equal(l, `https://192.0.2.10:10101/api/v1/deck/now?token=smd_madeUp&pin=cert:${FP}`);
  assert.deepEqual(link.fromLink(l), { server: 'https://192.0.2.10:10101', token: 'smd_madeUp', pin: `cert:${FP}` });
  assert.equal(link.DECK_PATH, '/api/v1/deck/now');
  assert.equal(deckLink('https://x.example', null), '');
});

test('the cars of a new link, in the list\'s order; the body', () => {
  const cars = [{ id: 'c1', name: 'Comet' }, { id: 'c2', name: 'Atlas' }, { id: 'c3' }];
  assert.deepEqual(deckCars(['c3', 'c1', 'c9'], cars), ['c1', 'c3']);
  assert.deepEqual(deckBody(['c1'], { password: 'pw' }), { cars: ['c1'], confirm_password: 'pw' });
  assert.deepEqual(deckBody(['c1'], { password: 'pw', two_step: '123456' }), { cars: ['c1'], confirm_password: 'pw', code: '123456' });
  assert.equal(deckCarNames(cars), 'Comet, Atlas, c3');
});

test('the pin in short; errors in words', () => {
  assert.equal(deckPinShort(`cert:${FP}`), '01:23:45:67:89:AB:CD:EF…');
  assert.equal(deckPinShort(null), null);
  assert.equal(deckPinShort('cert:abc'), null);
  assert.match(deckErrorText({ code: 'no_link' }), /turned off already/);
  assert.equal(deckErrorText({ code: 'invalid', fields: { cars: 'Pick at least one car.' } }), 'Pick at least one car.');
  assert.equal(deckErrorText({ code: 'other', message: 'Something.' }), 'Something.');
});
