// The Import page's report of a TeslaFi file in every built-in pack, in Chromium on the dev API server: "Rows per
// car" says for each car what its own figures say (report.cars[].tables.positions). The same file a second time
// stores nothing (every poll already imported), and the car's row says so: 0 to import and every poll skipped,
// never "all imported, none skipped".
// A CAN export's import says how it runs and ends: one under way (`--can-import running`) what it does now, the logs it
// stored and that it went on after a restart, and, left open while it makes no progress (no event comes: nothing in it
// changes), that it made none once 5 minutes went by; one done after a restart that it resumed; one the watchdog
// stopped that it made no progress for 20 minutes; the one done also how big the uploaded file is that is kept, that its
// logs are in the history and that the refused ones are only in that file, as does the question before it is removed;
// one the server could not start again after a restart that it could not, never that it resumed; the list of imports says each in short; on a 390 px phone nothing runs off the side.
// None of these endings blames the file: the page says to import the same file again, never to "upload a good file",
// and for a TeslaMate import left unfinished (its job rewritten in the browser) never that nothing was stored; a CAN
// export left unfinished after its check says to wait for the import that took its place and that any logs it stored
// stay, never that its logs were stored. Also
// rewritten: a checked TeslaMate import the server could not store (`store_failed`) says what it stored stays and to
// import the same file again; a CAN export whose check failed (`unreadable`) says nothing was stored, never that its
// logs stay. One finishing (also rewritten) keeps its two counts apart.
// Run: node --test ui/tools/import-report.test.js. Skipped when Playwright is not installed. Takes about 40 s: the
// dev server's check and import take their seconds.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const crypto = require('crypto');
const { spawn } = require('child_process');

const { BUILTIN_PACKS } = require('./builtin-packs');
const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

function devServer(pack, args = []) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', pack),
      '--port', '0', ...args], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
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

// the dev server's made-up TeslaFi month
const FILE = fs.readFileSync(path.join(UI_DIR, 'devserver', 'mockapi', 'data', 'TeslaFi32023.csv'));
const SHA = crypto.createHash('sha256').update(FILE).digest('hex');

for (const pack of BUILTIN_PACKS) {
  test(`${pack}: a TeslaFi file imported again shows its car with nothing to import and every poll skipped`, { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
    const server = await devServer(pack);
    const browser = await playwright.chromium.launch();
    try {
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: 'block' });
      const page = await context.newPage();
      const errors = [];
      page.on('pageerror', (e) => errors.push(e.message));
      await page.goto(`${server.origin}/settings/import`);
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'import', null, { timeout: 30000 });
      // through the API: the file once (checked, matched to a new car, imported), then the same file again (checked)
      const api = (method, url, body, headers = {}) => page.evaluate(async ([m, u, b, hd]) => {
        const bytes = Array.isArray(b) ? new Uint8Array(b) : null;
        const r = await fetch(`/api/v1/${u}`, { method: m, headers: { 'X-Sentry-Mate': '1', ...(bytes ? {} : b ? { 'Content-Type': 'application/json' } : {}), ...hd },
          body: bytes || (b ? JSON.stringify(b) : undefined) });
        return { status: r.status, body: await r.json().catch(() => null) };
      }, [method, url, Buffer.isBuffer(body) ? [...body] : body, headers]);
      const until = async (id, status) => {
        for (let i = 0; i < 120; i++) {
          const j = (await api('GET', `imports/${id}`)).body;
          if (j.status === status) return j;
          assert.notEqual(j.status, 'failed', JSON.stringify(j.error));
          await page.waitForTimeout(500);
        }
        throw new Error(`the import did not reach ${status}`);
      };
      const upload = async (name) => {
        const made = await api('POST', 'imports', { name, bytes_total: FILE.length });
        assert.equal(made.status, 201, JSON.stringify(made.body));
        const sent = await api('PATCH', `imports/${made.body.id}`, FILE, { 'Upload-Offset': '0', 'Upload-Length': String(FILE.length), 'Upload-SHA256': SHA, 'Content-Type': 'application/offset+octet-stream' });
        assert.equal(sent.status, 200, JSON.stringify(sent.body));
        return made.body.id;
      };
      const first = await upload('TeslaFi32023.csv');
      await until(first, 'ready');
      assert.equal((await api('PUT', `imports/${first}/cars`, { items: [{ tm_car: 1, match: 'new' }] })).status, 200);
      assert.equal((await api('POST', `imports/${first}/start`, {})).status, 200);
      await until(first, 'done');
      const second = await upload('again.csv');
      const job = await until(second, 'ready');
      const polls = job.report.rows.read;
      assert.ok(polls > 0 && job.report.rows.used === 0, JSON.stringify(job.report.rows));

      await page.goto(`${server.origin}/settings/import?import=${second}`);
      await page.waitForFunction(() => document.documentElement.dataset.ready === 'import', null, { timeout: 30000 });
      const cells = async () => page.evaluate(() => {
        const table = [...document.querySelectorAll('main table')].find((t) => /Rows read, imported and skipped per imported car/.test(t.getAttribute('aria-label') || t.caption?.textContent || ''));
        if (!table) return null;
        const heads = [...table.querySelectorAll('thead th')].map((th) => th.textContent.trim());
        const row = [...table.querySelectorAll('tbody tr')].find((tr) => /Blue Whale/.test(tr.textContent));
        if (!row) return null;
        const tds = [...row.querySelectorAll('td, th')].map((td) => td.textContent.trim());
        return Object.fromEntries(heads.map((hd, i) => [hd, tds[i]]));
      });
      await page.waitForFunction(() => /Blue Whale/.test(document.querySelector('main')?.textContent || ''), null, { timeout: 15000 });
      let row = null;
      for (let i = 0; i < 20 && !row; i++) { row = await cells(); if (!row) await page.waitForTimeout(250); }
      assert.ok(row, 'the Rows per car table has the made-up car');
      const digits = (t) => (t || '').replace(/[^\d]/g, '');
      assert.equal(digits(row.Read), String(polls), JSON.stringify(row));
      assert.equal(digits(row.Imported), '0', JSON.stringify(row));
      assert.equal(digits(row.Skipped), String(polls), JSON.stringify(row));
      assert.deepEqual(errors, []);
    } finally {
      await browser.close();
      await server.stop();
    }
  });

  test(`${pack}: a CAN import says what it does now, that it resumed after a restart, and that it stopped for no progress`, { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
    const server = await devServer(pack, ['--can-import', 'running', '--freeze-clock']);
    const browser = await playwright.chromium.launch();
    try {
      // the text of the Upload and Progress panels and of the list of imports, spaces made plain, and what runs
      // past the right edge of the page
      const look = async (context, query = '') => {
        const page = await context.newPage();
        const errors = [];
        page.on('pageerror', (e) => errors.push(e.message));
        await page.goto(`${server.origin}/settings/import${query}`);
        await page.waitForFunction(() => document.documentElement.dataset.ready === 'import', null, { timeout: 30000 });
        const got = await page.evaluate(() => {
          const w = document.documentElement.clientWidth;
          const top = document.querySelector('.im-top');
          const wide = [...top.querySelectorAll('*')].filter((x) => x.getBoundingClientRect().right > w + 0.5)
            .map((x) => `${x.tagName.toLowerCase()}.${x.className}: ${(x.textContent || '').slice(0, 40)}`);
          if (document.documentElement.scrollWidth > w) wide.push(`the page is ${document.documentElement.scrollWidth} px wide`);
          const rows = [...top.querySelectorAll('tbody tr')].map((tr) => tr.textContent.replace(/\s+/g, ' '));
          const progress = (top.querySelectorAll(':scope > .im-col')[1]?.textContent || '').replace(/\s+/g, ' ');
          return { text: top.textContent.replace(/\s+/g, ' '), progress, rows, wide };
        });
        await page.close();
        return { ...got, errors };
      };
      const desk = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: 'block' });
      // the one under way, shown first: waiting for the engine, 812 logs stored, resumed once
      const now = await look(desk);
      for (const t of ['can-export-atlas-2026-11.zip', 'Waiting for the server', 'Logs stored', '812', 'Last moved on',
        'Resumed after a restart.', 'skips the logs it stored before', 'It goes on by itself after up to 3 restarts; at the next one it stops.'])
        assert.ok(now.text.includes(t), `${pack}: under way: ${t}: ${now.text.slice(0, 2000)}`);
      assert.ok(!now.text.includes('No progress for'), `${pack}: 40 s without a move is not called out`);
      // an end that is not the file's fault: the same file again, never "upload a good file" or "nothing stored"
      const sameFile = (got, what) => {
        assert.ok(!got.text.includes('upload a good file'), `${pack}: ${what}: not the file's fault: ${got.text.slice(0, 2000)}`);
        assert.ok(!got.text.includes('Nothing from this file was stored'), `${pack}: ${what}: what it stored stays`);
        assert.ok(got.text.includes('upload the same file again to start a new one'), `${pack}: ${what}: the Start line: ${got.text.slice(0, 2000)}`);
      };
      const rowOf = (rows, name) => rows.find((r) => r.includes(name)) || '';
      assert.match(rowOf(now.rows, 'can-export-atlas-2026-09.zip'), /Failed\s*Stopped: no progress/, `${pack}: the list: ${now.rows.join(' | ')}`);
      assert.match(rowOf(now.rows, 'can-export-atlas-2026-08.zip'), /Done\s*Resumed once/, `${pack}: the list`);
      assert.match(rowOf(now.rows, 'can-export-atlas-2026-11.zip'), /Importing\s*Resumed once/, `${pack}: the list`);
      assert.match(rowOf(now.rows, 'can-export-atlas-2026-10.zip'), /Failed\s*Could not go on/, `${pack}: the list`);
      assert.deepEqual(now.errors, []);
      // the one the server could not start again after a restart: `resumes` counts the try, yet it did not resume
      const gone = await look(desk, '?import=im8');
      assert.ok(gone.text.includes('Could not go on after a restart'), `${pack}: could not go on: ${gone.text.slice(0, 2000)}`);
      assert.ok(gone.progress && !gone.progress.includes('Resumed after') && !gone.progress.includes('went on by itself'), `${pack}: could not go on: not resumed: ${gone.progress}`);
      sameFile(gone, 'could not go on');
      assert.deepEqual(gone.errors, []);
      // the one the watchdog stopped
      const stuck = await look(desk, '?import=im6');
      assert.ok(stuck.text.includes('Stopped: no progress for 20 minutes'), `${pack}: stopped: ${stuck.text.slice(0, 2000)}`);
      assert.ok(stuck.text.includes('never holds the one import slot for good'), `${pack}: stopped: why`);
      assert.ok(stuck.progress && !stuck.progress.includes('Waiting for the server') && !stuck.progress.includes('Resumed after'), `${pack}: stopped: not running, not resumed`);
      sameFile(stuck, 'stopped');
      assert.deepEqual(stuck.errors, []);
      // the one done after a restart
      const resumed = await look(desk, '?import=im5');
      assert.ok(resumed.text.includes('Resumed after a restart. It went on by itself and finished.'), `${pack}: resumed: ${resumed.text.slice(0, 2000)}`);
      assert.ok(resumed.progress && !resumed.progress.includes('Logs stored'), `${pack}: resumed: no run figures once done`);
      assert.deepEqual(resumed.errors, []);
      // the uploaded zip it keeps: its size, that its logs are in the history, and what only the zip has
      assert.match(resumed.progress, /The uploaded file \([\d.,]+ [A-Za-z]+\) is kept too, though its logs are stored in the history, until this import is removed from the list\. The 3 logs it refused are only in that file\./,
        `${pack}: the kept file: ${resumed.progress}`);
      const ask = await desk.newPage();
      await ask.goto(`${server.origin}/settings/import?import=im5`);
      await ask.waitForFunction(() => document.documentElement.dataset.ready === 'import', null, { timeout: 30000 });
      await ask.getByRole('button', { name: 'Remove from list' }).click();
      const asked = (await ask.locator('dialog[open]').textContent()).replace(/\s+/g, ' ');
      assert.match(asked, /Remove can-export-atlas-2026-08\.zip from the list of imports\? The uploaded file \([\d.,]+ [A-Za-z]+\) is deleted\. Its logs are stored in the history and stay\. The 3 logs it refused are only in that file\./,
        `${pack}: the question: ${asked}`);
      await ask.locator('dialog[open]').getByRole('button', { name: 'Cancel' }).click();
      await ask.locator('dialog[open]').waitFor({ state: 'detached' });
      assert.match(await ask.locator('.im-top').textContent(), /can-export-atlas-2026-08\.zip/, `${pack}: Cancel leaves it in the list`);
      await ask.close();
      // jobs rewritten in the browser: im6 a TeslaMate backup left `ready` after a restart cut it off, then abandoned 2
      // hours later (it may have stored rows); im7 finishing, with logs still to be taken in; im5 a checked TeslaMate
      // backup whose import filled the disk; im8 a CAN export whose check found it damaged
      const odd = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: 'block' });
      const rewrite = (j) => {
        if (j?.id === 'im6') {
          Object.assign(j, { kind: 'teslamate', name: 'teslamate-backup-left.sql.xz', compression: 'xz', resumes: 0, report: null,
            error: { code: 'abandoned', message: 'Left unfinished for 2 hours; a new import took its place.' } });
        }
        if (j?.id === 'im7') Object.assign(j, { phase: 'settling', logs_stored: 12812, logs_pending: 1204 });
        if (j?.id === 'im5') {
          Object.assign(j, { kind: 'teslamate', name: 'teslamate-backup-full.sql.xz', compression: 'xz', resumes: 0, report: null,
            status: 'failed', checked_ms: j.checked_ms || j.created_ms || 1764500000000,
            error: { code: 'store_failed', message: 'No space left on device' } });
        }
        if (j?.id === 'im8') {
          Object.assign(j, { status: 'failed', checked_ms: null, resumes: 0, report: null,
            error: { code: 'unreadable', message: 'The zip cannot be read' } });
        }
        return j;
      };
      // (no live updates: they bring the dev server's own values over the ones put in here)
      await odd.route('**/api/v1/events*', (route) => route.abort());
      await odd.route((u) => /^\/api\/v1\/imports(\/im\d+)?$/.test(u.pathname), async (route) => {
        if (route.request().method() !== 'GET') return route.continue();
        // (always the whole answer: a page opened before has its tag, and a 304 has no body to rewrite)
        const headers = { ...route.request().headers() };
        delete headers['if-none-match'];
        const r = await route.fetch({ headers });
        const body = await r.json();
        if (Array.isArray(body.items)) body.items.forEach(rewrite); else rewrite(body);
        await route.fulfill({ response: r, json: body });
      });
      const left = await look(odd, '?import=im6');
      assert.ok(left.text.includes('Left unfinished') && left.text.includes('teslamate-backup-left.sql.xz'), `${pack}: left: ${left.text.slice(0, 2000)}`);
      for (const t of ['This was not caused by the file.', 'Anything it stored before stays', 'Upload the same file again to start a new import'])
        assert.ok(left.text.includes(t), `${pack}: left: ${t}: ${left.text.slice(0, 2000)}`);
      assert.ok(left.text.includes('once the import that took its place has finished'), `${pack}: left: the slot`);
      sameFile(left, 'left');
      assert.deepEqual(left.errors, []);
      const full = await look(odd, '?import=im5');
      for (const t of ['teslamate-backup-full.sql.xz', 'The import stopped. Anything it stored before stays', 'This was not caused by the file.',
        'Upload the same file again to start a new import.'])
        assert.ok(full.text.includes(t), `${pack}: disk full: ${t}: ${full.text.slice(0, 2000)}`);
      sameFile(full, 'disk full');
      assert.deepEqual(full.errors, []);
      const bad = await look(odd, '?import=im8');
      assert.ok(bad.text.includes('The check found a problem') && bad.text.includes('Nothing from this file was stored'), `${pack}: damaged zip: ${bad.text.slice(0, 2000)}`);
      assert.ok(!bad.text.includes('Logs stored before it stopped stay'), `${pack}: damaged zip: no logs stay: ${bad.text.slice(0, 2000)}`);
      assert.ok(bad.text.includes('upload a good file'), `${pack}: damaged zip: a good file`);
      assert.deepEqual(bad.errors, []);
      const ending = await look(odd);
      assert.ok(ending.progress.includes('Finishing') && ending.progress.includes('12,812 (1,204 not yet taken in)'), `${pack}: finishing: ${ending.progress}`);
      assert.deepEqual(ending.errors, []);
      await odd.close();
      // im5 rewritten as a CAN export checked and left `ready`, then abandoned: a new import holds the slot, so it says
      // to wait for that one, and never that logs were stored (most such exports stored none)
      const leftCan = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: 'block' });
      // (no live updates: they bring the dev server's own values over the ones put in here)
      await leftCan.route('**/api/v1/events*', (route) => route.abort());
      await leftCan.route((u) => /^\/api\/v1\/imports(\/im\d+)?$/.test(u.pathname), async (route) => {
        if (route.request().method() !== 'GET') return route.continue();
        const headers = { ...route.request().headers() };
        delete headers['if-none-match']; // (always the whole answer, as above)
        const r = await route.fetch({ headers });
        const body = await r.json();
        const one = (j) => { if (j?.id === 'im5') Object.assign(j, { status: 'failed', resumes: 0, checked_ms: j.checked_ms || j.created_ms || 1764500000000,
          error: { code: 'abandoned', message: 'Left unfinished for 2 hours; a new import took its place.' } }); };
        if (Array.isArray(body.items)) body.items.forEach(one); else one(body);
        await route.fulfill({ response: r, json: body });
      });
      const canLeft = await look(leftCan, '?import=im5');
      for (const t of ['Left unfinished', 'It was left unfinished. Any logs it stored before stay',
        'once the import that took its place has finished'])
        assert.ok(canLeft.text.includes(t), `${pack}: CAN left: ${t}: ${canLeft.text.slice(0, 2000)}`);
      assert.ok(!canLeft.text.includes('Logs stored before it stopped stay'), `${pack}: CAN left: no logs said stored`);
      sameFile(canLeft, 'CAN left');
      assert.deepEqual(canLeft.errors, []);
      await leftCan.close();
      // the one under way, left open while it makes no progress: the server sends no event (nothing in it changes),
      // yet once 5 minutes went by, on the server and in the page alike, the page says so by itself
      const watch = await desk.newPage();
      const watchErrors = [];
      watch.on('pageerror', (e) => watchErrors.push(e.message));
      await watch.clock.install();
      await watch.goto(`${server.origin}/settings/import`);
      await watch.waitForFunction(() => document.documentElement.dataset.ready === 'import', null, { timeout: 30000 });
      const progressOf = () => (document.querySelectorAll('.im-top > .im-col')[1]?.textContent || '').replace(/\s+/g, ' ');
      assert.ok((await watch.evaluate(progressOf)).includes('Waiting for the server'), `${pack}: watched: under way`);
      assert.ok(!(await watch.evaluate(progressOf)).includes('No progress for'), `${pack}: watched: not yet`);
      const moved = await desk.request.post(`${server.origin}/__dev/advance-clock`, { data: { ms: 6 * 60_000 } });
      assert.equal(moved.status(), 200, await moved.text());
      await watch.clock.setSystemTime((await watch.evaluate(() => Date.now())) + 6 * 60_000);
      // drawn again within a 2 s tick (well before the stream's watchdog would open it again and read the job)
      await watch.waitForFunction(() => (document.querySelectorAll('.im-top > .im-col')[1]?.textContent || '').includes('No progress for'), null, { timeout: 5000 })
        .catch(async () => assert.fail(`${pack}: watched: no warning after 6 quiet minutes: ${await watch.evaluate(progressOf)}`));
      assert.match(await watch.evaluate(progressOf), /No progress for \d+ min.*The server stops an import after 20 minutes without any\./, `${pack}: watched: the warning`);
      assert.deepEqual(watchErrors, []);
      await watch.close();
      await desk.close();
      // on a phone (390 px)
      const phone = await browser.newContext({ ...playwright.devices['iPhone 13'] });
      for (const q of ['', '?import=im6', '?import=im8']) {
        const ph = await look(phone, q);
        assert.deepEqual(ph.wide, [], `${pack}: phone ${q}: nothing runs off the side`);
        assert.deepEqual(ph.errors, []);
      }
      await phone.close();
    } finally {
      await browser.close();
      await server.stop();
    }
  });
}
