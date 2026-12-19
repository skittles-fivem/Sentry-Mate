// A long list (ui/shared/vlist.js) loaded again before its first answer is in (the Logbook searched or sorted twice on a
// slow link): the load that was overtaken is no error, the newer one gives the page, and a real failure is still one.
// Run: node --test ui/tools/list-superseded.test.js. No browser: stand-ins for the few element features the list uses.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { pathToFileURL } = require('url');

const MODULE = pathToFileURL(path.join(path.dirname(__dirname), 'shared', 'vlist.js')).href;

// a list whose requests wait in `asked` for the test's answer, and fail as fetch does when they are cancelled
async function make() {
  const { windowList } = await import(MODULE);
  const asked = [], errors = [];
  const list = windowList({
    box: { scrollTop: 0, clientHeight: 400, addEventListener() {}, removeEventListener() {} },
    body: { replaceChildren() {}, insertBefore() {} },
    spacer: () => ({ style: { setProperty() {} } }),
    row: () => ({}), placeholder: () => ({}),
    load: ({ signal }) => new Promise((resolve, reject) => {
      asked.push({ resolve, reject });
      signal.addEventListener('abort', () => reject(new DOMException('signal is aborted without reason', 'AbortError')));
    }),
    onError: (e) => errors.push(e),
  });
  return { list, asked, errors };
}
const EMPTY = { items: [], offset: 0, total: 0, next: null };

test('a load that a newer one overtook gives null, not an error', async () => {
  const { list, asked, errors } = await make();
  const first = list.start(), second = list.start(), jump = list.jump(5), last = list.start();
  asked[3].resolve(EMPTY);
  assert.deepEqual(await Promise.all([first, second, jump]), [null, null, null]);
  assert.equal(await last, EMPTY);
  assert.deepEqual(errors, []);
  list.destroy();
});

test('leaving with a load under way is no error; a load that failed is', async () => {
  const left = await make();
  const p = left.list.start();
  left.list.destroy();
  assert.equal(await p, null);
  const { list, asked } = await make();
  const bad = list.start();
  asked[0].reject(new Error('the server failed'));
  await assert.rejects(bad, /the server failed/);
  list.destroy();
});

test('a chunk cancelled because the page was left is not asked for again at every frame', async () => {
  const { list, asked, errors } = await make();
  const first = list.start();
  asked[0].resolve({ items: Array.from({ length: 50 }, (_, i) => ({ i })), offset: 0, total: 100, next: 'c50' });
  await first;
  list.scrollTo(60);
  while (asked.length < 2) await new Promise((r) => { setTimeout(r, 5); });
  asked[1].reject(new DOMException('signal is aborted without reason', 'AbortError'));
  await new Promise((r) => { setTimeout(r, 200); }); // (a frame is 16 ms here)
  assert.equal(asked.length, 2);
  assert.deepEqual(errors, []);
  list.destroy();
});
