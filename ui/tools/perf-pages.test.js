// Every page perf/measure.js can open (perf/pages.js) is a page of ui/shared/state.js ROUTES at that address: a page that
// moved would otherwise be timed as "not found". Needs no browser.
// Run: node --test ui/tools/perf-pages.test.js
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { pathToFileURL } = require('url');
const { PATHS } = require('./perf/pages');

// the names that are not the page's own
const OTHER = { settings: 'settings-display', system: 'health' };

test('every page to measure opens at its address', async () => {
  const { parseUrl } = await import(pathToFileURL(path.join(__dirname, '..', 'shared', 'state.js')).href);
  for (const [name, address] of Object.entries(PATHS)) {
    assert.equal(parseUrl(new URL(address('c1', 'd1', 'ch1'), 'http://h.example')).page, OTHER[name] || name, name);
  }
});
