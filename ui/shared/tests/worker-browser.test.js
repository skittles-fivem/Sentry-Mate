// The service worker (crates/web/src/sw.js) in Chromium (the pre-installed Playwright), against a server that stops
// answering: a navigation always ends in an answer, and a worker with nothing to draw lets go of the site, so the
// next load goes past it. Skipped when Playwright is not available. The worker's rules one by one, against
// stand-ins, are in offline.test.js. Made-up data only.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { readFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { Readable } from 'node:stream';

let playwright = null;
try { playwright = createRequire(import.meta.url)('playwright'); } catch { /* not installed: skip */ }

const SCRIPT = new URL('../../../crates/web/src/sw.js', import.meta.url);
// the page registers the worker as ui/shared/offline.js does, without waiting for an idle moment
const REGISTER = "navigator.serviceWorker.register('/sw.js', { scope: '/', updateViaCache: 'none' });";
const PAGE = '<!doctype html><html lang="en"><head><meta charset="utf-8"><title>server page</title>'
  + '<script type="module" src="/register.js"></script></head><body><p id="from">the server</p></body></html>';
// a made-up download, sent a MiB at a time as fast as the browser takes it; the last one only once `rest` resolves
const EXPORT = '/api/v1/system/exports/e1/file';
const EXPORT_MIB = 500;
async function* exported(rest) {
  const chunk = Buffer.alloc(1 << 20, 7);
  for (let i = 1; i < EXPORT_MIB; i++) yield chunk;
  await rest;
  yield chunk;
}

// `failing`: every page and file request is cut off before an answer (a certificate the worker cannot get past,
// a VPN dropping the connection); `workerFailing`: only the worker's own requests are (their referrer is the
// worker's script); `pages`: the page loads the server answered; `script`: another worker than the real one;
// `finish()`: lets the download end
function startServer() {
  const state = { failing: false, workerFailing: false, pages: 0, script: null, finish: null };
  const rest = new Promise((resolve) => { state.finish = resolve; });
  const server = createServer(async (req, res) => {
    const p = new URL(req.url, 'http://127.0.0.1').pathname;
    if (state.failing && p !== '/sw.js') { req.socket.destroy(); return; }
    if (state.workerFailing && /\/sw\.js$/.test(req.headers.referer || '')) { req.socket.destroy(); return; }
    if (p === '/health') { res.writeHead(200, { 'Cache-Control': 'no-store' }); return res.end(); }
    if (p === '/sw.js') {
      res.writeHead(200, { 'Content-Type': 'text/javascript; charset=utf-8', 'Cache-Control': 'no-cache' });
      return res.end(state.script ?? await readFile(SCRIPT));
    }
    if (p === '/register.js') {
      res.writeHead(200, { 'Content-Type': 'text/javascript; charset=utf-8', 'Cache-Control': 'no-cache' });
      return res.end(REGISTER);
    }
    if (p === '/api/v1/me/preferences') { req.resume(); res.writeHead(200, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' }); return res.end('{}'); }
    if (p === EXPORT) {
      res.writeHead(200, { 'Content-Type': 'application/x-tar', 'Content-Length': String(EXPORT_MIB << 20), 'Cache-Control': 'private, no-cache' });
      return Readable.from(exported(rest)).pipe(res);
    }
    if (p === '/original') { res.writeHead(303, { Location: '/', 'Cache-Control': 'no-store' }); return res.end(); }
    if (p.includes('.')) { res.writeHead(404); return res.end(); }
    state.pages += 1;
    res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-cache' });
    return res.end(PAGE);
  });
  return new Promise((resolve) => server.listen(0, '127.0.0.1', () => resolve({ server, state, port: server.address().port })));
}

async function controlled(page) {
  await page.waitForFunction(() => !!navigator.serviceWorker.controller, null, { timeout: 15000 });
}

const registrations = (page) => page.evaluate(async () => (await navigator.serviceWorker.getRegistrations()).length);
const caches = (page) => page.evaluate(async () => (await self.caches.keys()).filter((n) => n.startsWith('sm-')));

test('a worker with no page kept lets go of the site when the network fails, and the next load goes past it', { skip: !playwright && 'Playwright is not installed', timeout: 60000 }, async () => {
  const { server, state, port } = await startServer();
  const browser = await playwright.chromium.launch();
  try {
    const context = await browser.newContext();
    const page = await context.newPage();
    const base = `http://127.0.0.1:${port}`;
    for (const path of ['/cars/c1', '/original']) {
      await page.goto(`${base}/`);
      await controlled(page);
      // nothing kept (a first visit, or a 401 dropped the kept page); the network fails
      state.failing = true;
      const res = await page.goto(`${base}${path}`); // the old worker: net::ERR_FAILED here
      assert.equal(res.status(), 200, path);
      assert.equal(res.headers()['x-sentry-mate-worker'], 'reset', path);
      assert.match(await page.textContent('body'), /offline copy of Sentry Mate could not reach the server/);
      assert.equal(await registrations(page), 0, 'the worker unregistered itself');
      assert.deepEqual(await caches(page), []);
      // the server answers again: the page's own reload goes to the network, and the page registers a worker again
      const before = state.pages;
      state.failing = false;
      // (its reload may have come while the server was still cut off: then the browser shows its own error, and
      // the next load goes past the worker just the same)
      try {
        await page.waitForFunction(() => document.title === 'server page', null, { timeout: 6000 });
      } catch {
        const again = await page.goto(`${base}${path}`);
        assert.equal(again.fromServiceWorker(), false, path);
      }
      assert.equal(await page.title(), 'server page', path);
      assert.ok(state.pages > before, 'loaded from the server');
      await controlled(page);
    }
  } finally {
    await browser.close();
    server.close();
  }
});

// keeps the page the worker drew (ui/shared/offline.js sends this once the page has drawn)
const warm = (page) => page.evaluate(() => new Promise((resolve) => {
  const ch = new MessageChannel();
  ch.port1.onmessage = () => resolve();
  navigator.serviceWorker.controller.postMessage({ type: 'sentry-mate:warm' }, [ch.port2]);
}));

test('a kept page is drawn offline as often as it is opened; the worker never lets go of it for that', { skip: !playwright && 'Playwright is not installed', timeout: 60000 }, async () => {
  const { server, state, port } = await startServer();
  const browser = await playwright.chromium.launch();
  try {
    const context = await browser.newContext();
    const page = await context.newPage();
    const base = `http://127.0.0.1:${port}`;
    await page.goto(`${base}/`);
    await controlled(page);
    await warm(page);
    state.failing = true;
    for (let i = 0; i < 6; i++) {
      const res = await page.goto(`${base}/cars/c1`);
      assert.equal(res.headers()['x-sentry-mate-worker'], undefined, `open ${i + 1}: the kept page`);
      assert.equal(await page.textContent('#from'), 'the server');
    }
    assert.equal(await registrations(page), 1);
    assert.ok((await caches(page)).includes('sm-shell-v2'));
  } finally {
    await browser.close();
    server.close();
  }
});

test('the car opened last, saved on its own, leaves the kept page; another preference drops it', { skip: !playwright && 'Playwright is not installed', timeout: 60000 }, async () => {
  const { server, port } = await startServer();
  const browser = await playwright.chromium.launch();
  try {
    const context = await browser.newContext();
    const page = await context.newPage();
    await page.goto(`http://127.0.0.1:${port}/`);
    await controlled(page);
    const patch = (body) => page.evaluate(async (b) => (await fetch('/api/v1/me/preferences', { method: 'PATCH', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(b) })).status, body);
    for (const [body, stays] of [[{ last_car: 'c2' }, true], [{ units: { distance: 'mi' } }, false], [{ ui_pack: 'other' }, false]]) {
      await warm(page);
      assert.ok((await caches(page)).includes('sm-shell-v2'), 'kept before');
      assert.equal(await patch(body), 200);
      assert.equal((await caches(page)).includes('sm-shell-v2'), stays, JSON.stringify(body));
    }
  } finally {
    await browser.close();
    server.close();
  }
});

// The page has read all of the download but its last MiB, which the server holds back: a copy the worker holds is whole
// in memory then and stays there, whatever is collected. What the page read and let go of is garbage: it is collected
// here, again and again, since a busy machine leaves a few hundred MiB of it for a while. The second run, with a worker
// that does hold it, shows that this tells the two apart.
for (const holds of [false, true]) test(holds ? 'a worker that holds a download is found by its memory' : 'a download through the worker is not held in memory', { skip: (!playwright && 'Playwright is not installed') || (process.platform !== 'linux' && 'needs /proc'), timeout: 120000 }, async () => {
  const { server, state, port } = await startServer();
  if (holds) {
    const real = await readFile(SCRIPT, 'utf8');
    state.script = real.replace('if (mayKeep(res)) event.waitUntil(', 'if (res.ok) event.waitUntil(');
    assert.notEqual(state.script, real, 'the worker is another one');
  }
  const browser = await playwright.chromium.launch();
  try {
    // (/proc: the memory of the browser's own processes, in MiB)
    const cdp = await browser.newBrowserCDPSession();
    const memory = async () => {
      const { processInfo } = await cdp.send('SystemInfo.getProcessInfo');
      const each = await Promise.all(processInfo.map(async ({ id }) => {
        try { return Number(/^RssAnon:\s+(\d+) kB/m.exec(await readFile(`/proc/${id}/status`, 'utf8'))?.[1] || 0); } catch { return 0; }
      }));
      return each.reduce((a, b) => a + b, 0) / 1024;
    };
    const context = await browser.newContext();
    const page = await context.newPage();
    await page.goto(`http://127.0.0.1:${port}/`);
    await controlled(page);
    const before = await memory();
    assert.ok(before > 0, 'the memory of the browser can be read');
    // the page reads it to its end and keeps none of it
    const read = page.evaluate(async (path) => {
      const reader = (await fetch(path)).body.getReader();
      globalThis.bytesRead = 0;
      for (;;) {
        const { value, done } = await reader.read();
        if (done) return globalThis.bytesRead;
        globalThis.bytesRead += value.byteLength;
      }
    }, EXPORT);
    read.catch(() => {}); // (a check below that fails closes the browser under it)
    // (a worker that takes it all in before it answers never gets here)
    await page.waitForFunction((n) => globalThis.bytesRead >= n, (EXPORT_MIB - 1) << 20, { timeout: 60000, polling: 100 });
    const heap = await context.newCDPSession(page);
    let grown = Infinity;
    for (const end = Date.now() + (holds ? 5000 : 30000); grown >= EXPORT_MIB / 2 && Date.now() < end;) {
      await heap.send('HeapProfiler.collectGarbage');
      grown = Math.min(grown, await memory() - before);
      if (grown >= EXPORT_MIB / 2) await new Promise((r) => setTimeout(r, 500));
    }
    const said = `${EXPORT_MIB - 1} MiB read, the browser holds ${grown.toFixed(0)} MiB more than before`;
    if (holds) assert.ok(grown >= EXPORT_MIB / 2, said); else assert.ok(grown < EXPORT_MIB / 2, said);
    state.finish();
    assert.equal(await read, EXPORT_MIB << 20);
  } finally {
    state.finish();
    await browser.close();
    server.close();
  }
});

test('the page reaches the server and the worker does not: the worker lets go of the site', { skip: !playwright && 'Playwright is not installed', timeout: 60000 }, async () => {
  const { server, state, port } = await startServer();
  const browser = await playwright.chromium.launch();
  try {
    const context = await browser.newContext();
    const page = await context.newPage();
    const base = `http://127.0.0.1:${port}`;
    await page.goto(`${base}/`);
    await controlled(page);
    await warm(page);
    // the check as ui/shared/offline.js sends it: the page's /health past the worker, then the worker's own
    const check = () => page.evaluate(async () => {
      await fetch('/health', { cache: 'no-store', credentials: 'same-origin' });
      return new Promise((resolve) => {
        const ch = new MessageChannel();
        ch.port1.onmessage = (ev) => resolve(ev.data);
        navigator.serviceWorker.controller.postMessage({ type: 'sentry-mate:check' }, [ch.port2]);
      });
    });
    assert.deepEqual(await check(), { type: 'sentry-mate:check:done', letGo: false });
    assert.equal(await registrations(page), 1);
    // only the worker's own requests fail (a certificate that does not hold for them)
    state.workerFailing = true;
    assert.deepEqual(await check(), { type: 'sentry-mate:check:done', letGo: true });
    assert.equal(await registrations(page), 0);
    assert.deepEqual(await caches(page), []);
    // the next load goes past it
    state.workerFailing = false;
    const res = await page.goto(`${base}/cars/c1`);
    assert.equal(res.fromServiceWorker(), false);
    assert.equal(await page.title(), 'server page');
  } finally {
    await browser.close();
    server.close();
  }
});
