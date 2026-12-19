// First set-up (/setup): giving up a move whose old server was asked to finish and doesn't answer, in Chromium on a
// fresh dev API server (its made-up old server `lost.example`). The button is busy while the server asks the old one;
// the refusal shows the server's own words and a choice of its own, "Remove the copy anyway", that says it can delete
// the only copy: nothing is removed without it. A move that finished meanwhile shows the server's own words too.
// Run: node --test ui/tools/setup-give-up.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn, execFileSync } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

function devServer(args = []) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'),
      '--port', '0', '--freeze-clock', ...args], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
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

/** A move code the dev server takes (its check is the crate's). */
function moveCode() {
  return execFileSync('python3', ['-c', 'from mockapi.resources.moving import make_move_code; print(make_move_code()[0])'],
    { cwd: path.join(UI_DIR, 'devserver') }).toString().trim();
}
// a promise and what keeps it: a request is held until the test lets it go
const gate = () => { let open; const held = new Promise((r) => { open = r; }); return { held, open }; };

test('the only copy of a move is removed only when that is chosen by itself', { skip: !playwright && 'Playwright is not installed', timeout: 120000 }, async () => {
  const browser = await playwright.chromium.launch();
  try {
    const server = await devServer(['--fresh']);
    try {
      const page = await (await browser.newContext({ viewport: { width: 1440, height: 900 } })).newPage();
      const errors = [];
      page.on('pageerror', (e) => errors.push(e.message));
      await page.goto(`${server.origin}/setup`);
      await page.fill('main input[name=setup_code]', 'SETUP-DEV-0000');
      await page.click('main button[type=submit]');
      const choices = page.locator('main h1', { hasText: 'How should this server start?' });
      await choices.waitFor({ timeout: 15000 });

      await page.locator('main button.su-choice', { hasText: 'Move here' }).click();
      await page.fill('main input[name=from]', 'lost.example');
      await page.fill('main input[name=code]', moveCode());
      await page.click('main button[type=submit]');
      await page.locator('main h1', { hasText: 'Moving here' }).waitFor({ timeout: 10000 });
      const moved = await page.request.post(`${server.origin}/__dev/advance-clock`, { data: { ms: 10000 } });
      assert.equal(moved.status(), 200);
      await page.locator('.su-jobstate', { hasText: 'was asked to finish the move' }).waitFor({ timeout: 10000 });

      // each DELETE of the page: what it asked, held or answered by the test when it wants to
      const asked = [];
      let hold = null, answer = null;
      await page.route(/\/api\/v1\/setup\/job(\?|$)/, async (route) => {
        if (route.request().method() !== 'DELETE') { await route.continue(); return; }
        asked.push(new URL(route.request().url()).search);
        if (hold) { hold.asked.open(); await hold.go.held; }
        if (answer) await route.fulfill(answer); else await route.continue();
      });
      const giveUp = async () => {
        await page.locator('main button', { hasText: 'Give up the move' }).click();
        await page.locator('dialog[open] button', { hasText: 'Give it up' }).click();
      };
      const anyway = page.locator('dialog[open]', { hasText: 'Remove the copy anyway?' });

      // the old server is being asked: the button says so and takes no second press
      hold = { asked: gate(), go: gate() };
      await giveUp();
      await hold.asked.held;
      const busy = page.locator('main .su-jobacts button[aria-busy="true"]');
      await busy.waitFor({ timeout: 10000 });
      assert.ok(await busy.isDisabled());
      assert.match(await busy.innerText(), /Asking the old server/);
      hold.go.open();
      hold = null;

      // kept: the server's own words, and a warning of its own
      await anyway.waitFor({ timeout: 10000 });
      const words = await anyway.innerText();
      assert.match(words, /The old server at lost\.example\S* was asked to finish the move and doesn't answer now/);
      assert.match(words, /can delete the only copy/);
      await anyway.locator('button', { hasText: 'Keep the copy' }).click();
      await anyway.waitFor({ state: 'detached' });
      assert.deepEqual(asked, [''], 'nothing is removed without the second choice');
      assert.ok(await page.locator('main button', { hasText: 'Give up the move' }).isEnabled());

      // it finished meanwhile: what the server says, not a guess
      answer = { status: 409, contentType: 'application/json', body: JSON.stringify({ error: { code: 'finished', message: 'the old server has handed its data over already (made up)' } }) };
      await giveUp();
      await page.locator('.flash-note', { hasText: 'The old server has handed its data over already (made up).' }).waitFor({ timeout: 10000 });
      assert.equal(await anyway.count(), 0);
      answer = null;

      await giveUp();
      await anyway.locator('button', { hasText: 'Remove the copy anyway' }).click();
      await choices.waitFor({ timeout: 10000 });
      assert.deepEqual(asked, ['', '', '', '?anyway=true']);
      assert.deepEqual(errors, []);
    } finally { await server.stop(); }
  } finally { await browser.close(); }
});
