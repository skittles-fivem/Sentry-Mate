// Data health and the timeline of every built-in pack (Instrument; the others are archived) in Chromium on the dev
// API server: each reason a stretch of time is unknown is said as it is. A stored log that could not be decoded
// (`unreadable`) and a log that names another car's VIN (`other_vin`) are not "the log failed its check" (that is
// `failed_check`: a signature, hash or chain that did not hold), and no reason is shown as its code.
// A day whose stored logs the server could not read is named under "Missing on the server", which then does not say
// every log is here. A `health` event (the last 30 days) that comes in before the page's own read of a longer period is
// neither drawn nor kept in place of it.
// Run: node --test ui/tools/health-gap-reasons.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const { BUILTIN_PACKS } = require('./builtin-packs');
const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

// every word the server has (docs/ui-api.md, `gap_reason`), and words its label must have
const WORDS = {
  no_log: /no log/i,
  not_recorded: /paused|not recording/i,
  failed_check: /failed its check/i,
  unreadable: /could not be read/i,
  other_vin: /another car/i,
  dropped_frames: /frames/i,
};
// the dev server's car that has a gap of the reason
const CARS = { c1: ['no_log', 'not_recorded', 'failed_check', 'dropped_frames'], c2: ['unreadable'], c3: ['other_vin'] };

function devServer(pack) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', pack),
      '--port', '0', '--freeze-clock'], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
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

for (const pack of BUILTIN_PACKS) {
  test(`${pack}: Data health and the timeline say each reason for unknown time in its own words`, { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const page = await context.newPage();
      const errors = [];
      page.on('pageerror', (e) => errors.push(e.message));
      const seen = new Set();
      for (const [car, reasons] of Object.entries(CARS)) {
        const answers = [];
        const onResponse = async (res) => {
          const u = new URL(res.url());
          if (u.pathname === `/api/v1/cars/${car}/health` && res.ok()) answers.push(await res.json().catch(() => null));
        };
        page.on('response', onResponse);
        await page.goto(`${server.origin}/cars/${car}/health?preset=all`);
        await page.waitForFunction(() => document.documentElement.dataset.ready === 'health', null, { timeout: 30000 });
        await page.waitForLoadState('networkidle', { timeout: 20000 });
        page.off('response', onResponse);
        const hl = answers.filter(Boolean).pop();
        assert.ok(hl, `the page read ${car}'s health`);
        const lines = await page.evaluate(() => [...document.querySelectorAll('.hl-span-list li')].map((li) => li.textContent));
        assert.equal(lines.length, hl.unknown_spans.length, `${car}: one line per unknown span`);
        for (const reason of reasons) {
          const n = hl.unknown_spans.filter((s) => s.reason === reason).length;
          assert.ok(n > 0, `${car}: the dev server has a span that is ${reason}`);
          assert.equal(lines.filter((l) => WORDS[reason].test(l)).length, n, `${car}: ${reason} is said in its words on ${n} lines of\n${lines.join('\n')}`);
          seen.add(reason);
        }
        for (const l of lines) {
          assert.doesNotMatch(l, /[a-z]_[a-z]/, `${car}: no reason is shown as its code`);
          const said = Object.keys(WORDS).filter((k) => WORDS[k].test(l));
          assert.equal(said.length, 1, `${car}: one reason per line: ${l}`);
        }
        // the gaps table says the same reason under its cause
        await page.waitForSelector('.hl-gaps tbody tr', { state: 'attached', timeout: 20000 });
        const gaps = await page.evaluate(() => [...document.querySelectorAll('.hl-gaps tbody tr')].map((tr) => tr.textContent));
        for (const reason of reasons) assert.ok(gaps.some((g) => WORDS[reason].test(g)), `${car}: a gap of the table is ${reason} in its words:\n${gaps.join('\n')}`);
        for (const g of gaps) assert.doesNotMatch(g, /\b(no_log|not_recorded|failed_check|unreadable|other_vin|dropped_frames)\b/, `${car}: a gap's reason is not shown as its code`);

        // the timeline's gap rows
        const rows = [];
        const onRows = async (res) => {
          const u = new URL(res.url());
          if (u.pathname === `/api/v1/cars/${car}/timeline` && res.ok()) rows.push(...((await res.json().catch(() => null))?.items || []));
        };
        page.on('response', onRows);
        await page.goto(`${server.origin}/cars/${car}/timeline?preset=all&kinds=gap`);
        await page.waitForFunction(() => document.documentElement.dataset.ready === 'timeline', null, { timeout: 30000 });
        await page.waitForLoadState('networkidle', { timeout: 20000 });
        page.off('response', onRows);
        const text = await page.evaluate(() => document.querySelector('main')?.textContent || document.body.textContent);
        for (const reason of reasons) {
          if (!rows.some((r) => r.gap_reason === reason)) continue;
          assert.match(text, WORDS[reason], `${car}: the timeline says a ${reason} gap in its words`);
        }
        if (!reasons.includes('failed_check') && !rows.some((r) => r.gap_reason === 'failed_check')) {
          assert.doesNotMatch(text, /failed its check/i, `${car}: no gap of the timeline is a log that failed its check`);
        }
      }
      assert.deepEqual([...seen].sort(), Object.keys(WORDS).sort(), 'every reason was looked at');
      assert.deepEqual(errors, []);
      await context.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });
}

for (const pack of BUILTIN_PACKS) {
  test(`${pack}: Data health shows its period's unknown time, not a live event's 30 days that overtook the first read`, { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: 'block' });
      const page = await context.newPage();
      const errors = [];
      page.on('pageerror', (e) => errors.push(e.message));
      // the page's live stream, so that an event can be given to it at a chosen moment
      await page.addInitScript(() => {
        window.EventSource = class extends window.EventSource { constructor(...a) { super(...a); window.testStream = this; } };
      });
      const health = async (q) => (await context.request.get(`${server.origin}/api/v1/cars/c1/health${q}`)).json();
      const month = await health(''), all = await health('?from_ms=0');
      assert.ok(month.unknown_spans.length > 0 && all.unknown_spans.length > month.unknown_spans.length, 'more unknown time than in the last 30 days');
      let letGo, asked;
      const gate = new Promise((r) => { letGo = r; }), held = new Promise((r) => { asked = r; });
      await page.route((u) => u.pathname === '/api/v1/cars/c1/health', async (route) => { asked(); await gate; await route.continue(); });
      await page.goto(`${server.origin}/cars/c1/health?preset=all`, { waitUntil: 'commit' });
      await held; // (the page follows the events from just before it reads)
      const shown = () => page.evaluate(() => document.querySelectorAll('.hl-span-list li').length);
      await page.evaluate((data) => { window.testStream.dispatchEvent(new MessageEvent('health', { data: JSON.stringify(data) })); }, { car: 'c1', health: month });
      assert.equal(await shown(), 0, 'nothing of the 30 days is drawn as the whole period');
      assert.notEqual(await page.evaluate(() => document.documentElement.dataset.ready), 'health');
      letGo();
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'health', null, { timeout: 30000 });
      assert.equal(await shown(), all.unknown_spans.length, 'the whole period');
      assert.deepEqual(errors, []);
      await context.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });
}

for (const pack of BUILTIN_PACKS) {
  test(`${pack}: Data health names the days whose stored logs could not be read, and does not say every log is here`, { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const page = await context.newPage();
      const errors = [];
      page.on('pageerror', (e) => errors.push(e.message));
      // (the events would bring the dev server's own health in place of the answers made here)
      await page.route('**/api/v1/events**', (r) => r.abort());
      let days = [];
      let gone = 0;
      let looked = true;
      await page.route((u) => u.pathname === '/api/v1/cars/c1/health', async (route) => {
        // (a read cut off by the next page: nothing to answer)
        const res = await route.fetch().catch(() => null);
        const hl = await res?.json().catch(() => null);
        if (!hl) { await route.abort().catch(() => {}); return; }
        hl.missing_logs.unreadable_days = days;
        if (!looked) hl.missing_logs.scanned_ms = null;
        if (gone) Object.assign(hl.missing_logs, { gone, gone_oldest_ms: Date.UTC(2026, 9, 1, 12) });
        if (days.length) { hl.reasons = [...hl.reasons, 'logs_unreadable']; hl.healthy = false; }
        await route.fulfill({ response: res, json: hl }).catch(() => {});
      });
      const shown = async (car) => {
        await page.goto(`${server.origin}/cars/${car}/health?preset=all`);
        await page.waitForFunction(() => document.documentElement.dataset.ready === 'health', null, { timeout: 30000 });
        await page.waitForSelector('.hl-missing', { state: 'attached', timeout: 20000 });
        return page.evaluate(() => ({
          missing: document.querySelector('.hl-missing').textContent,
          fixes: [...document.querySelectorAll('.hl-fix-head')].map((x) => x.textContent),
        }));
      };
      const TITLE = 'Stored logs cannot be read';

      let s = await shown('c1');
      assert.match(s.missing, /Every log the server recorded is here/);
      assert.doesNotMatch(s.missing, /could not be read/);
      assert.ok(!s.fixes.includes(TITLE), s.fixes.join(', '));

      // before the server's first look nothing is known of them
      looked = false;
      s = await shown('c1');
      assert.match(s.missing, /Not known yet/);
      assert.doesNotMatch(s.missing, /Every log the server recorded is here/);
      looked = true;

      days = ['2026-10-03'];
      s = await shown('c1');
      assert.doesNotMatch(s.missing, /Every log the server recorded is here/);
      assert.match(s.missing, /Oct 3, 2026 \(UTC\) could not be read.*that day’s file back from a backup/);
      assert.ok(s.fixes.includes(TITLE), s.fixes.join(', '));

      // many days: the first five by name, the rest counted
      days = ['01', '02', '03', '04', '05', '06', '07'].map((d) => `2026-10-${d}`);
      s = await shown('c1');
      assert.match(s.missing, /Oct 5, 2026 and 2 more days \(UTC\) could not be read/);
      assert.doesNotMatch(s.missing, /Oct 6, 2026/);

      // only logs the car no longer has either: they are told, and not every log is here
      days = [];
      gone = 2;
      s = await shown('c1');
      assert.match(s.missing, /no longer has 2 logs the server lost either: lost for good/);
      assert.doesNotMatch(s.missing, /Every log the server recorded is here|could not be read/);

      // beside logs that are missing (the dev server's c2 has both)
      s = await shown('c2');
      assert.match(s.missing, /Asked the car to send them again/);
      assert.match(s.missing, /\(UTC\) could not be read/);
      assert.ok(s.fixes.includes(TITLE) && s.fixes.includes('Logs missing on the server'), s.fixes.join(', '));
      assert.deepEqual(errors, []);
      await context.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });
}
