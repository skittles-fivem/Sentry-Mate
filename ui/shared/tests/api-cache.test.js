// Tests for api.js's kept answers with a fake fetch: kept by URL and accept with their tag, asked again with
// If-None-Match (a 304 hands the kept answer over), no-store answers never kept (but for keep + maxAgeMs), everything forgotten on
// sign-out and on a 401, every kept answer asked again after a change, the size bounds, prefetch() and its
// sharing with reads under way, a pager with a longer first page, a similar answer for a period that ends now, and the stale tracker (kept
// answers at once, the worker's stale answers, changed or not); an answer kept under the account's own time zone is
// never handed over under another.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { createClient, NOW_HEADER, STALE_OK_HEADER, STALE_HEADER } from '../api.js';
import { linkState, watchLinks, prefetchApi, pageParts, SIGNED_IN_KEY } from '../prefetch.js';
import { setAccountZone } from '../time.js';

const tick = () => new Promise((r) => setImmediate(r));
const settle = async () => { for (let i = 0; i < 20; i++) await tick(); };
function deferred() {
  let resolve;
  const promise = new Promise((a) => { resolve = a; });
  return { promise, resolve };
}

// A fake server: answers[path](init, n) -> { status, body, etag, cacheControl, headers }; a request with the
// answer's own tag in If-None-Match gets 304. Every call is kept in calls.
function server(answers) {
  const calls = [];
  const fn = async (url, init) => {
    const u = new URL(url, 'http://x');
    calls.push({ url, path: u.pathname.replace('/api/v1/', ''), init });
    const a = (answers[u.pathname.replace('/api/v1/', '')] || answers['*'])(init, calls.length, u);
    if (init.method === 'GET' && a.etag && init.headers['If-None-Match'] === a.etag) return new Response(null, { status: 304, headers: { ETag: a.etag } });
    const headers = { 'Content-Type': 'application/json', ...(a.headers || {}) };
    if (a.etag) headers.ETag = a.etag;
    if (a.cacheControl) headers['Cache-Control'] = a.cacheControl;
    return new Response(a.body === undefined ? null : JSON.stringify(a.body), { status: a.status || 200, headers });
  };
  fn.calls = calls;
  fn.gets = (path) => calls.filter((c) => c.init.method === 'GET' && (!path || c.path === path));
  return fn;
}

test('an answer is kept with its tag: the next read asks with If-None-Match, and a 304 gives the kept answer', async () => {
  let v = 1;
  const f = server({ 'cars/c1': () => ({ body: { v }, etag: `W/"v${v}"` }) });
  const api = createClient({ fetch: f });
  const a = await api.get('cars/c1');
  assert.deepEqual(a, { v: 1 });
  assert.equal(f.calls[0].init.headers['If-None-Match'], undefined, 'nothing kept yet: no tag');
  assert.equal(f.calls[0].init.cache, 'no-cache');
  const b = await api.get('cars/c1');
  assert.equal(f.calls[1].init.headers['If-None-Match'], 'W/"v1"');
  assert.equal(f.calls[1].init.cache, 'no-store', 'with its own tag the browser cache stays out of it');
  assert.equal(b, a, 'the 304 hands over the kept answer itself');
  v = 2;
  assert.deepEqual(await api.get('cars/c1'), { v: 2 }, 'a changed answer replaces the kept one');
  assert.equal(api.cacheSize().entries, 1);
  // another accept is another answer, and only JSON is kept
  f.calls.length = 0;
  await api.get('cars/c1', null, { accept: 'text' });
  assert.equal(f.calls[0].init.headers['If-None-Match'], undefined);
});

test('no-store answers (secret paths) are never kept, and drop what was kept for the path', async () => {
  let store = true;
  const f = server({
    me: () => ({ body: { name: 'Ada' }, cacheControl: 'no-store' }),
    'settings/mqtt': () => (store ? { body: { a: 1 }, etag: 'W/"m"', cacheControl: 'private, no-cache' } : { body: { a: 1 }, cacheControl: 'no-store' }),
  });
  const api = createClient({ fetch: f });
  await api.get('me');
  await api.get('me');
  assert.equal(f.gets('me')[1].init.headers['If-None-Match'], undefined, 'nothing kept: no tag sent');
  assert.equal(api.cacheSize().entries, 0);
  await api.get('settings/mqtt');
  assert.equal(api.cacheSize().entries, 1);
  store = false;
  await api.get('settings/mqtt'); // the server now marks it no-store: the kept one goes
  assert.equal(api.cacheSize().entries, 0);
  const f2 = server({ me: () => ({ body: { n: 1 }, cacheControl: 'no-store' }) });
  const api2 = createClient({ fetch: f2 });
  await api2.prefetch('me');
  assert.equal(api2.cacheSize().entries, 0, 'a prefetch of a no-store path keeps nothing either');
  await api2.get('me');
  assert.equal(f2.gets('me').length, 2);
});

test('a no-store answer asked for with keep is reused by maxAgeMs only (the session’s /me), and never sent with a tag', async () => {
  const f = server({ me: () => ({ body: { name: 'Ada' }, cacheControl: 'no-store' }) });
  const api = createClient({ fetch: f });
  const a = await api.get('me', null, { keep: true });
  assert.equal(await api.get('me', null, { maxAgeMs: 60000 }), a, 'the kept one: no second request');
  assert.equal(f.gets('me').length, 1);
  await api.get('me');
  assert.equal(f.gets('me').length, 2, 'a plain read asks again');
  assert.equal(f.gets('me')[1].init.headers['If-None-Match'], undefined);
  await api.prefetch('me');
  assert.equal(f.gets('me').length, 3, 'no warm answer from a no-store one');
});

test('a change that succeeds makes every kept answer be asked again; maxAgeMs and prefetch do not reuse them', async () => {
  let local = 1000;
  const f = server({ '*': (init, n) => ({ body: { n }, etag: 'W/"same"' }) });
  const api = createClient({ fetch: f, localNow: () => local });
  await api.get('cars', null, { maxAgeMs: 60000 });
  assert.equal(f.gets().length, 1);
  await api.get('cars', null, { maxAgeMs: 60000 });
  assert.equal(f.gets().length, 1, 'young and kept for maxAgeMs: no request');
  await api.patch('cars/c1', { name: 'Comet' });
  await api.get('cars', null, { maxAgeMs: 60000 });
  assert.equal(f.gets().length, 2, 'after the change it is asked again');
  assert.equal(f.gets()[1].init.headers['If-None-Match'], 'W/"same"', 'still with its tag: an unchanged answer is a 304');
  await api.get('cars', null, { maxAgeMs: 60000 });
  assert.equal(f.gets().length, 2, 'the 304 made it fresh again');
});

test('a change that says which one path it alters (only) leaves every other kept answer and read under way good', async () => {
  let gate = null;
  const f = server({
    'me/preferences': (init, n) => ({ body: { n }, etag: `W/"p${n}"` }),
    '*': (init, n) => ({ body: { n }, etag: 'W/"same"' }),
  });
  const slow = async (url, init) => { const r = await f(url, init); if (gate && init.method === 'GET') await gate.promise; return r; };
  slow.gets = f.gets;
  const api = createClient({ fetch: slow, localNow: () => 1000 });
  const save = () => api.patch('me/preferences', { last_car: 'c2' }, { only: 'me/preferences' });
  const capacity = await api.prefetch('cars/c1/battery/capacity', { x: 'time' });
  await api.get('me/preferences', null, { maxAgeMs: 60000 });
  await save();
  assert.equal(await api.get('cars/c1/battery/capacity', { x: 'time' }), capacity, 'still warm: taken at once');
  assert.equal(f.gets('cars/c1/battery/capacity').length, 1);
  await api.get('me/preferences', null, { maxAgeMs: 60000 });
  assert.equal(f.gets('me/preferences').length, 2, 'the changed one is asked again');

  // the same for reads under way: another path's is joined and kept warm, the changed one's is neither
  gate = deferred();
  const level = api.prefetch('cars/c1/battery-level');
  const prefs = api.get('me/preferences');
  await settle();
  await save();
  const joined = api.get('cars/c1/battery-level');
  const after = api.get('me/preferences', null, { maxAgeMs: 60000 });
  await settle();
  assert.equal(f.gets('cars/c1/battery-level').length, 1, 'joined');
  assert.equal(f.gets('me/preferences').length, 4, 'not answered by the read from before the change');
  gate.resolve();
  gate = null;
  assert.equal(await joined, await level);
  await Promise.all([prefs, after]);
  await api.get('cars/c1/battery-level');
  assert.equal(f.gets('cars/c1/battery-level').length, 1, 'kept warm');
  assert.deepEqual(await api.get('me/preferences', null, { maxAgeMs: 60000 }), await after, 'the newer answer is the one kept');
  assert.equal(f.gets('me/preferences').length, 4);

  // a change that says nothing of the kind outdates everything
  await api.patch('me/preferences', { theme: 'dark' });
  await api.get('cars/c1/battery-level');
  assert.equal(f.gets('cars/c1/battery-level').length, 2);
});

test('signing out (DELETE session) and a 401 forget every kept answer', async () => {
  let signedIn = true;
  const f = server({
    session: () => ({ status: 204 }),
    '*': () => (signedIn ? { body: { ok: 1 }, etag: 'W/"a"' } : { status: 401, body: { error: { code: 'signed_out' } } }),
  });
  const api = createClient({ fetch: f });
  await api.get('cars');
  await api.get('fleet/summary');
  assert.equal(api.cacheSize().entries, 2);
  await api.del('session');
  assert.equal(api.cacheSize().entries, 0, 'signed out: nothing kept');
  await api.get('cars');
  assert.equal(f.gets('cars')[1].init.headers['If-None-Match'], undefined);
  assert.equal(api.cacheSize().entries, 1);
  signedIn = false;
  await assert.rejects(api.get('fleet/summary'), (e) => e.status === 401);
  assert.equal(api.cacheSize().entries, 0, 'a 401 forgets everything');
  // clearApiCache() does the same by hand
  signedIn = true;
  await api.get('cars');
  api.clearApiCache();
  assert.equal(api.cacheSize().entries, 0);
});

test('the kept answers are bounded by count and size; the least recently used go first', async () => {
  const f = server({ '*': (init, n, u) => ({ body: { p: u.pathname, pad: 'x'.repeat(u.pathname.endsWith('big') ? 900 : 10) }, etag: `W/"${u.pathname}"` }) });
  const api = createClient({ fetch: f, cacheEntries: 3, cacheBytes: 1000 });
  await api.get('a'); await api.get('b'); await api.get('c');
  await api.get('a'); // a used last: b is the oldest now
  await api.get('d');
  assert.equal(api.cacheSize().entries, 3);
  f.calls.length = 0;
  await api.get('b');
  assert.equal(f.calls[0].init.headers['If-None-Match'], undefined, 'b was dropped');
  await api.get('big');
  assert.ok(api.cacheSize().bytes <= 1000, 'the size bound holds');
  f.calls.length = 0;
  await api.get('a');
  assert.equal(f.calls[0].init.headers['If-None-Match'], undefined, 'older ones made room for the big one');
});

test('prefetch warms the answer the page then takes at once, shares a read under way, and asks at a low priority', async () => {
  const gate = deferred();
  const f = server({ '*': (init, n) => ({ body: { n }, etag: 'W/"x"' }) });
  const slow = async (url, init) => { await gate.promise; return f(url, init); };
  slow.calls = f.calls;
  const api = createClient({ fetch: slow });
  const p1 = api.prefetch('cars/c1/drives', { limit: 25, from_ms: 5 });
  const p2 = api.prefetch('cars/c1/drives', { from_ms: 5, limit: 25 });
  const page = api.get('cars/c1/drives', { from_ms: 5, limit: 25 });
  await tick();
  gate.resolve();
  const [a, b, c] = await Promise.all([p1, p2, page]);
  assert.equal(f.gets().length, 1, 'two prefetches and the page read: one request');
  assert.equal(f.calls[0].init.priority, 'low');
  assert.deepEqual([a, b, c].map((x) => x.n), [1, 1, 1]);
  // the page that follows takes the warm answer without asking
  const again = await api.get('cars/c1/drives', { from_ms: 5, limit: 25 });
  assert.equal(again, c);
  assert.equal(f.gets().length, 1);
  // a failed prefetch resolves to null, never throws
  const g = server({ '*': () => ({ status: 500, body: { error: {} } }) });
  assert.equal(await createClient({ fetch: g }).prefetch('x'), null);
});

test('a prefetched answer is taken for 10 s; a change or a rows event ends that', async () => {
  let local = 1_000_000;
  const f = server({ '*': (init, n) => ({ body: { n }, etag: 'W/"x"' }) });
  const api = createClient({ fetch: f, localNow: () => local });
  await api.prefetch('cars/c1/now');
  await api.get('cars/c1/now');
  assert.equal(f.gets().length, 1);
  local += 11000;
  await api.get('cars/c1/now');
  assert.equal(f.gets().length, 2, 'too old: asked again (with its tag)');
  await api.prefetch('cars/c1/now');
  await api.post('cars/c1/wake', {});
  await api.get('cars/c1/now');
  assert.equal(f.gets().length, 4, 'a change ends it');
});

test('a period that ends now: a kept answer of the same read stands in (warm, or stale), and lends its tag', async () => {
  let local = 5_000_000;
  const f = server({ '*': (init, n, u) => ({ body: { to: u.searchParams.get('to_ms') }, etag: 'W/"rows"' }) });
  const api = createClient({ fetch: f, localNow: () => local });
  const a = await api.prefetch('cars/c1/drives', { from_ms: 1000, to_ms: local, limit: 25 });
  local += 1500; // the click, a moment later: the period now ends 1.5 s later
  const b = await api.get('cars/c1/drives', { from_ms: 1000, to_ms: local, limit: 25 });
  assert.equal(b, a, 'the warm answer of the moment before is taken');
  assert.equal(f.gets().length, 1);
  // not warm any more: asked for, with the similar answer's tag; the same rows give a 304
  local += 20000;
  const c = await api.get('cars/c1/drives', { from_ms: 1000, to_ms: local, limit: 25 });
  assert.equal(f.gets().length, 2);
  assert.equal(f.gets()[1].init.headers['If-None-Match'], 'W/"rows"');
  assert.equal(c, a, 'a 304: the same rows');
  // another start, or another filter, is another read
  f.calls.length = 0;
  await api.get('cars/c1/drives', { from_ms: 2000, to_ms: local, limit: 25 });
  await api.get('cars/c1/drives', { from_ms: 1000, to_ms: local, limit: 50 });
  assert.deepEqual(f.calls.map((x) => x.init.headers['If-None-Match']), [undefined, undefined]);
  // a period that ended long ago is never stood in for
  f.calls.length = 0;
  await api.get('cars/c1/drives', { from_ms: 1000, to_ms: local - 3_600_000, limit: 25 });
  assert.equal(f.calls[0].init.headers['If-None-Match'], undefined);
});

test('the stale tracker: a kept answer at once, then the fresh one; unchanged, changed, or failed', async () => {
  let v = 1, fail = false;
  const gate = { d: deferred() };
  const f = server({ '*': () => (fail ? { status: 500, body: { error: {} } } : { body: { v }, etag: `W/"${v}"` }) });
  const slow = async (url, init) => { await gate.d.promise; return f(url, init); };
  let local = 1_000_000;
  const api = createClient({ fetch: slow, localNow: () => local });
  gate.d.resolve();
  await api.get('cars/c1/now'); // kept now
  const seen = [];
  const t = () => api.staleTracker({ onStale: () => seen.push('stale'), onFresh: (r) => seen.push(r) });

  // unchanged: the kept answer at once, the check answers 304
  gate.d = deferred();
  let tr = t();
  const a = await api.get('cars/c1/now', null, { stale: tr });
  assert.deepEqual(a, { v: 1 });
  assert.deepEqual(seen, ['stale'], 'stale until checked');
  assert.equal(tr.stale, true);
  gate.d.resolve();
  await settle();
  assert.deepEqual(seen.pop(), { changed: false, failed: false });

  // changed: the fresh answer is kept warm, so the page built again takes it at once
  local += 11000; // (a checked answer is taken at once for 10 s)
  seen.length = 0;
  v = 2;
  gate.d = deferred();
  tr = t();
  assert.deepEqual(await api.get('cars/c1/now', null, { stale: tr }), { v: 1 });
  gate.d.resolve();
  await settle();
  assert.deepEqual(seen.pop(), { changed: true, failed: false });
  const n = f.calls.length;
  assert.deepEqual(await api.get('cars/c1/now'), { v: 2 });
  assert.equal(f.calls.length, n, 'no new request: the checked answer is warm');

  // closed (the page is drawn): no more stale answers; stopped (left): no more news
  tr = t();
  tr.close();
  await api.get('cars/c1/other', null, { stale: tr });
  assert.equal(tr.stale, false);
  fail = true;
  api.invalidate();
  await api.get('cars/c1/now').catch(() => {});
  fail = false;
  await api.get('cars/c1/now');
  fail = true;
  local += 11000;
  gate.d = deferred();
  tr = t();
  await api.get('cars/c1/now', null, { stale: tr });
  gate.d.resolve();
  await settle();
  assert.deepEqual(seen.pop(), { changed: false, failed: true }, 'a check that failed says so');
});

test('the first page after a reload: the network first; the service worker\u2019s kept answer when that is slow', async () => {
  let v = 1;
  const calls = [];
  let gate = deferred();
  const fetch = async (url, init) => {
    calls.push(init);
    if (init.headers[STALE_OK_HEADER] === '1') {
      // the worker has an answer from before the reload: v0
      return new Response(JSON.stringify({ v: 0 }), { status: 200, headers: { 'Content-Type': 'application/json', ETag: 'W/"0"', [STALE_HEADER]: '42000' } });
    }
    await gate.promise;
    return new Response(JSON.stringify({ v }), { status: 200, headers: { 'Content-Type': 'application/json', ETag: `W/"${v}"` } });
  };
  const api = createClient({ fetch });
  const seen = [];
  const tr = api.staleTracker({ worker: true, onStale: () => seen.push('stale'), onFresh: (r) => seen.push(r) });
  assert.deepEqual(await api.get('cars/c1/now', null, { stale: tr }), { v: 0 }, 'a slow network: the worker\u2019s answer draws');
  assert.equal(calls[0].headers[STALE_OK_HEADER], undefined, 'the network is asked first');
  assert.equal(calls[1].headers[STALE_OK_HEADER], '1', 'then the worker');
  assert.deepEqual(seen, ['stale']);
  gate.resolve();
  await settle();
  assert.deepEqual(seen.pop(), { changed: true, failed: false });
  assert.deepEqual(await api.get('cars/c1/now'), { v: 1 }, 'the fresh answer is kept');

  // a fast network: the fresh answer within the grace, the worker never asked, nothing marked
  calls.length = 0;
  seen.length = 0;
  const tr2 = api.staleTracker({ worker: true, onStale: () => seen.push('stale'), onFresh: (r) => seen.push(r) });
  assert.deepEqual(await api.get('cars/c1/other', null, { stale: tr2 }), { v: 1 });
  assert.equal(calls.length, 1);
  assert.deepEqual(seen, []);

  // no worker (the dev server): no stale header in the answer, so it is a fresh answer and nothing follows
  const plain = [];
  const slow2 = deferred();
  const api2 = createClient({ fetch: async (url, init) => { plain.push(init); if (!init.headers[STALE_OK_HEADER]) await slow2.promise; return new Response('{"v":5}', { status: 200, headers: { 'Content-Type': 'application/json' } }); } });
  const seen2 = [];
  const tr3 = api2.staleTracker({ worker: true, onStale: () => seen2.push('stale'), onFresh: (r) => seen2.push(r) });
  assert.deepEqual(await api2.get('cars/c1/now', null, { stale: tr3 }), { v: 5 });
  slow2.resolve();
  await settle();
  assert.deepEqual(seen2, [], 'never marked stale');

  // the worker's stale answer equal to the fresh one (same tag): no change, just unmarked
  const slow3 = deferred();
  const api3 = createClient({ fetch: async (url, init) => {
    if (init.headers[STALE_OK_HEADER]) return new Response('{"v":7}', { status: 200, headers: { 'Content-Type': 'application/json', ETag: 'W/"7"', [STALE_HEADER]: '10' } });
    await slow3.promise;
    return new Response('{"v":7}', { status: 200, headers: { 'Content-Type': 'application/json', ETag: 'W/"7"' } });
  } });
  const seen3 = [];
  const tr4 = api3.staleTracker({ worker: true, onStale: () => seen3.push('stale'), onFresh: (r) => seen3.push(r) });
  await api3.get('x', null, { stale: tr4 });
  slow3.resolve();
  await settle();
  assert.deepEqual(seen3, ['stale', { changed: false, failed: false }]);
});

test('a slow network is waited for once per page: the reads after the first take what is kept at once', async () => {
  let gate = deferred(), quick = false;
  const f = server({ '*': (init, n, u) => ({ body: { p: u.pathname }, etag: `W/"${u.pathname}"` }) });
  let local = 1_000_000;
  const fetch = async (url, init) => { if (!(quick && url.endsWith('/a'))) await gate.promise; return f(url, init); };
  const api = createClient({ fetch, localNow: () => local });
  gate.resolve();
  for (const p of ['a', 'b', 'c', 'd']) await api.get(p);
  local += 60000;
  gate = deferred();
  const took = async (tr, p) => { const t = performance.now(); await api.get(p, null, { stale: tr }); return performance.now() - t; };
  let tr = api.staleTracker();
  assert.ok(await took(tr, 'a') >= 90, 'the first waits for the fresh answer');
  const rest = await took(tr, 'b') + await took(tr, 'c') + await took(tr, 'd');
  assert.ok(rest < 90, `the others do not: ${rest} ms`);
  gate.resolve();
  await settle();
  // a network that answered one of the page's reads in time is fast: a slow answer after it is waited for as before
  local += 60000;
  quick = true;
  gate = deferred();
  tr = api.staleTracker();
  await took(tr, 'a');
  assert.ok(await took(tr, 'b') >= 90);
  assert.ok(await took(tr, 'c') >= 90);
  gate.resolve();
  await settle();
});

test('the reads boot.js sent say whether the first page waits for a fresh answer at all', async () => {
  const fetch = async (url, init) => {
    if (init.headers[STALE_OK_HEADER] === '1') return new Response('{"v":0}', { status: 200, headers: { 'Content-Type': 'application/json', [STALE_HEADER]: '42000' } });
    return new Promise(() => {}); // the network, not in yet
  };
  const waited = async (early, { at = 1_000_300, worker = true } = {}) => {
    const api = createClient({ fetch, localNow: () => at, early, timeoutMs: 0 });
    const tr = api.staleTracker({ worker: true });
    if (!worker) assert.equal(api.staleTracker({ worker: false }).slow, false, 'a page after the first finds out itself');
    const t = performance.now();
    assert.deepEqual(await api.get('cars/c1/now', null, { stale: tr }), { v: 0 });
    return performance.now() - t >= 90;
  };
  const read = (got) => ({ at: 1_000_000, got, res: new Promise(() => {}), stop: new AbortController() });
  assert.equal(await waited({ '/api/v1/me': read(1_000_160), '/api/v1/setup': read(0) }, { worker: false }), false, 'none came in within 100 ms: the kept answer at once');
  assert.equal(await waited({ '/api/v1/me': read(1_000_040), '/api/v1/setup': read(1_000_160) }), true, 'one did: a fast network');
  assert.equal(await waited({}), true, 'nothing sent: nothing known');
  assert.equal(await waited({ '/api/v1/me': read(1_000_160) }, { at: 1_020_000 }), true, 'too long ago');
});

test('the chunks a page needs, as the server names them', () => {
  const parts = pageParts('ABC D-1 E_2;car 0 2;settings-cars 1;odd 7 x');
  assert.deepEqual(parts.get('car'), ['core/c-ABC.js', 'core/c-E_2.js']);
  assert.deepEqual(parts.get('settings-cars'), ['core/c-D-1.js']);
  assert.deepEqual(parts.get('odd'), [], 'a place that is not there');
  assert.equal(pageParts('').size, 0);
  assert.equal(pageParts(undefined).size, 0, 'no meta: the sources');
  assert.equal(pageParts('../x;car 0').get('car').length, 0, 'only a plain word names a chunk');
});

test('a kept answer that differs from the fresh one only in when its period ends is no change', async () => {
  const T = 1_800_000_000_000;
  let local = T, body = null, gate = deferred();
  gate.resolve();
  const f = server({ '*': (init, n, u) => ({ body: body(+u.searchParams.get('from_ms'), +u.searchParams.get('to_ms')), etag: `W/"${n}"` }) });
  const api = createClient({ fetch: async (url, init) => { await gate.promise; return f(url, init); }, localNow: () => local });
  api.clock.set(T);
  // keeps the read of the last hour, then asks again `later` ms later with `change` made: is it a change?
  const changed = async (first, change, later, opts = {}) => {
    api.clearApiCache();
    body = first;
    const read = (o) => api.get('cars/c1/activity', { from_ms: local - 3600e3, to_ms: local }, { ...opts, ...o });
    await read();
    local += later;
    body = change;
    gate = deferred();
    let news = null;
    await read({ stale: api.staleTracker({ onFresh: (r) => { news = r; } }) });
    gate.resolve();
    await settle();
    assert.equal(news.failed, false);
    return news.changed;
  };
  const activity = (from_ms, to_ms) => ({ from_ms, to_ms, items: [{ kind: 'asleep', start_ms: from_ms, end_ms: to_ms }] });
  assert.equal(await changed(activity, activity, 20000), false, 'the same segment, ending now');
  assert.equal(await changed(activity, activity, 90000), true, 'more than a minute shows');
  assert.equal(await changed(activity, (a, b) => ({ ...activity(a, b), items: [{ kind: 'driving', start_ms: a, end_ms: b }] }), 20000), true);
  // rows cut by the period, in an answer that does not name it
  const rows = (from, to) => ({ items: [{ period_end_ms: to, drives: 3 }] });
  assert.equal(await changed(rows, rows, 20000), false);
  assert.equal(await changed(rows, (a, b) => ({ items: [{ period_end_ms: b, drives: 4 }] }), 20000), true);
  assert.equal(await changed(rows, (a, b) => ({ items: [...rows(a, b).items, { period_end_ms: b, drives: 0 }] }), 20000), true);
  // a field the page does not take from the answer
  const car = (soc, name = 'Comet') => () => ({ name, now: { soc } });
  assert.equal(await changed(car(50), car(51), 20000), true);
  assert.equal(await changed(car(50), car(51), 20000, { except: ['now'] }), false);
  assert.equal(await changed(car(50), car(51, 'Maple'), 20000, { except: ['now'] }), true);
});

test('the reads boot.js sent ahead: each is taken once, never by a read asked for now, after a change or a sign-out', async () => {
  let local = 1_000_000;
  const f = server({ '*': () => ({ body: { from: 'client' } }) });
  const made = (early = {}) => ({ api: createClient({ fetch: f, localNow: () => local, early }), early });
  const sent = (path) => ({ [`/api/v1/${path}`]: { at: local, res: Promise.resolve(new Response('{"from":"boot"}', { headers: { 'Content-Type': 'application/json' } })), stop: new AbortController() } });
  let { api } = made(sent('me'));
  assert.deepEqual(await api.get('me'), { from: 'boot' });
  assert.equal(f.calls.length, 0, 'no request of its own');
  assert.deepEqual(await api.get('me'), { from: 'client' }, 'once');
  ({ api } = made(sent('me')));
  assert.deepEqual(await api.get('me', null, { fresh: true }), { from: 'client' });
  ({ api } = made(sent('me')));
  await api.patch('me/preferences', {});
  assert.deepEqual(await api.get('me'), { from: 'client' }, 'a change may have changed it');
  ({ api } = made(sent('me')));
  api.clearApiCache();
  assert.deepEqual(await api.get('me'), { from: 'client' });
  ({ api } = made(sent('me')));
  local += 11000;
  assert.deepEqual(await api.get('me'), { from: 'client' }, 'too old');
  // one that failed is a failed read
  const lost = Promise.reject(new TypeError('offline'));
  lost.catch(() => {});
  ({ api } = made({ '/api/v1/me': { at: local, res: lost, stop: new AbortController() } }));
  await assert.rejects(api.get('me'), (e) => e.status === 0 && e.code === 'network');
  // a caller that leaves cancels it
  const stop = new AbortController(), leave = new AbortController();
  const held = new Promise((resolve, reject) => { stop.signal.addEventListener('abort', () => reject(stop.signal.reason)); });
  ({ api } = made({ '/api/v1/me': { at: local, res: held, stop } }));
  const read = api.get('me', null, { signal: leave.signal });
  leave.abort();
  await assert.rejects(read, (e) => e.name === 'AbortError');
  await settle();
  assert.equal(stop.signal.aborted, true);
});

test('an answer boot.js got before the modules were in tells the server\'s time as of when it came in', async () => {
  const answer = new Response('{}', { headers: { 'Content-Type': 'application/json', [NOW_HEADER]: '5000100' } });
  const early = { '/api/v1/me': { at: 1_000_000, got: 1_000_200, res: Promise.resolve(answer), stop: new AbortController() } };
  const api = createClient({ fetch: server({ '*': () => ({ body: {} }) }), localNow: () => 1_003_000, early });
  await api.get('me');
  assert.ok(Math.abs(api.clock.offset - 4_000_000) <= 1, `${api.clock.offset}`); // (not half of the 3 s it lay there)
});

test('the reads of a page being opened are asked for at the usual priority and stop when it is left', async () => {
  const asked = [];
  const fetch = (url, init) => new Promise((resolve, reject) => {
    asked.push(init);
    init.signal.addEventListener('abort', () => reject(init.signal.reason));
  });
  const api = createClient({ fetch, localNow: () => 1_000_000 });
  const scope = api.scope();
  const ahead = prefetchApi(api, { signal: scope.signal, priority: 'auto' });
  const reads = [ahead.get('cars/c1/drive-stats'), ahead.page('places', {}, { limit: 200 }), ahead.pager('cars/c1/drives', {}, { limit: 25 }).more()];
  const own = scope.get('cars/c1/drive-stats').catch((e) => e.name);
  await tick();
  assert.deepEqual(asked.map((i) => i.priority), ['auto', 'auto', 'auto'], 'the page\'s own read joins');
  scope.abort();
  assert.deepEqual(await Promise.all(reads), [null, null, null]);
  assert.equal(await own, 'AbortError');
  assert.ok(asked.every((i) => i.signal.aborted));
});

test('a pager whose first page is longer than the others, read ahead under the same address', async () => {
  const f = server({ 'cars/c1/drives': (init, n, u) => {
    const at = Number(u.searchParams.get('after') || 0), limit = Number(u.searchParams.get('limit'));
    return { body: { items: Array.from({ length: limit }, (_, i) => at + i), next: String(at + limit) } };
  } });
  const api = createClient({ fetch: f });
  const limits = () => f.calls.splice(0).map((c) => new URL(c.url, 'http://x').searchParams.get('limit'));
  const ahead = prefetchApi(api).pager('cars/c1/drives', {}, { limit: 25, first: 75 }).more();
  const p = api.pager('cars/c1/drives', {}, { limit: 25, first: 75 });
  assert.equal((await p.more()).length, 75);
  await ahead;
  assert.deepEqual(limits(), ['75'], 'one read for both');
  await p.more();
  await p.more();
  assert.equal(p.items.length, 125);
  assert.deepEqual(limits(), ['25', '25']);
  api.invalidate(); // (an answer read ahead is taken at once for a while)
  p.reset();
  await p.more();
  assert.deepEqual(limits(), ['75'], 'from the start again: the first page is the long one');
  await api.pager('cars/c1/drives', {}, { limit: 25 }).more();
  assert.deepEqual(limits(), ['25'], 'without it every page is as long');
});

test('Instrument\'s boot.js sends the session\'s and the car\'s reads only for a browser that was signed in', () => {
  const src = readFileSync(new URL('../../packs/instrument/web/boot.js', import.meta.url), 'utf8');
  const run = (pathname, signedIn, { told = null, type = 'navigate', worker = false } = {}) => {
    const asked = [], noted = [];
    const performance = { getEntriesByType: (t) => (t === 'navigation' ? [{ type, serverTiming: told ? [{ name: told }] : [] }] : []) };
    const root = { style: { setProperty() {}, getPropertyValue: () => '' }, setAttribute() {}, removeAttribute() {}, getAttribute: () => null, clientWidth: 0 };
    const window = { addEventListener() {}, dispatchEvent() {}, innerWidth: 390, innerHeight: 844, matchMedia: () => ({ matches: false }), AbortController, fetch: () => {}, performance };
    vm.runInNewContext(src, {
      window, AbortController, CustomEvent: class {}, document: { documentElement: root }, navigator: { userAgent: '', serviceWorker: { controller: worker ? {} : null } }, screen: { width: 390, height: 844 }, location: { pathname },
      localStorage: { getItem: (k) => (k === SIGNED_IN_KEY && signedIn ? '1' : null), setItem: (k, v) => noted.push([k, v]) },
      fetch: async (u, o) => { asked.push(u); assert.equal(o.headers.Accept, 'application/json'); return null; },
    });
    assert.deepEqual(Object.keys(window.smEarly || {}).sort(), [...asked].sort());
    assert.deepEqual(noted, !signedIn && asked.length ? [[SIGNED_IN_KEY, '1']] : []);
    return asked.map((u) => u.replace('/api/v1/', ''));
  };
  // the note is gone but the server says the page's request had a session; never from a worker's kept page, whose
  // headers are of another day, nor from the browser's own copy on Back
  assert.deepEqual(run('/settings/display', false, { told: 'signed-in' }), ['setup', 'me', 'me/preferences', 'notices']);
  assert.deepEqual(run('/settings/display', false, { told: 'other' }), []);
  assert.deepEqual(run('/settings/display', false, { told: 'signed-in', worker: true }), []);
  assert.deepEqual(run('/settings/display', false, { told: 'signed-in', type: 'back_forward' }), []);
  assert.deepEqual(run('/cars/c1/drives', false), []);
  assert.deepEqual(run('/settings/display', true), ['setup', 'me', 'me/preferences', 'notices']);
  assert.deepEqual(run('/cars/c1/drives', true), ['setup', 'me', 'me/preferences', 'notices', 'cars/c1', 'maps/config']);
  // All cars: its counts and the cars that need a look, not the list (its order goes by the preferences)
  assert.deepEqual(run('/', true), ['setup', 'me', 'me/preferences', 'notices', 'fleet/summary', 'fleet/attention?limit=8']);
  assert.deepEqual(run('/', false), []);
});

test('prefetchApi makes the same requests as the page calls it stands for', async () => {
  const f = server({ '*': () => ({ body: { items: [{ id: 1 }], next: null }, etag: 'W/"l"' }) });
  const api = createClient({ fetch: f });
  const p = prefetchApi(api);
  await p.page('cars', { sort: 'name' }, { limit: 200 });
  await p.list('places', { car: 'c1' }, { limit: 200 }).all();
  await p.pager('cars/c1/drives', { from_ms: 1, sort: 'start', dir: 'desc' }, { limit: 25 }).more();
  const warm = f.gets().length;
  await api.page('cars', { sort: 'name' }, { limit: 200 });
  await api.list('places', { car: 'c1' }, { limit: 200 }).all();
  const pg = api.pager('cars/c1/drives', { from_ms: 1, sort: 'start', dir: 'desc' }, { limit: 25 });
  await pg.more();
  assert.equal(f.gets().length, warm, 'every page read was warm: no new request');
});

test('linkState: only links the router follows', () => {
  const loc = { href: 'https://h/cars/c1', origin: 'https://h', pathname: '/cars/c1', search: '' };
  const a = (href, attrs = {}) => ({ href: new URL(href, loc.href).href, target: attrs.target || '', rel: attrs.rel || '', hasAttribute: (k) => k in attrs });
  assert.equal(linkState(a('/cars/c1/drives?preset=7d'), loc).page, 'drives');
  assert.deepEqual(linkState(a('/cars/c1/drives?preset=7d'), loc).period, { preset: '7d' });
  assert.equal(linkState(a('/cars/c1'), loc), null, 'the page shown now');
  assert.equal(linkState(a('https://other/cars/c1/drives'), loc), null);
  assert.equal(linkState(a('/api/v1/cars'), loc), null);
  assert.equal(linkState(a('/cars/c1/drives', { target: '_blank' }), loc), null);
  assert.equal(linkState(a('/cars/c1/drives', { download: '' }), loc), null);
  assert.equal(linkState(a('/no/such/page/here'), loc), null);
  // a row or a button that names its address
  assert.equal(linkState({ dataset: { href: '/cars/c1/drives/d1' } }, loc).drive, 'd1');
  assert.equal(linkState({ dataset: { href: '/cars/c1' } }, loc), null);
  assert.equal(linkState({ dataset: {} }, loc), null);
});

// runs body with these globals in place of what is there
async function withGlobals(values, body) {
  const was = Object.keys(values).map((k) => [k, Object.getOwnPropertyDescriptor(globalThis, k)]);
  for (const [k, value] of Object.entries(values)) Object.defineProperty(globalThis, k, { value, configurable: true, writable: true });
  try { await body(); } finally {
    for (const [k, d] of was) { if (d) Object.defineProperty(globalThis, k, d); else delete globalThis[k]; }
  }
}

test('linkState: the tab\'s period goes to the pages that share it, not to the Overview, which has its own', async () => {
  const loc = { href: 'https://h/', origin: 'https://h', pathname: '/', search: '' };
  await withGlobals({ sessionStorage: { getItem: () => '{"preset":"30d"}', setItem() {}, removeItem() {} } }, () => {
    const to = (href) => linkState({ dataset: { href } }, loc).period;
    assert.deepEqual(to('/cars/c1/drives'), { preset: '30d' });
    assert.equal(to('/cars/c1'), null);
    assert.deepEqual(to('/cars/c1?preset=7d'), { preset: '7d' });
  });
});

test('watchLinks: a press on a row warms its page once: the mouse at once, a finger that stays; not a scroll, a link in the row, or with data saved', async () => {
  const on = new Map();
  const root = { addEventListener: (t, f) => on.set(t, f), removeEventListener: (t, f) => { if (on.get(t) === f) on.delete(t); } };
  const wait = (ms) => new Promise((r) => setTimeout(r, ms));
  const row = (href) => { const el = { dataset: { href } }; el.closest = () => el; return el; };
  const link = { href: 'https://h/places', dataset: {}, closest: () => link }; // (inside a row: the nearest of what may be pressed)
  const warmed = [];
  const send = (type, target, more = {}) => on.get(type)({ target, isPrimary: true, button: 0, pointerType: 'touch', clientX: 10, clientY: 10, ...more });
  const navigator = { connection: { saveData: false } };
  await withGlobals({ navigator, location: { href: 'https://h/cars/c1/drives', origin: 'https://h', pathname: '/cars/c1/drives', search: '' } }, async () => {
    const stop = watchLinks((s) => { warmed.push(s.drive); }, { root, pressMs: 30 });
    const mouse = { pointerType: 'mouse' };
    send('pointerdown', row('/cars/c1/drives/m'), mouse);
    assert.deepEqual(warmed, ['m'], 'the mouse: at once');
    send('pointerdown', row('/cars/c1/drives/m'), mouse);
    send('pointerdown', row('/cars/c1/drives/right'), { ...mouse, button: 2 });
    send('pointerdown', link, mouse);
    send('pointerdown', row(undefined), mouse);
    assert.deepEqual(warmed, ['m'], 'the same address again, another button, a link, a row that opens nothing');

    send('pointerdown', row('/cars/c1/drives/t'));
    send('pointermove', null, { clientY: 15 });
    assert.deepEqual(warmed, ['m'], 'a finger may be about to scroll');
    await wait(80);
    assert.deepEqual(warmed, ['m', 't'], 'one that stays in place');

    for (const [type, more] of [['pointermove', { clientY: 19 }], ['pointercancel', {}], ['pointerup', {}], ['pointerdown', { isPrimary: false }]]) {
      send('pointerdown', row(`/cars/c1/drives/${type}`));
      send(type, row(`/cars/c1/drives/${type}`), more);
    }
    await wait(80);
    assert.deepEqual(warmed, ['m', 't'], 'a scroll, a tap that is over, a second finger');

    navigator.connection.saveData = true;
    send('pointerdown', row('/cars/c1/drives/saved'), mouse);
    navigator.connection.saveData = false;
    send('pointerdown', row('/cars/c1/drives/late'));
    stop();
    await wait(80);
    assert.deepEqual(warmed, ['m', 't']);
    assert.equal(on.size, 0, 'nothing is listened to any more');
  });
});

test('an answer kept under one account time zone is never handed over under another, not even for a moment', async () => {
  const f = server({ '*': (init, n, u) => ({ body: { zone: u.searchParams.get('z'), n }, etag: `W/"${n}"` }) });
  const api = createClient({ fetch: f });
  try {
    setAccountZone('Pacific/Auckland');
    const nz = await api.get('cars/c1/statistics', { period: 'day' });
    // another zone: nothing kept for it, so no tag, and no kept answer at once for a stale-ok read
    setAccountZone('America/Los_Angeles');
    const seen = [];
    const tr = api.staleTracker({ onStale: () => seen.push('stale'), onFresh: (r) => seen.push(r) });
    const la = await api.get('cars/c1/statistics', { period: 'day' }, { stale: tr });
    assert.notEqual(la, nz);
    assert.equal(f.gets().at(-1).init.headers['If-None-Match'], undefined, 'not asked with the other zone\'s tag');
    assert.ok(!seen.includes('stale'), 'the other zone\'s answer is never shown');
    // back to Auckland: its own kept answer is asked again with its tag
    setAccountZone('Pacific/Auckland');
    await api.get('cars/c1/statistics', { period: 'day' });
    assert.equal(f.gets().at(-1).init.headers['If-None-Match'], `W/"${nz.n}"`);
    // Automatic is a zone of its own too
    setAccountZone(null);
    await api.get('cars/c1/statistics', { period: 'day' });
    assert.equal(f.gets().at(-1).init.headers['If-None-Match'], undefined);
  } finally {
    setAccountZone(null);
  }
});

test('a kept answer of the service worker tells the server\'s time only until a fresh one has', async () => {
  const local = 5_000_000, server = 9_000_000_000;
  const answers = [{ [NOW_HEADER]: String(server), [STALE_HEADER]: '42000' }, { [NOW_HEADER]: String(server + 20) },
    { [NOW_HEADER]: String(server - 900), [STALE_HEADER]: '1000' }];
  const api = createClient({ localNow: () => local, fetch: async () => new Response('{"v":1}', { status: 200, headers: { 'Content-Type': 'application/json', ...answers.shift() } }) });
  await api.get('a');
  assert.ok(Math.abs(api.now() - server) <= 1, `the first answer is a kept one: ${api.now()}`);
  await api.get('b');
  assert.ok(Math.abs(api.now() - server - 20) <= 1, `a fresh one is more exact: ${api.now()}`);
  await api.get('c');
  assert.ok(Math.abs(api.now() - server - 20) <= 1, `a later kept one changes nothing: ${api.now()}`);
});
