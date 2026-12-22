// The usual time of day charging starts at a place (ui/packs/instrument/web/pages/usual-minute.js, the Overview's
// "usually starts at"), and whose time zone the pages say their days and times are in (`zoneOwner` of
// ui/shared/time.js). Made-up figures; needs no browser.
// Run: node --test ui/tools/usual-minute.test.js
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { pathToFileURL } = require('url');

const UI_DIR = path.dirname(__dirname);
const load = (...p) => import(pathToFileURL(path.join(UI_DIR, ...p)).href);

test('the usual minute goes around midnight', async () => {
  const { usualMinute } = await load('packs', 'instrument', 'web', 'pages', 'usual-minute.js');
  // 23:58, 23:59, 00:01, 00:02 and one before noon: just after midnight, never noon
  assert.equal(usualMinute([1, 2, 700, 1438, 1439]), 1);
  assert.equal(usualMinute([700, 1439, 2, 1438, 1]), 1, 'in any order');
  assert.equal(usualMinute([1380, 1385, 1390]), 1385);
  assert.equal(usualMinute([0, 5, 10]), 5);
  assert.equal(usualMinute([1436, 1438, 3]), 1438);
  assert.equal(usualMinute([600, 600, 600]), 600);
  assert.equal(usualMinute([0, 0, 0]), 0);
  assert.equal(usualMinute([75]), 75);
  assert.equal(usualMinute([]), null);
  const given = [900, 60, 480];
  usualMinute(given);
  assert.deepEqual(given, [900, 60, 480], 'the list given is left as it is');
});

test('whose time zone it is follows the account', async () => {
  const { zoneOwner, setAccountZone } = await load('shared', 'time.js');
  assert.equal(zoneOwner(), 'the car’s time zone');
  assert.equal(zoneOwner({ each: true }), 'each car’s own time zone');
  setAccountZone('Pacific/Auckland');
  assert.equal(zoneOwner(), 'your own time zone');
  assert.equal(zoneOwner({ each: true }), 'your own time zone');
  setAccountZone(null);
  assert.equal(zoneOwner(), 'the car’s time zone');
});
