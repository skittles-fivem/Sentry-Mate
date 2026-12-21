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

async function look(scene, phone = false) {
  const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'), '--port', '0', '--link', scene], { cwd: path.dirname(UI_DIR), stdio: ['ignore', 'pipe', 'ignore'] });
  const browser = await playwright.chromium.launch();
  try {
    const origin = await new Promise((resolve, reject) => {
      let out = '';
      const timer = setTimeout(() => reject(new Error('no dev server in 60 s')), 60000);
      child.stdout.on('data', (d) => { out += d; const m = /listening on (http:\/\/\S+?)\/?\s/.exec(out); if (m) { clearTimeout(timer); resolve(m[1]); } });
    });
    const context = await browser.newContext(phone ? { viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true } : { viewport: { width: 1440, height: 900 } });
    const page = await context.newPage();
    const read = page.waitForResponse((r) => /\/cars\/c1\/link(\?|$)/.test(r.url()));
    await page.goto(`${origin}/cars/c1`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 });
    await read;
    if (scene !== 'none') await page.waitForSelector('.now-link');
    return await page.evaluate(() => {
      const e = document.querySelector('.now-link');
      return { text: e?.textContent.replace(/\s+/g, ' ') ?? null, tag: !!e?.querySelector('.pill'), over: document.documentElement.scrollWidth - innerWidth };
    });
  } finally { await browser.close(); child.kill('SIGTERM'); }
}

test('a good connection in quiet words, a lost one as a tag with its last signal, none for an app that never said', OPTS, async () => {
  const [ok, lost, none] = await Promise.all([look('ok'), look('lost', true), look('none')]);
  assert.match(ok.text, /^SMO: Connected · -\d+ dBm/);
  assert.equal(ok.tag, false);
  assert.match(lost.text, /^SMO: Signal lost \d+ min ago · last -\d+ dBm/);
  assert.ok(lost.tag && lost.over <= 0, JSON.stringify(lost));
  assert.equal(none.text, null);
});
