// The Overview's Service mode tag (pages/car.js serviceTag): it stands beside the car's state, still, while the car says it is
// in service mode, says how old that word is when it is old, and is gone otherwise. It reads Service Mode Plus when that is on,
// and so do the page's row and the reason the car is awake: one of each, never both words.
// Run: node --test ui/tools/service-mode.test.js. Skipped without Playwright.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const OPTS = { skip: !playwright && 'Playwright is not installed', timeout: 240000 };

test('the tag shows while the car is in service mode, says its age when old, and is gone when it is off', OPTS, async () => {
  const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'), '--port', '0'], { cwd: path.dirname(UI_DIR), stdio: ['ignore', 'pipe', 'ignore'] });
  const browser = await playwright.chromium.launch();
  try {
    const origin = await new Promise((resolve, reject) => {
      let out = '';
      const timer = setTimeout(() => reject(new Error('no dev server in 60 s')), 60000);
      child.stdout.on('data', (d) => { out += d; const m = /listening on (http:\/\/\S+?)\/?\s/.exec(out); if (m) { clearTimeout(timer); resolve(m[1]); } });
    });
    const look = async (service, opts = {}, plus = undefined) => {
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, ...opts });
      const page = await context.newPage();
      await page.route('**/api/v1/events', (r) => r.abort());
      await page.route(/\/cars\/c1\/now(\?|$)/, async (r) => {
        const res = await r.fetch(), b = await res.json();
        const at = b.at_ms;
        b.flags.service_mode = service && { value: service.on, at_ms: at - service.old, sources: [{ kind: 'smo' }] };
        // (the reasons as an older server lists them: service mode's own word alone)
        b.state = 'parked'; b.awake_reasons = service?.on ? ['service_mode'] : [];
        if (plus === undefined) delete b.flags.service_mode_plus; // an older server
        else b.flags.service_mode_plus = plus && { value: plus.on, at_ms: at - plus.old, sources: [{ kind: 'tesla_api', label: 'Data from the Tesla API' }] };
        await r.fulfill({ response: res, json: b });
      });
      await page.goto(`${origin}/cars/c1`);
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 });
      const got = await page.evaluate(() => {
        const e = document.querySelector('h1 .pill--service');
        const over = document.documentElement.scrollWidth - innerWidth;
        const words = {
          count: document.querySelectorAll('.pill--service').length,
          rows: [...document.querySelectorAll('.flag-grid--modes dt')].map((x) => x.textContent).filter((x) => /^service mode/i.test(x)),
          why: [...document.querySelectorAll('.why-list li b')].map((x) => x.textContent).filter((x) => /^service mode/i.test(x)),
          marked: /A value marked API/.test(document.body.textContent.replace(/\s+/g, ' ')),
        };
        if (!e) return { tag: null, over, ...words };
        const r = e.getBoundingClientRect(), h = e.closest('h1').getBoundingClientRect();
        return { ...words, title: e.title, tag: e.textContent.replace(/\s/g, ' '), moves: [e, ...e.children].some((x) => getComputedStyle(x).animationName !== 'none'), over, name1: e.closest('h1').firstElementChild.getBoundingClientRect().height, inside: r.right <= innerWidth && r.top >= h.top - 1 && r.bottom <= h.bottom + 1 };
      });
      await context.close();
      return got;
    };
    const on = await look({ on: true, old: 1000 });
    assert.deepEqual([on.tag, on.moves, on.inside, on.over <= 0], ['Service mode', false, true, true], JSON.stringify(on));
    const old = await look({ on: true, old: 22 * 60000 }, { viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true });
    assert.match(old.tag, /^Service mode· 2[2-4] min ago$/);
    assert.ok(old.inside && old.over <= 0 && old.name1 < 50, `the car's name stays on a line: ${JSON.stringify(old)}`);
    assert.ok(old.inside, JSON.stringify(old));
    assert.equal((await look({ on: false, old: 1000 })).tag, null);
    assert.equal((await look(null)).tag, null);
    assert.deepEqual([on.count, on.rows, on.why], [1, ['Service mode'], ['Service mode']], JSON.stringify(on));

    // Service Mode Plus: the same one steady tag, row and reason, by its own name
    const plus = await look({ on: true, old: 1000 }, {}, { on: true, old: 1000 });
    assert.deepEqual([plus.tag, plus.moves, plus.inside, plus.over <= 0], ['Service Mode Plus', false, true, true], JSON.stringify(plus));
    assert.deepEqual([plus.count, plus.rows, plus.why], [1, ['Service Mode Plus'], ['Service Mode Plus']], JSON.stringify(plus));
    assert.match(plus.title, /technician's laptop with Tesla's Toolbox is or was connected/);
    // (no value on the page carries a mark, so no line explains one, also with a value from the Tesla API)
    assert.equal(plus.marked, false);
    const oldPlus = await look({ on: true, old: 22 * 60000 }, { viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true }, { on: true, old: 22 * 60000 });
    assert.match(oldPlus.tag, /^Service Mode Plus· 2[2-4] min ago$/);
    assert.ok(oldPlus.inside && oldPlus.over <= 0 && oldPlus.name1 < 50, JSON.stringify(oldPlus));
    // plain service mode with plus off or not sent; service mode off: no tag, whatever plus says
    assert.equal((await look({ on: true, old: 1000 }, {}, { on: false, old: 1000 })).tag, 'Service mode');
    assert.equal((await look({ on: true, old: 1000 }, {}, null)).tag, 'Service mode');
    assert.equal((await look({ on: false, old: 1000 }, {}, { on: true, old: 1000 })).tag, null);
    // the Tesla API's word alone
    assert.equal((await look(null, {}, { on: true, old: 1000 })).tag, 'Service Mode Plus');
  } finally { await browser.close(); child.kill('SIGTERM'); }
});
