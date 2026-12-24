// The Overview's word of the SMO app's own connection (pages/car.js linkPart, words in pages/link-words.js): quiet
// while it is good, a tag while it is not, nothing for a car whose app never said. Run: node --test
// ui/tools/overview-link.test.js. Skipped without Playwright.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const OPTS = { skip: !playwright && 'Playwright is not installed', timeout: 120000 };

async function look(scene, phone = false, { waiting = null, more = [] } = {}) {
  const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'), '--port', '0', '--link', scene, ...more], { cwd: path.dirname(UI_DIR), stdio: ['ignore', 'pipe', 'ignore'] });
  const browser = await playwright.chromium.launch();
  try {
    const origin = await new Promise((resolve, reject) => {
      let out = '';
      const timer = setTimeout(() => reject(new Error('no dev server in 60 s')), 60000);
      child.stdout.on('data', (d) => { out += d; const m = /listening on (http:\/\/\S+?)\/?\s/.exec(out); if (m) { clearTimeout(timer); resolve(m[1]); } });
    });
    const context = await browser.newContext(phone ? { viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true } : { viewport: { width: 1440, height: 900 } });
    const page = await context.newPage();
    if (waiting != null) await page.route((u) => u.pathname === '/api/v1/cars/c1/link', async (route) => {
      const res = await route.fetch(), d = await res.json();
      await route.fulfill({ response: res, json: { ...d, last: { ...d.last, logs_waiting: waiting } } });
    });
    const read = page.waitForResponse((r) => /\/cars\/c1\/link(\?|$)/.test(r.url()));
    await page.goto(`${origin}/cars/c1`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 });
    await read;
    if (scene !== 'none') await page.waitForSelector('.now-link');
    return await page.evaluate(() => {
      const e = document.querySelector('.now-link');
      return { text: e?.textContent.replace(/\s+/g, ' ') ?? null, tag: !!e?.querySelector('.pill'), href: e?.getAttribute('href') ?? null, help: document.querySelector('.now-link-help')?.textContent ?? null, over: document.documentElement.scrollWidth - innerWidth };
    });
  } finally { await browser.close(); child.kill('SIGTERM'); }
}

test('a good connection in quiet words, a lost one as a tag with its last signal, none for an app that never said', OPTS, async () => {
  const [ok, lost, none] = await Promise.all([look('ok'), look('lost', true), look('none')]);
  assert.match(ok.text, /^SMO: Connected · -\d+ dBm Wi-Fi · \d+\s?°[CF]$/);
  assert.equal(ok.tag, false);
  assert.match(lost.text, /^SMO: Signal lost \d+ min ago · last -\d+ dBm/);
  assert.ok(lost.tag && lost.over <= 0, JSON.stringify(lost));
  assert.equal(none.text, null);
  assert.deepEqual([ok.href, ok.help, none.help], [null, null, null]);
  assert.equal(lost.href, '/cars/c1/logs');
  assert.match(lost.help, /^Check that the unit in the car has power and a network\./);
});

test('logs that wait, what helps, and no way to the Logs for an account that only watches', OPTS, async () => {
  const [queue, one, net, stuck, watch] = await Promise.all([look('ok', false, { waiting: 12 }), look('ok', false, { waiting: 1 }), look('no-internet', true),
    look('uploads-stuck', true), look('uploads-stuck', false, { more: ['--role', 'watch'] })]);
  assert.match(queue.text, /^SMO: Connected · -\d+ dBm Wi-Fi · \d+\s?°[CF] · 12 logs waiting$/);
  assert.doesNotMatch(one.text, /waiting/);
  assert.equal(net.help, 'Check the hotspot or the Wi-Fi in the car.');
  assert.match(stuck.help, /If this lasts, open Logs\.$/);
  assert.equal(stuck.href, '/cars/c1/logs');
  assert.ok(net.over <= 0 && stuck.over <= 0, 'not wider than a phone');
  assert.equal(watch.href, null);
  assert.equal(watch.help, 'The logs are safe on the unit and are sent again by themselves.');
});

test('its live stream comes and its readings stopped: connected', OPTS, async () => {
  const live = await look('live-only', true);
  assert.equal(live.text, 'SMO: Connected');
  assert.deepEqual([live.tag, live.help], [false, null]);
});

test('a page that was away (a phone that slept) asks again as soon as it is back, and never shows its own age as the SMO\'s', OPTS, async () => {
  const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'), '--port', '0', '--link', 'ok'], { cwd: path.dirname(UI_DIR), stdio: ['ignore', 'pipe', 'ignore'] });
  const browser = await playwright.chromium.launch();
  try {
    const origin = await new Promise((resolve, reject) => {
      let out = '';
      const timer = setTimeout(() => reject(new Error('no dev server in 60 s')), 60000);
      child.stdout.on('data', (d) => { out += d; const m = /listening on (http:\/\/\S+?)\/?\s/.exec(out); if (m) { clearTimeout(timer); resolve(m[1]); } });
    });
    const page = await (await browser.newContext({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true })).newPage();
    // what the page is told: an app heard nine hours before the server's word (as a page has it that slept that long)
    let old = false, asked = 0;
    await page.route((u) => u.pathname === '/api/v1/cars/c1/link', async (route) => {
      asked++;
      const res = await route.fetch(), d = await res.json();
      if (old) { d.heard_ms -= 9 * 3600_000; d.last.received_ms = d.heard_ms; d.last.t = d.heard_ms; }
      await route.fulfill({ response: res, json: d });
    });
    old = true;
    await page.goto(`${origin}/cars/c1`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 });
    await page.waitForFunction(() => /Signal lost 9 h ago/.test(document.querySelector('.now-link')?.textContent.replace(/\u00a0/g, ' ') ?? ''));
    old = false;
    const before = asked;
    // the stream goes and comes back, with no word of the link on it: the page asks by itself, long before its next look
    await page.evaluate(() => window.dispatchEvent(new Event('offline')));
    await page.waitForFunction(() => /^SMO: Connected/.test(document.querySelector('.now-link')?.textContent ?? ''), null, { timeout: 15000 });
    assert.ok(asked > before);
  } finally { await browser.close(); child.kill('SIGTERM'); }
});
