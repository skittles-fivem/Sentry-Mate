// A drive or charge under way that the history has no row of yet (ui/packs/instrument/web/pages/provisional.js):
// the Overview reads no charging curve for a provisional charge of the charges list, and no trail for the Now's
// provisional drive (both answer 404 until the row is written); its trail is read once the history's row comes; the
// Charges page loads again when a car begins or stops charging, not on any change of state of any car.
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

test('the Charges page loads again only when a car begins or stops charging, also after a load of its own', async () => {
  const { turned, seed } = await import(MODULE);
  // a load of the page: the states from the fleet read (a load makes the page again; a `now` event carries the state
  // only when it changed, so a state change of any car would otherwise be a first one seen)
  const seen = new Map();
  seed(seen, 'c1', 'parked');
  seed(seen, 'c2', 'asleep');
  const ev = (car, st) => turned(seen, car, st, 'charging');
  assert.equal(ev('c1', 'charging'), true);
  // the next state changes load nothing unless one is to or from charging
  assert.equal(ev('c2', 'online'), false);
  assert.equal(ev('c2', 'parked'), false);
  assert.equal(ev('c1', 'charging'), false, 'no change');
  assert.equal(ev('c1', 'parked'), true);
  assert.equal(ev('c1', 'asleep'), false);
  // the next load's fleet read: what changed while no page saw the events (the car began charging meanwhile)
  seed(seen, 'c1', 'charging');
  assert.equal(ev('c1', 'parked'), true);
  // a car no state was seen of: its first state loads only when it is charging
  assert.equal(ev('c3', 'driving'), false);
  assert.equal(ev('c4', 'charging'), true);
  assert.equal(ev('c5', undefined), false);
});
