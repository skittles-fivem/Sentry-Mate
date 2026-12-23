// The tones of a pill (app.css, core/page.js pill): a live, a warm and a danger pill each take their own colour, in both
// themes, never the grey of a state that is not known.
// Run: node --test ui/tools/pill-tones.test.js. Skipped without Playwright.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const OPTS = { skip: !playwright && 'Playwright is not installed', timeout: 120000 };

test('a live, a warm, a danger and an updating pill have their own colours in both themes', OPTS, async () => {
  const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'), '--port', '0'], { cwd: path.dirname(UI_DIR), stdio: ['ignore', 'pipe', 'ignore'] });
  const browser = await playwright.chromium.launch();
  try {
    const origin = await new Promise((resolve, reject) => {
      let out = '';
      const timer = setTimeout(() => reject(new Error('no dev server in 60 s')), 60000);
      child.stdout.on('data', (d) => { out += d; const m = /listening on (http:\/\/\S+?)\/?\s/.exec(out); if (m) { clearTimeout(timer); resolve(m[1]); } });
    });
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    await page.goto(`${origin}/help`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'help', null, { timeout: 30000 });
    for (const theme of ['dark', 'light']) {
      const got = await page.evaluate((name) => {
        const root = document.documentElement;
        root.dataset.theme = name;
        const of = (el, v) => getComputedStyle(el).getPropertyValue(v).trim();
        return ['live', 'warm', 'danger'].map((tone) => {
          const el = document.createElement('span');
          el.className = `pill pill--${tone}`;
          document.body.append(el);
          const r = { tone, dot: of(el, '--dot'), want: of(root, `--${tone}`), unknown: of(root, '--st-unknown') };
          el.remove();
          return r;
        });
      }, theme);
      for (const g of got) {
        assert.ok(g.want && g.unknown, `${theme}: ${JSON.stringify(g)}`);
        assert.equal(g.dot, g.want, `${theme}: ${g.tone}`);
        assert.notEqual(g.dot, g.unknown, `${theme}: ${g.tone}`);
      }
    }
    // the Overview's and the car list's Updating tag: the theme's blue, not the Parked pill's beside it, nor service mode's
    for (const theme of ['dark', 'light']) {
      const got = await page.evaluate((name) => {
        document.documentElement.dataset.theme = name;
        const el = document.createElement('span');
        el.className = 'pill pill--updating';
        document.body.append(el);
        const of = (e, v) => getComputedStyle(e).getPropertyValue(v).trim(), root = document.documentElement;
        const r = { dot: of(el, '--dot'), snow: of(root, '--snow'), parked: of(root, '--st-parked'), danger: of(root, '--danger') };
        el.remove();
        return r;
      }, theme);
      assert.ok(got.snow && got.dot === got.snow, `${theme}: ${JSON.stringify(got)}`);
      assert.ok(got.dot !== got.parked && got.dot !== got.danger, `${theme}: ${JSON.stringify(got)}`);
    }
  } finally { await browser.close(); child.kill('SIGTERM'); }
});
