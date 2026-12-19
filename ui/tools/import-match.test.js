// The Import page's matching of cars, in Chromium on the dev API server with its requests held by the test:
//   - two matches chosen quickly go one after the other, both stay as chosen meanwhile, and Start waits for both;
//   - a match the server refuses goes back to what it was, and the one behind it is still sent;
//   - while a start is under way no match can be chosen; a start that failed can be tried again.
// Run: node --test ui/tools/import-match.test.js. Skipped when Playwright is not installed.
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

function devServer() {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'),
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

// a promise and what keeps it: a request is held until the test lets it go
const gate = () => { let open; const held = new Promise((r) => { open = r; }); return { held, open }; };
// an answer of the server that is an error
const refusal = (status, error) => ({ status, contentType: 'application/json', body: JSON.stringify({ error }) });
const CARS = /\/api\/v1\/imports\/[^/]+\/cars$/;
const START = /\/api\/v1\/imports\/[^/]+\/start$/;
const enabled = (page, sel) => page.waitForFunction((s) => document.querySelector(s)?.disabled === false, sel, { timeout: 10000 });
const START_BTN = '.im-actions .btn--primary';

/** Runs `body({ page, roadster, atlas, start, matches })` on the Import page with a checked backup of two cars:
 *  "Atlas", matched by its VIN prefix, and "Old Roadster", not matched yet. No error of the page is let through. */
async function withChecked(body) {
  const browser = await playwright.chromium.launch();
  try {
    const server = await devServer();
    try {
      const page = await (await browser.newContext({ viewport: { width: 1440, height: 900 } })).newPage();
      const errors = [];
      page.on('pageerror', (e) => errors.push(e.message));
      const open = async (query) => {
        await page.goto(`${server.origin}/settings/import${query}`);
        await page.waitForFunction(() => document.documentElement.dataset.ready === 'import', null, { timeout: 30000 });
      };
      await open('');
      const sent = page.waitForResponse(async (r) => r.request().method() === 'PATCH' && r.ok() && (await r.json()).status === 'checking', { timeout: 20000 }).then((r) => r.json());
      await page.setInputFiles('.im-file-input', { name: 'made-up-backup.sql', mimeType: 'application/sql', buffer: Buffer.alloc(2000, '-- made up\n') });
      const { id } = await sent;
      // the check ends on the server's clock
      const moved = await page.context().request.post(`${server.origin}/__dev/advance-clock`, { data: { ms: 7000 } });
      assert.equal(moved.status(), 200, await moved.text());
      await open(`?import=${id}`);
      const goes = (name) => page.getByLabel(`Where ${name}'s history goes`, { exact: true });
      await goes('Old Roadster').waitFor({ timeout: 10000 });
      // what the server has, read past the page; a request the page sent before this one is seen by the test first
      const matches = () => page.evaluate(async (i) => {
        const r = await (await fetch(`/api/v1/imports/${i}/cars`)).json();
        return Object.fromEntries(r.items.map((c) => [c.name, c.match]));
      }, id);
      await body({ page, roadster: goes('Old Roadster'), atlas: goes('Atlas'), start: page.locator(START_BTN), matches });
      assert.deepEqual(errors, []);
    } finally { await server.stop(); }
  } finally { await browser.close(); }
}

/** The matches the page sends, in order; the n-th waits for `gates[n]`, then `answer(n)` (or the server) answers. */
async function holdMatches(page, gates, answer = () => null) {
  const puts = [], asked = gates.map(() => gate());
  await page.route(CARS, async (route) => {
    if (route.request().method() !== 'PUT') return route.continue();
    const n = puts.length;
    puts.push(route.request().postDataJSON().items.map((x) => x.match).join());
    asked[n]?.open();
    await gates[n]?.held;
    const own = answer(n);
    return own ? route.fulfill(own) : route.continue();
  });
  return { puts, asked };
}

test('two matches chosen quickly go one after the other, and Start waits for both', { skip, timeout: 120000 }, async () => {
  await withChecked(async ({ page, roadster, atlas, start, matches }) => {
    const gates = [gate(), gate()];
    const { puts, asked } = await holdMatches(page, gates);
    await roadster.selectOption('new');
    await atlas.selectOption('leave_out');
    await asked[0].held;
    const before = await matches();
    assert.equal(before['Old Roadster'], null, 'the first is still on its way');
    assert.deepEqual(puts, ['new'], 'the second waits for the first one\'s answer');
    assert.ok(await start.isDisabled());

    gates[0].open();
    await asked[1].held;
    // every car has a match now, as the server last said, but one choice is not answered yet
    assert.deepEqual(puts, ['new', 'leave_out']);
    assert.equal((await matches())['Old Roadster'], 'new');
    assert.ok(await start.isDisabled(), 'Start waits for the second match');
    assert.match(await page.locator('.im-why').innerText(), /Saving where the cars go/);
    assert.equal(await roadster.inputValue(), 'new');
    assert.equal(await atlas.inputValue(), 'leave_out', 'the choice on its way stays as chosen');

    gates[1].open();
    await enabled(page, START_BTN);
    assert.deepEqual(await matches(), { Atlas: 'leave_out', 'Old Roadster': 'new' });
    assert.equal(await atlas.inputValue(), 'leave_out');
  });
});

test('a refused match goes back to what it was, and the one behind it is still sent', { skip, timeout: 120000 }, async () => {
  await withChecked(async ({ page, roadster, atlas, start, matches }) => {
    const was = await atlas.inputValue();
    const first = gate();
    const { puts, asked } = await holdMatches(page, [first], (n) => (n === 0 ? refusal(500, { code: 'internal', message: 'Made up' }) : null));
    await atlas.selectOption('leave_out');
    await roadster.selectOption('new');
    await asked[0].held;
    await matches();
    assert.deepEqual(puts, ['leave_out'], 'the second waits for the first one\'s answer');
    assert.ok(await start.isDisabled());
    first.open();
    await enabled(page, START_BTN);
    assert.deepEqual(puts, ['leave_out', 'new']);
    assert.equal(await atlas.inputValue(), was);
    assert.equal(await roadster.inputValue(), 'new');
    assert.deepEqual(await matches(), { Atlas: was, 'Old Roadster': 'new' });
  });
});

test('no match can be chosen while a start is under way, and a failed start can be tried again', { skip, timeout: 120000 }, async () => {
  await withChecked(async ({ page, roadster, atlas, start }) => {
    await roadster.selectOption('new');
    await enabled(page, START_BTN);
    const asked = gate(), held = gate();
    await page.route(START, async (route) => { asked.open(); await held.held; await route.fulfill(refusal(500, { code: 'internal', message: 'Made up' })); });
    await start.click();
    await asked.held;
    assert.ok(await start.isDisabled());
    assert.ok(await atlas.isDisabled(), 'a match now would come after the start');
    held.open();
    await enabled(page, START_BTN);
    await enabled(page, 'select.im-select');
    assert.ok(await page.locator('.im-err:visible').count(), 'it says why');
  });
});
