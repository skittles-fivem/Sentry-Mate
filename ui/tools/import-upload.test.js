// The Import page's upload, in Chromium on the dev API server with its requests held or broken by the test:
//   - Pause says "Pausing" until the chunk under way is answered, then the panel offers "Go on", which sends the rest;
//   - an upload whose connection broke shows the file chooser at once, also when the import cannot be read, and
//     choosing the file again finishes it;
//   - a TeslaFi import of several files lists each with its rows read, used and skipped; one file gets no such list;
//   - one wrong file among several is told from an upload with no TeslaFi data at all;
//   - a TeslaFi import starts in any time zone the browser knows, also one its list has under another name.
//   - leaving the page while a file is sent is asked about first, and not once it is there;
//   - the note under Progress says whether the page is needed, in each state of an import.
// Run: node --test ui/tools/import-upload.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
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
// a write or a read of the API past the page: another browser tab
const api = (page, method, url, body) => page.evaluate(async ([m, u, b]) => {
  const r = await fetch(`/api/v1/${u}`, { method: m, headers: { 'X-Sentry-Mate': '1', 'Content-Type': 'application/json' }, body: b ? JSON.stringify(b) : undefined });
  return { status: r.status, body: await r.json().catch(() => null) };
}, [method, url, body]);
// a promise and what keeps it: a request is held until the test lets it go
const gate = () => { let open; const held = new Promise((r) => { open = r; }); return { held, open }; };

const PATCHED = /\/api\/v1\/imports\/[^/]+(\/files\/\d+)?$/;
const CHUNK = 1024 * 1024 - 1024;
const backup = { name: 'made-up-backup.sql', mimeType: 'application/sql', buffer: Buffer.alloc(2 * CHUNK + 100, '-- made up\n') };
const month = (name) => ({ name, mimeType: 'text/csv', buffer: fs.readFileSync(path.join(UI_DIR, 'devserver', 'mockapi', 'data', 'TeslaFi32023.csv')) });

const openImport = async (page, origin, query = '') => {
  await page.goto(`${origin}/settings/import${query}`);
  await isReady(page, 'import');
};
// the answer to the last chunk: the server has every file and checks them
const allSent = (page) => page.waitForResponse(async (r) => r.request().method() === 'PATCH' && PATCHED.test(r.url()) && r.ok() && (await r.json()).status === 'checking', { timeout: 20000 }).then((r) => r.json());
const offsets = (page) => {
  const out = [];
  page.on('request', (r) => { if (r.method() === 'PATCH' && PATCHED.test(r.url())) out.push(Number(r.headers()['upload-offset'])); });
  return out;
};

test('with no import yet the page names every kind of file it takes', { skip, timeout: 120000 }, async () => {
  await withPage([], async ({ origin, page }) => {
    // a server with no import made yet
    await page.route((u) => u.pathname === '/api/v1/imports', (route) => route.fulfill({ json: { items: [], next: null } }));
    await openImport(page, origin);
    const text = await page.locator('main .panel', { hasText: 'No import yet' }).first().innerText();
    for (const kind of [/TeslaMate backup/, /TeslaFi.s data download/, /CAN export/]) assert.match(text, kind);
    assert.match(text, /CAN export.s import goes on by itself[\s\S]*TeslaFi import waits for you to start it again/);
  });
});

test('Pause, then Go on, finishes an upload without the page loaded again', { skip, timeout: 120000 }, async () => {
  await withPage([], async ({ origin, page }) => {
    await openImport(page, origin);
    const sent = offsets(page);
    const first = gate(), asked = gate();
    let n = 0;
    await page.route(PATCHED, async (route) => {
      if (route.request().method() === 'PATCH' && n++ === 0) { asked.open(); await first.held; }
      await route.continue();
    });
    await page.setInputFiles('.im-file-input', backup);
    await asked.held;
    const panel = page.locator('.im-upload');
    await panel.getByRole('button', { name: 'Pause', exact: true }).click();
    assert.ok(await panel.getByRole('button', { name: 'Pausing' }).isDisabled(), 'pressed: it waits for the chunk under way');
    first.open();
    const on = panel.getByRole('button', { name: 'Go on' });
    await on.waitFor({ timeout: 10000 });
    assert.deepEqual(sent, [0], 'nothing more is sent while paused');
    const done = allSent(page);
    await on.click();
    await done;
    assert.deepEqual(sent, [0, CHUNK, 2 * CHUNK], 'it goes on from where it was');
    await page.waitForFunction(() => !/Pause|Go on/.test(document.querySelector('.im-upload').textContent), null, { timeout: 10000 });
  });
});

test('an upload whose connection broke shows the file chooser, and the file chosen again finishes it', { skip, timeout: 120000 }, async () => {
  await withPage([], async ({ origin, page }) => {
    await openImport(page, origin);
    const sent = offsets(page);
    // neither a chunk nor a read of the import gets through
    const cut = (route) => (route.request().method() === 'POST' ? route.continue() : route.abort('connectionreset'));
    await page.route(PATCHED, cut);
    await page.setInputFiles('.im-file-input', backup);
    await page.locator('.im-upload .im-resume .im-drop').waitFor({ timeout: 15000 });
    assert.deepEqual(sent, [0, 0, 0, 0], 'the chunk and its three tries');
    assert.match(await page.locator('.im-upload .im-err').first().innerText(), /Choose the file again to go on from there/);
    await page.unroute(PATCHED, cut);
    const done = allSent(page);
    await page.setInputFiles('.im-file-input', backup);
    await done;
  });
});

test('a time zone the server knows by a name the list lacks is sent, and what is none is not', { skip, timeout: 120000 }, async () => {
  await withPage([], async ({ origin, page }) => {
    await openImport(page, origin);
    const done = allSent(page);
    await page.setInputFiles('.im-file-input', [month('TeslaFi12026.csv')]);
    const { id } = await done;
    const moved = await page.context().request.post(`${origin}/__dev/advance-clock`, { data: { ms: 7000 } });
    assert.equal(moved.status(), 200, await moved.text());
    const { body } = await api(page, 'GET', `imports/${id}/cars`);
    const put = await api(page, 'PUT', `imports/${id}/cars`, { items: body.items.map((c) => ({ tm_car: c.tm_car, match: 'new' })) });
    assert.equal(put.status, 200, JSON.stringify(put.body));
    await openImport(page, origin, `?import=${id}`);
    const started = [];
    await page.route(/\/api\/v1\/imports\/[^/]+\/start$/, async (route) => {
      started.push(route.request().postDataJSON());
      await route.fulfill({ status: 500, contentType: 'application/json', body: JSON.stringify({ error: { code: 'internal', message: 'Made up' } }) });
    });
    const go = page.locator('.im-actions .btn--primary'), zone = page.locator('#im-tf-zone');
    await zone.fill('Nowhere/Made-up');
    await go.click();
    await page.locator('#im-tf-err:visible').waitFor({ timeout: 10000 });
    assert.deepEqual(started, []);
    // two names browsers leave out of their own list
    for (const z of ['Asia/Kolkata', 'Etc/UTC']) {
      await zone.fill(z);
      const asked = page.waitForRequest((r) => /\/start$/.test(r.url()), { timeout: 10000 });
      await go.click();
      await asked;
      await page.locator('.im-err:visible').waitFor({ timeout: 10000 });
      assert.equal(started.at(-1).time_zone, z);
      await page.waitForFunction(() => document.querySelector('.im-actions .btn--primary')?.disabled === false, null, { timeout: 10000 });
    }
  });
});

test('the note under Progress says whether the page may be left, in each state of an import', { skip, timeout: 120000 }, async () => {
  await withPage([], async ({ origin, page }) => {
    await openImport(page, origin);
    // (a finished import, whose report is whole: any state can be put on it)
    const { id } = (await api(page, 'GET', 'imports')).body.items.find((j) => j.status === 'done');
    let status = null;
    // (no live updates: they bring the dev server's own states over the one put in here)
    await page.route('**/api/v1/events*', (route) => route.abort());
    await page.route(/\/api\/v1\/imports(\/[^/?]+)?(\?|$)/, async (route) => {
      if (route.request().method() !== 'GET') return route.continue();
      const headers = { ...route.request().headers() };
      delete headers['if-none-match'];
      const r = await route.fetch({ headers });
      const body = await r.json();
      for (const j of body.items || [body]) if (j.id === id) Object.assign(j, { status, error: null });
      await route.fulfill({ response: r, json: body });
    });
    for (const [s, first] of [['uploading', /^Keep this page open until the upload is done\. After that it is safe to leave\. If the server restarts/],
      ['checking', /^Safe to leave: you can close this page or the browser while it runs\. If the server restarts/],
      ['ready', /^Safe to leave: you can close this page/], ['importing', /^Safe to leave: you can close this page/],
      ['done', /^If the server restarts/], ['failed', /^If the server restarts/]]) {
      status = s;
      await openImport(page, origin, `?import=${id}`);
      const note = page.locator('.im-restart').first();
      await note.waitFor({ timeout: 10000 });
      assert.match((await note.innerText()).trim(), first, s);
      assert.match(await note.innerText(), /So nothing is stored twice\./, s);
    }
  });
});

const FILES = 'table[aria-label="Rows read, used and skipped per uploaded file"]';
test('a TeslaFi import of several files lists what each gave, and one wrong file among them is named as that', { skip, timeout: 120000 }, async () => {
  await withPage([], async ({ origin, page }) => {
    // uploads the files on the page, lets the check end on the server's clock and opens the import again
    const checked = async (files, status) => {
      await openImport(page, origin);
      const done = allSent(page);
      await page.setInputFiles('.im-file-input', files);
      const { id } = await done;
      const moved = await page.context().request.post(`${origin}/__dev/advance-clock`, { data: { ms: 7000 } });
      assert.equal(moved.status(), 200, await moved.text());
      assert.equal((await api(page, 'GET', `imports/${id}`)).body.status, status);
      await openImport(page, origin, `?import=${id}`);
      return id;
    };
    const two = await checked([month('TeslaFi12026.csv'), month('TeslaFi22026.csv')], 'ready');
    await page.locator(FILES).waitFor({ timeout: 10000 });
    const rows = await page.locator(`${FILES} tbody tr`).allInnerTexts();
    assert.equal(rows.length, 2, rows.join(' | '));
    assert.match(rows[0], /TeslaFi12026\.csv/);
    assert.match(rows[1], /TeslaFi22026\.csv/);
    for (const r of rows) assert.match(r.replace(/TeslaFi\d+\.csv/, ''), /[1-9]/, 'with its rows');
    assert.equal((await api(page, 'DELETE', `imports/${two}`)).status, 200);

    const one = await checked([month('TeslaFi32026.csv')], 'ready');
    await page.locator('.im-report-panel', { hasText: 'Polls read' }).waitFor({ timeout: 10000 });
    assert.equal(await page.locator(FILES).isVisible(), false, 'one file: no list of files');
    // checked, not imported: nothing is said to be in already, and a TeslaFi file is not called a backup
    assert.doesNotMatch(await page.locator('.im-report-panel').innerText(), /every other (poll|row) is in/);
    assert.equal(await page.locator('main th', { hasText: 'In the backup' }).count(), 0);
    // the one shown is marked under its name, whatever stands above it on this window
    const mark = page.locator('table[aria-label="Every import, newest first"] .tag', { hasText: 'chosen' });
    assert.equal(await mark.count(), 1);
    // (what a row has is looked for inside the row: a selector that begins at the table finds nothing there)
    const name = page.locator('table[aria-label="Every import, newest first"] tr', { has: page.locator('.tag', { hasText: 'chosen' }) }).locator('.im-name');
    assert.ok((await mark.boundingBox()).y > (await name.boundingBox()).y, 'on its own line');
    assert.equal((await api(page, 'DELETE', `imports/${one}`)).status, 200);

    // one of two files is not TeslaFi's
    const bad = await checked([month('TeslaFi42026.csv'), { name: 'notes.csv', mimeType: 'text/csv', buffer: Buffer.from('a,b\n1,2\n') }], 'failed');
    const why = page.locator('.im-fail');
    assert.match(await why.innerText(), /one of them is not a TeslaFi export[\s\S]*notes\.csv/);
    // it says what the button beside it says
    assert.match(await why.innerText(), /Remove it from the list/);
    assert.doesNotMatch(await page.locator('.im-upload').innerText(), /discard/i);
    assert.equal(await page.locator('.im-upload').getByRole('button', { name: 'Remove from list' }).count(), 1);
    // and so does the question it asks
    await page.locator('.im-upload').getByRole('button', { name: 'Remove from list' }).click();
    const ask = page.locator('dialog[open]');
    assert.match(await ask.innerText(), /from the list of imports\? Nothing from it was stored\./);
    assert.doesNotMatch(await ask.innerText(), /discard/i);
    await page.keyboard.press('Escape');
    await ask.waitFor({ state: 'detached', timeout: 5000 });
    assert.doesNotMatch(await why.innerText(), /No TeslaFi data is in this upload/);
    // the same end of an upload of one file (rewritten on its way to the page): nothing of TeslaFi's is in it
    // (no live updates: they bring the dev server's own values over the ones put in here)
    await page.route('**/api/v1/events*', (route) => route.abort());
    await page.route(/\/api\/v1\/imports(\/[^/?]+)?(\?|$)/, async (route) => {
      if (route.request().method() !== 'GET') return route.continue();
      const headers = { ...route.request().headers() };
      delete headers['if-none-match'];
      const r = await route.fetch({ headers });
      const body = await r.json();
      for (const j of body.items || [body]) if (j.id === bad) j.files = j.files.slice(0, 1);
      await route.fulfill({ response: r, json: body });
    });
    await openImport(page, origin, `?import=${bad}`);
    // (a page opened before may be shown first from its kept answers, then from the new ones)
    await why.filter({ hasText: 'No TeslaFi data is in this upload' }).waitFor({ timeout: 10000 });
    assert.doesNotMatch(await why.innerText(), /one of them is not a TeslaFi export/);
  });
});

test('leaving while a file is sent is asked about first, and not once every file is there', { skip, timeout: 120000 }, async () => {
  await withPage([], async ({ origin, page }) => {
    await openImport(page, origin);
    const first = gate(), asked = gate();
    let n = 0;
    await page.route(PATCHED, async (route) => {
      if (route.request().method() === 'PATCH' && n++ === 0) { asked.open(); await first.held; }
      await route.continue();
    });
    await page.setInputFiles('.im-file-input', backup);
    await asked.held;
    assert.match(await page.locator('.im-restart').first().innerText(), /Keep this page open until the upload is done\. After that it is safe to leave\./);
    // a link of the page: the page asks, and Cancel stays
    const away = page.locator('.sidebar a[href="/places"]').first();
    await away.click();
    const ask = page.locator('dialog[open]');
    assert.match(await ask.innerText(), /The upload stops if you leave\. Leave\?/);
    await ask.getByRole('button', { name: 'Cancel' }).click();
    await ask.waitFor({ state: 'detached', timeout: 5000 });
    assert.equal(new URL(page.url()).pathname, '/settings/import');
    // a load of another page: the browser asks
    const kinds = [];
    page.once('dialog', (d) => { kinds.push(d.type()); d.dismiss().catch(() => {}); });
    await page.evaluate(() => { setTimeout(() => location.reload(), 0); });
    for (let i = 0; i < 40 && !kinds.length; i++) await page.waitForTimeout(100);
    assert.deepEqual(kinds, ['beforeunload']);

    const done = allSent(page);
    first.open();
    await done;
    await page.waitForFunction(() => !/Pause|Go on/.test(document.querySelector('.im-upload').textContent), null, { timeout: 10000 });
    await away.click();
    await isReady(page, 'places');
  });
});
