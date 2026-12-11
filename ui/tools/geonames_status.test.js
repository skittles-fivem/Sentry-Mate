// How the Maps and addresses page words missing offline place names (ui/packs/instrument/web/pages/geonames-status.js):
// the server downloads them by itself, so the line says downloading, will retry (with the error) or not installed.
// Made-up values; needs no browser. Run: node --test ui/tools/geonames_status.test.js
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { pathToFileURL } = require('url');

const PAGES = path.join(path.dirname(__dirname), 'packs', 'instrument', 'web', 'pages');
const load = () => import(pathToFileURL(path.join(PAGES, 'geonames-status.js')).href);

test('no download state, or idle: not installed', async () => {
  const { offlineMissing } = await load();
  assert.equal(offlineMissing(undefined), 'Offline place names: not installed.');
  assert.equal(offlineMissing({ state: 'idle' }), 'Offline place names: not installed.');
});

test('a download under way says so', async () => {
  const { offlineMissing } = await load();
  assert.equal(offlineMissing({ state: 'running' }), 'Offline place names: downloading…');
});

test('a failed download names the error and when it is tried again', async () => {
  const { offlineMissing } = await load();
  const line = offlineMissing({ state: 'failed', last_error: 'cities1000.zip: the server answered HTTP 503.', next_try_ms: 1_800_000_060_000 }, (ms) => `at ${ms}`);
  assert.equal(line, 'Offline place names: the download failed (cities1000.zip: the server answered HTTP 503); will retry at 1800000060000.');
  assert.equal(offlineMissing({ state: 'failed' }), 'Offline place names: the download failed.');
});
