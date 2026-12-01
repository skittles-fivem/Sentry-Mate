// Tests for orientstore.js: the pack numbering kept under a car's id is forgotten with the car, and on sign-out.
import { test, beforeEach } from 'node:test';
import assert from 'node:assert/strict';

import './fake-browser.js';
import { ORIENT_PREFIX, orientKey, forgetOrient, forgetAllOrients, onOrientForgotten } from '../orientstore.js';

beforeEach(() => { globalThis.localStorage.clear(); });

const keys = () => Array.from({ length: globalThis.localStorage.length }, (_, i) => globalThis.localStorage.key(i)).sort();

test('forgetOrient drops one car\'s key and tells the listeners, and leaves every other key', () => {
  const told = [];
  onOrientForgotten((id) => told.push(id));
  const ls = globalThis.localStorage;
  ls.setItem(orientKey('c1'), '{"start":"rear","order":"ltr"}');
  ls.setItem(orientKey('c2'), '{"start":"rear","order":"rtl"}');
  ls.setItem('sentrymate.signed-in', '1');
  forgetOrient('c1');
  assert.deepEqual(keys(), [orientKey('c2'), 'sentrymate.signed-in'].sort());
  assert.deepEqual(told, ['c1']);
  forgetOrient(null);
  forgetOrient('');
  assert.deepEqual(told, ['c1'], 'no car: nothing forgotten');
  forgetOrient('c9', {}); // nothing there, no storage: no error
  forgetOrient('c9', { get localStorage() { throw new Error('blocked'); } });
});

test('forgetAllOrients drops every car\'s key and no other, and storage that throws is no error', () => {
  const ls = globalThis.localStorage;
  const told = [];
  onOrientForgotten((id) => told.push(id));
  ls.setItem(orientKey('c1'), 'x');
  ls.setItem(orientKey('c2'), 'x');
  ls.setItem('sentrymate.signed-in', '1');
  ls.setItem('sentrymate.pack-orient', 'not a car'); // no dot after the prefix: not a car's key
  forgetAllOrients();
  assert.deepEqual(keys(), ['sentrymate.pack-orient', 'sentrymate.signed-in']);
  assert.ok(told.includes(null));
  assert.ok(orientKey('c1').startsWith(ORIENT_PREFIX));
  // a plain object as storage (no key()/length), and one that throws
  const plain = { [orientKey('c1')]: 'x', other: 'y', removeItem(k) { delete this[k]; } };
  forgetAllOrients({ localStorage: plain });
  assert.equal(orientKey('c1') in plain, false);
  assert.equal(plain.other, 'y');
  forgetAllOrients({});
  forgetAllOrients({ get localStorage() { throw new Error('blocked'); } });
});
