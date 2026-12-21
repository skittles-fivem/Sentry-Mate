// The Overview's Service mode tag (pages/car.js serviceTag): it blinks beside the car's state while the car says it is
// in service mode, says how old that word is when it is old, stands still with reduced motion, and is gone otherwise.
// Run: node --test ui/tools/service-mode.test.js. Skipped without Playwright.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const OPTS = { skip: !playwright && 'Playwright is not installed', timeout: 120000 };

test('the tag blinks while the car is in service mode, says its age when old, and is gone when it is off', OPTS, async () => {
  const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'), '--port', '0'], { cwd: path.dirname(UI_DIR), stdio: ['ignore', 'pipe', 'ignore'] });
  const browser = await playwright.chromium.launch();
  try {
    const origin = await new Promise((resolve, reject) => {
      let out = '';
      const timer = setTimeout(() => reject(new Error('no dev server in 60 s')), 60000);
      child.stdout.on('data', (d) => { out += d; const m = /listening on (http:\/\/\S+?)\/?\s/.exec(out); if (m) { clearTimeout(timer); resolve(m[1]); } });
    });
    const look = async (service, opts = {}) => {
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, ...opts });
      const page = await context.newPage();
      await page.route('**/api/v1/events', (r) => r.abort());
      await page.route(/\/cars\/c1\/now(\?|$)/, async (r) => {
        const res = await r.fetch(), b = await res.json();
        const at = b.at_ms;
        b.flags.service_mode = service && { value: service.on, at_ms: at - service.old, sources: [{ kind: 'smo' }] };
        await r.fulfill({ response: res, json: b });
      });
      await page.goto(`${origin}/cars/c1`);
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 });
      const got = await page.evaluate(() => {
        const e = document.querySelector('h1 .pill--service');
        const over = document.documentElement.scrollWidth - innerWidth;
        if (!e) return { tag: null, over };
        const s = getComputedStyle(e), r = e.getBoundingClientRect(), h = e.closest('h1').getBoundingClientRect();
        return { tag: e.textContent.replace(/\s/g, ' '), name: s.animationName, runs: s.animationIterationCount, over, name1: e.closest('h1').firstElementChild.getBoundingClientRect().height, inside: r.right <= innerWidth && r.top >= h.top - 1 && r.bottom <= h.bottom + 1 };
      });
      await context.close();
      return got;
    };
    const on = await look({ on: true, old: 1000 });
    assert.deepEqual([on.tag, on.name, on.runs, on.inside, on.over <= 0], ['Service mode', 'service-blink', 'infinite', true, true], JSON.stringify(on));
    const old = await look({ on: true, old: 22 * 60000 }, { viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true });
    assert.match(old.tag, /^Service mode· 2[2-4] min ago$/);
    assert.ok(old.inside && old.over <= 0 && old.name1 < 50, `the car's name stays on a line: ${JSON.stringify(old)}`);
    assert.ok(old.inside, JSON.stringify(old));
    assert.equal((await look({ on: true, old: 1000 }, { reducedMotion: 'reduce' })).runs, '1');
    assert.equal((await look({ on: false, old: 1000 })).tag, null);
    assert.equal((await look(null)).tag, null);
  } finally { await browser.close(); child.kill('SIGTERM'); }
});
