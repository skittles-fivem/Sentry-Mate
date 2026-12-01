// A drive or charge under way that the history has no row of yet (ui/packs/instrument/web/pages/provisional.js):
// the Overview reads no charging curve for a provisional charge of the charges list, and no trail for the Now's
// provisional drive (both answer 404 until the row is written); its trail is read once the history's row comes.
// Run: node --test ui/tools/provisional-rows.test.js. Needs no browser.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { pathToFileURL } = require('url');

const MODULE = pathToFileURL(path.join(path.dirname(__dirname), 'packs', 'instrument', 'web', 'pages', 'provisional.js')).href;

test('a provisional row is left out of the rows read further', async () => {
  const { historyRows } = await import(MODULE);
  const rows = [
    { id: '9', start_ms: 3, end_ms: null, flags: { in_progress: true, provisional: true } },
    { id: '8', start_ms: 2, end_ms: 2.5, flags: { in_progress: false, provisional: false } },
    { id: '7', start_ms: 1, end_ms: 1.5 },
  ];
  assert.deepEqual(historyRows(rows).map((r) => r.id), ['8', '7']);
  assert.deepEqual(historyRows(undefined), []);
});

test('the trail of the drive under way is read only once the history has its row', async () => {
  const { trailDriveId } = await import(MODULE);
  const driving = (drive) => ({ state: 'driving', drive });
  assert.equal(trailDriveId(driving({ drive_id: '42', start_ms: 1, provisional: true })), null);
  assert.equal(trailDriveId(driving({ drive_id: '42', start_ms: 1, provisional: false })), '42');
  assert.equal(trailDriveId(driving(null)), null);
  assert.equal(trailDriveId({ state: 'parked', drive: { drive_id: '42', provisional: false } }), null);
});
