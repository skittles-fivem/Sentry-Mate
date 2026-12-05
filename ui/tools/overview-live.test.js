// The Overview and the Stream Deck route are live, in Chromium on the dev API server with a full rebuild under way
// (--full-rebuild running) and the cars' `now` pushed every half second: each `now` event on the live stream shows on
// the Overview within a second (the page changes, it is never loaded again and /now is not polled while the stream
// is open), and a Stream Deck request that waits for newer values (`after_ms`, `wait`) is answered with them as soon
// as the car has them, well before its wait is over.
// Run: node --test ui/tools/overview-live.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

function devServer(extra) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'),
      '--port', '0', ...extra], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
    let out = '', err = '';
    const timer = setTimeout(() => { child.kill('SIGKILL'); reject(new Error(`no dev server in 60 s: ${err}`)); }, 60000);
    child.stderr.on('data', (d) => { err = (err + d).slice(-5000); });
    child.stdout.on('data', (d) => {
      out += d;
      const m = /listening on (http:\/\/\S+?)\/?\s/.exec(out);
      if (m) {
        clearTimeout(timer);
        resolve({ origin: m[1], stop: () => new Promise((r) => { child.once('exit', r); child.kill('SIGTERM'); }) });
      }
    });
    child.once('exit', (code) => { clearTimeout(timer); reject(new Error(`the dev server stopped (${code}): ${err}`)); });
  });
}

// Before the page's own scripts: every `now` event of the live stream noted with when it came, and every change of
// the page with when it was made.
// Before the page's own scripts: when each `now` event of car c1 came on the live stream, and when the Overview drew
// its live values again (it notes that on <html data-live-drawn>).
function instrument() {
  window.__nows = [];
  window.__draws = [];
  const Real = window.EventSource;
  window.EventSource = class extends Real {
    constructor(...a) {
      super(...a);
      this.addEventListener('now', (e) => {
        try { if (JSON.parse(e.data).car === 'c1') window.__nows.push(performance.now()); } catch { /* not JSON */ }
      });
    }
  };
  // (the time the page noted, read each frame)
  let seen = null;
  const read = () => {
    const d = document.documentElement?.dataset.liveDrawn;
    if (d && d !== seen) { seen = d; window.__draws.push(Number(d)); }
    requestAnimationFrame(read);
  };
  requestAnimationFrame(read);
}

for (const [label, viewport] of [['desktop', { width: 1440, height: 900 }], ['phone', { width: 390, height: 844 }]]) {
  test(`${label}: the Overview shows each live now within a second while a full rebuild runs`, { skip: !playwright && 'Playwright is not installed', timeout: 120000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(['--full-rebuild', 'running', '--sse-interval-ms', '500']);
    try {
      const context = await browser.newContext({ viewport });
      await context.addInitScript(instrument);
      const page = await context.newPage();
      const errors = [];
      page.on('pageerror', (e) => errors.push(e.message));
      let nowReads = 0, documents = 0;
      page.on('request', (r) => {
        if (/\/api\/v1\/cars\/c1\/now$/.test(new URL(r.url()).pathname)) nowReads++;
        if (r.resourceType() === 'document') documents++;
      });
      await page.goto(`${server.origin}/cars/c1`);
      await page.waitForFunction(() => !!document.documentElement.dataset.ready, null, { timeout: 30000 });
      await page.waitForFunction(() => window.__nows.length >= 1, null, { timeout: 10000 });
      const readsAtStart = nowReads;
      const from = await page.evaluate(() => window.__nows.length);
      await page.waitForFunction((n) => window.__nows.length >= n + 6, from, { timeout: 15000 });
      await page.waitForTimeout(1000);
      const r = await page.evaluate((n) => window.__nows.slice(n, n + 6).map((t) => {
        // for each live now, how long until the panels were drawn again
        const d = window.__draws.find((x) => x >= t);
        return d == null ? null : Math.round(d - t);
      }), from);
      console.log(`${label}: live now to the Overview drawn (ms): ${JSON.stringify(r)}`);
      // (drawn at once, then at most once a second: a value is drawn within a second of coming)
      assert.ok(r.every((ms) => ms != null && ms <= 1100), `${label}: drawn after each now (ms): ${JSON.stringify(r)}`);
      const text = await page.evaluate(() => document.body.innerText);
      assert.doesNotMatch(text, /\b\d+ min ago\b.*\bDriving\b|\bData stopped\b/s, `${label}: the Overview reads as live`);
      assert.equal(documents, 1, `${label}: never loaded again`);
      assert.equal(nowReads, readsAtStart, `${label}: /now is not polled while the stream is open`);
      assert.deepEqual(errors, []);
    } finally {
      await server.stop();
      await browser.close();
    }
  });
}

test('the Stream Deck route answers a waiting request as soon as the car has newer values', { skip: !playwright && 'Playwright is not installed', timeout: 60000 }, async () => {
  const server = await devServer(['--full-rebuild', 'running', '--sse-interval-ms', '500']);
  try {
    const post = await fetch(`${server.origin}/api/v1/integrations/stream-deck`, {
      method: 'POST', headers: { 'content-type': 'application/json', 'X-Sentry-Mate': '1' },
      body: JSON.stringify({ cars: ['c1'], confirm_password: 'sentry-mate-dev' }),
    });
    assert.equal(post.status, 201);
    const { token } = await post.json();
    const read = async (q) => {
      const t = performance.now();
      const res = await fetch(`${server.origin}/api/v1/deck/now${q}`, { headers: { Authorization: `Bearer ${token}` } });
      assert.equal(res.status, 200);
      return { body: await res.json(), ms: performance.now() - t };
    };
    const first = await read('');
    let at = first.body.at_ms;
    // c1 drives: its values move on, and each waiting request is answered with the newer ones well before 6 s
    for (let i = 0; i < 3; i++) {
      const next = await read(`?after_ms=${at}&wait=6`);
      assert.ok(next.body.at_ms > at, JSON.stringify(next.body));
      assert.ok(next.ms < 2000, `answered after ${Math.round(next.ms)} ms`);
      at = next.body.at_ms;
    }
  } finally {
    await server.stop();
  }
});

// Before the page's own scripts: when each `now` event of car c1 came, and each change of the Temperatures card's Rear
// motor row (its stator, magnet and inverter, and its power while driving, which moves with every `now`).
function instrumentVehicle() {
  window.__nows = [];
  window.__vehicle = [];
  const Real = window.EventSource;
  window.EventSource = class extends Real {
    constructor(...a) {
      super(...a);
      this.addEventListener('now', (e) => {
        try { if (JSON.parse(e.data).car === 'c1') window.__nows.push(performance.now()); } catch { /* not JSON */ }
      });
    }
  };
  let last = null;
  const read = () => {
    const row = [...document.querySelectorAll('.temp-parts .kv-row')].find((r) => r.querySelector('dt')?.textContent.trim() === 'Rear motor');
    const text = row ? row.querySelector('dd').textContent : null;
    if (text !== last) { last = text; window.__vehicle.push({ at: performance.now(), text }); }
    requestAnimationFrame(read);
  };
  requestAnimationFrame(read);
}

for (const [label, viewport] of [['desktop', { width: 1440, height: 900 }], ['phone', { width: 390, height: 844 }]]) {
  test(`${label}: the Temperatures card's Rear motor row follows a now delta within a second`, { skip: !playwright && 'Playwright is not installed', timeout: 120000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(['--sse-interval-ms', '500']);
    try {
      const context = await browser.newContext({ viewport });
      await context.addInitScript(instrumentVehicle);
      const page = await context.newPage();
      const errors = [];
      page.on('pageerror', (e) => errors.push(e.message));
      let documents = 0;
      page.on('request', (r) => { if (r.resourceType() === 'document') documents++; });
      await page.goto(`${server.origin}/cars/c1`);
      await page.waitForFunction(() => !!document.documentElement.dataset.ready, null, { timeout: 30000 });
      // the Rear motor row changes as the car drives: four different lines on the page without a reload
      await page.waitForFunction(() => window.__vehicle.filter((x) => x.text).length >= 4, null, { timeout: 30000 });
      const r = await page.evaluate(() => {
        const nows = window.__nows;
        return window.__vehicle.slice(1).filter((x) => x.text).map((x) => {
          // how long after the newest `now` event before it the line was drawn
          const before = nows.filter((t) => t <= x.at);
          return before.length ? Math.round(x.at - before[before.length - 1]) : null;
        });
      });
      console.log(`${label}: now event to the Temperatures card's Rear motor row changed (ms): ${JSON.stringify(r)}`);
      assert.ok(r.length >= 3 && r.every((ms) => ms != null && ms <= 1100), `${label}: changed after a now (ms): ${JSON.stringify(r)}`);
      assert.equal(documents, 1, `${label}: never loaded again`);
      assert.deepEqual(errors, []);
    } finally {
      await server.stop();
      await browser.close();
    }
  });
}
