// The service worker (crates/web/src/sw.js) in Chromium (the pre-installed Playwright), against a server that stops
// answering: a navigation always ends in an answer, and a worker with nothing to draw lets go of the site, so the
// next load goes past it. Skipped when Playwright is not available. The worker's rules one by one, against
// stand-ins, are in offline.test.js. Made-up data only.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { readFile } from 'node:fs/promises';
import { createRequire } from 'node:module';

let playwright = null;
try { playwright = createRequire(import.meta.url)('playwright'); } catch { /* not installed: skip */ }

const SCRIPT = new URL('../../../crates/web/src/sw.js', import.meta.url);
// the page registers the worker as ui/shared/offline.js does, without waiting for an idle moment
const REGISTER = "navigator.serviceWorker.register('/sw.js', { scope: '/', updateViaCache: 'none' });";
const PAGE = '<!doctype html><html lang="en"><head><meta charset="utf-8"><title>server page</title>'
  + '<script type="module" src="/register.js"></script></head><body><p id="from">the server</p></body></html>';

// `failing`: every page and file request is cut off before an answer (a certificate the worker cannot get past,
// a VPN dropping the connection); `workerFailing`: only the worker's own requests are (their referrer is the
// worker's script); `pages`: the page loads the server answered
function startServer() {
  const state = { failing: false, workerFailing: false, pages: 0 };
  const server = createServer(async (req, res) => {
    const p = new URL(req.url, 'http://127.0.0.1').pathname;
    if (state.failing && p !== '/sw.js') { req.socket.destroy(); return; }
    if (state.workerFailing && /\/sw\.js$/.test(req.headers.referer || '')) { req.socket.destroy(); return; }
    if (p === '/health') { res.writeHead(200, { 'Cache-Control': 'no-store' }); return res.end(); }
    if (p === '/sw.js') {
      res.writeHead(200, { 'Content-Type': 'text/javascript; charset=utf-8', 'Cache-Control': 'no-cache' });
      return res.end(await readFile(SCRIPT));
    }
    if (p === '/register.js') {
      res.writeHead(200, { 'Content-Type': 'text/javascript; charset=utf-8', 'Cache-Control': 'no-cache' });
      return res.end(REGISTER);
    }
    if (p === '/api/v1/me/preferences') { req.resume(); res.writeHead(200, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' }); return res.end('{}'); }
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
