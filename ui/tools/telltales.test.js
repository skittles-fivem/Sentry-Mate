// The Overview's telltales (pages/car.js telltales): the lights, the parking brake and the turn signals under the
// car's status, each lit while on, with what was left on in words while the car stands. Run: node --test
// ui/tools/telltales.test.js. Skipped without Playwright.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const OPTS = { skip: !playwright && 'Playwright is not installed', timeout: 120000 };

test('the lights, the brake and the turn signals show under the status, lit and named while on', OPTS, async () => {
  const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'), '--port', '0', '--now-scene', 'parked-sentry'], { cwd: path.dirname(UI_DIR), stdio: ['ignore', 'pipe', 'ignore'] });
  const browser = await playwright.chromium.launch();
  try {
    const origin = await new Promise((resolve, reject) => {
      let out = '';
      const timer = setTimeout(() => reject(new Error('no dev server in 60 s')), 60000);
      child.stdout.on('data', (d) => { out += d; const m = /listening on (http:\/\/\S+?)\/?\s/.exec(out); if (m) { clearTimeout(timer); resolve(m[1]); } });
    });
    const look = async (flags, phone = false, old = 0) => {
      const context = await browser.newContext(phone ? { viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true } : { viewport: { width: 1440, height: 900 } });
      const page = await context.newPage();
      await page.route('**/api/v1/events', (r) => r.abort());
      await page.route(/\/cars\/c1\/now(\?|$)/, async (r) => {
        const res = await r.fetch(), b = await res.json();
        for (const [k, v] of Object.entries(flags)) b.flags[k] = v == null ? null : { value: v, at_ms: b.at_ms - old, sources: [{ kind: 'smo' }] };
        await r.fulfill({ response: res, json: b });
      });
      await page.goto(`${origin}/cars/c1`);
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 });
      const got = await page.evaluate(() => {
        const box = document.querySelector('.telltales');
        const over = document.documentElement.scrollWidth - innerWidth;
        if (!box) return { lamps: null, over };
        const status = document.querySelector('.gauge-status').getBoundingClientRect(), stats = document.querySelector('.gauge-stats').getBoundingClientRect(), r = box.getBoundingClientRect();
        return {
          lamps: [...box.querySelectorAll('.telltale')].map((e) => e.getAttribute('aria-label')),
          drawn: [...box.querySelectorAll('.telltale svg')].every((s) => s.childElementCount > 0 && s.getBoundingClientRect().width > 10),
          blinks: [...box.querySelectorAll('.telltale')].map((e) => getComputedStyle(e).animationName !== 'none'),
          words: box.querySelector('.telltale-words')?.textContent.replace(/\s/g, ' ') ?? null,
          under: r.top >= status.bottom - 6 && r.bottom <= stats.top, over,
        };
      });
      await context.close();
      return got;
    };
    const off = await look({});
    assert.deepEqual([off.lamps, off.words, off.drawn, off.under], [['Left turn signal: off', 'Lights: off', 'Parking brake: on', 'Right turn signal: off'], null, true, true], JSON.stringify(off));
    for (const phone of [false, true]) {
      const left = await look({ lights: true, turn_left: true }, phone);
      assert.deepEqual([left.words, left.blinks, left.under, left.over <= 0], ['Lights on · Left turn signal on', [true, false, false, false], true, true], JSON.stringify(left));
    }
    const hazard = await look({ turn_left: true, turn_right: true });
    assert.deepEqual([hazard.words, hazard.lamps[0], hazard.blinks[3]], ['Hazard lights on', 'Hazard lights: on', true]);
    // the last word is old: it says how old, and nothing blinks as if it were now
    const old = await look({ lights: true, turn_left: false, turn_right: true, parking_brake: true }, false, 29 * 60000);
    assert.match(old.words, /^Lights on · Right turn signal on · (29|3[01]) min ago$/);
    assert.ok(old.blinks.every((b) => !b));
    const some = await look({ turn_left: true, turn_right: true }, false, 5 * 60000);
    assert.match(some.words, /^Hazard lights on · [567] min ago$/, 'five minutes old: its age is said');
    // a car that sent none of them has no row
    assert.equal((await look({ lights: null, turn_left: null, turn_right: null, parking_brake: null })).lamps, null);
  } finally { await browser.close(); child.kill('SIGTERM'); }
});
