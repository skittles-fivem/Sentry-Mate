// First set-up (/setup): giving up a restore while its file uploads, in Chromium on a fresh dev API server with the
// chunk under way held by the test: the three choices stay when that chunk is refused later, and no "The upload
// stopped" shows; a give-up the server could not do shows the form that carries the upload on. A restore whose switch
// the server refused shows the Switching step as the one that is stuck.
// Run: node --test ui/tools/setup-restore.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const skip = !playwright && 'Playwright is not installed';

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

/** Runs `body({ origin, page })` on a fresh page of a dev server; no error of the page is let through. */
async function withPage(args, body) {
  const browser = await playwright.chromium.launch();
  try {
    const server = await devServer(args);
    try {
      const page = await (await browser.newContext({ viewport: { width: 1440, height: 900 } })).newPage();
      const errors = [];
      page.on('pageerror', (e) => errors.push(e.message));
      await body({ origin: server.origin, page });
      assert.deepEqual(errors, []);
    } finally { await server.stop(); }
  } finally { await browser.close(); }
}
const isReady = (page, id) => page.waitForFunction((want) => document.documentElement.dataset.ready === want, id, { timeout: 30000 });
// a promise and what keeps it: a request is held until the test lets it go
const gate = () => { let open; const held = new Promise((r) => { open = r; }); return { held, open }; };

// the dev server's made-up export format and recovery key (ui/devserver/mockapi/resources/moving.py)
const EXPORT = { name: 'made-up.smexport', mimeType: 'application/octet-stream', buffer: Buffer.concat([Buffer.from('SENTRY-MATE-EXPORT dev\n'), Buffer.alloc(2000, 7)]) };
const KEY = `SMRK-DEVK-EY00${'-0000'.repeat(11)}`;

test('a restore given up while it uploads ends at the three choices', { skip, timeout: 120000 }, async () => {
  await withPage(['--fresh'], async ({ origin, page }) => {
    await page.goto(`${origin}/setup`);
    await page.fill('main input[name=setup_code]', 'SETUP-DEV-0000');
    await page.click('main button[type=submit]');
    const choices = page.locator('main h1', { hasText: 'How should this server start?' });
    await choices.waitFor({ timeout: 15000 });

    let hold = null, refuse = false;
    await page.route(/\/api\/v1\/setup\/(restore|job)$/, async (route) => {
      const method = route.request().method();
      if (method === 'DELETE' && refuse) {
        await route.fulfill({ status: 500, contentType: 'application/json', body: JSON.stringify({ error: { code: 'internal', message: 'Made up.' } }) });
        return;
      }
      if (method === 'PATCH') { hold.asked.open(); await hold.go.held; }
      await route.continue();
    });
    // starts the restore and gives it up with its only chunk still on its way
    const startAndGiveUp = async () => {
      hold = { asked: gate(), go: gate() };
      await page.locator('main button.su-choice', { hasText: 'Restore from an export file' }).click();
      await page.setInputFiles('main .su-file-input', EXPORT);
      await page.fill('main input[name=recovery_key]', KEY);
      await page.click('main button[type=submit]');
      await hold.asked.held;
      await page.locator('main button', { hasText: 'Give up the restore' }).click();
      await page.locator('dialog[open] button', { hasText: 'Give it up' }).click();
    };

    await startAndGiveUp();
    await choices.waitFor({ timeout: 10000 });
    const late = page.waitForResponse((r) => r.request().method() === 'PATCH');
    hold.go.open();
    assert.equal((await late).status(), 404, 'the chunk is refused: no restore is under way');
    await (await late).finished();
    await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));
    assert.ok(await choices.isVisible(), 'the three choices stay');
    assert.doesNotMatch(await page.evaluate(() => document.body.innerText), /The upload stopped/);

    // the server could not give it up: the restore is still there, and the page offers to carry it on
    refuse = true;
    await startAndGiveUp();
    await page.locator('main h1', { hasText: 'Carry on with the upload' }).waitFor({ timeout: 10000 });
    const kept = page.waitForResponse((r) => r.request().method() === 'PATCH');
    hold.go.open();
    await (await kept).finished();
  });
});

test('a restore that waits for its switch marks that step', { skip, timeout: 120000 }, async () => {
  await withPage(['--fresh'], async ({ origin, page }) => {
    const job = {
      id: 'r1', kind: 'restore', state: 'stopped', started_ms: 1780000000000, from: null, file_name: EXPORT.name, size: 2023, received: 2023,
      progress: null, problem: { code: 'switch_refused', message: 'The file is checked, but this server could not switch to its data (made up).', retry_ms: null },
      result: null, skipped: [], log: [], export_kind: null,
    };
    await page.route(/\/api\/v1\/setup\/claim$/, async (route) => {
      const res = await route.fetch();
      await route.fulfill({ response: res, json: { ...await res.json(), job } });
    });
    await page.route(/\/api\/v1\/setup\/job$/, (route) => route.fulfill({ json: job }));
    await page.goto(`${origin}/setup`);
    await page.fill('main input[name=setup_code]', 'SETUP-DEV-0000');
    await page.click('main button[type=submit]');
    const stuck = page.locator('main .su-step--stuck');
    await stuck.waitFor({ timeout: 15000 });
    assert.match(await stuck.innerText(), /Switching/i);
    assert.equal(await page.locator('main .su-step--done').count(), 2, 'uploaded and checked');
    assert.match(await page.locator('main .su-jobstate').innerText(), /could not switch to its data/);
    assert.ok(await page.locator('main button', { hasText: 'Give up the restore' }).isVisible());
  });
});
