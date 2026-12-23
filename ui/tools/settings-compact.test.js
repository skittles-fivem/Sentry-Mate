// Settings > Server and access and Settings > Import kept compact, in Chromium on the dev API server at 1920x1080:
//   - Server and access has no "How access works" panel; the rules are one hover title on the "?" beside who is
//     signed in; Your sessions and the audit log are side by side in one panel, each scrolling in a box of the same
//     fixed height; Storage, Full rebuild and the move are open panels (none folded), Storage beside the full rebuild
//     on a wide screen, and #full-rebuild lands on its panel; the page is at most about four screens high;
//   - Import's rows that need a car (the dev server's 47 day-lots of two TeslaFi files, and one named lot) are one
//     line per file and likely car, with the car their odometer fits chosen already ("Odometer fits Maple"), never
//     given without Apply; Apply sends one request for the whole group; the lots one by one open under their line,
//     in a box of fixed height; the list is not drawn again while nothing in it changed, so a focused choice keeps
//     its focus; the dev server's 30 day-lots moved off Maple are one line (a run) that opens to the lots one by
//     one; "Apply every suggestion" and "Give all" ask first and send nothing before the answer, the first with
//     `suggested`, the second leaving lots left aside out unless ticked; ten lines show, then "Show N more";
//   - the short panels and the certificate sit in at most two rows; the certificate's SHA-256 is one line with its
//     Copy, Make a new certificate is in its head, and the recovery key and the encryption at rest are rows of the
//     same panel; How to update is behind an "i";
//   - Storage's figures are one line and the space by kind is in columns; the full rebuild's explanation is one line
//     (the rest behind an "i"), its lines are in columns with the problems and recent rebuilds right under them, and
//     Rebuild automatically is in its head;
//   - every explanation that is no longer on the page is behind a focusable "i" (a toggletip) that the keyboard opens;
//   - a compaction that failed shows its reason in the Storage panel, and still does after the next read;
//   - a link to #storage while the page is open scrolls to that panel.
// Run: node --test ui/tools/settings-compact.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
const PACK = path.join(UI_DIR, 'packs', 'instrument');
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const SKIP = !playwright && 'Playwright is not installed';

function devServer(extra = [], { freeze = true } = {}) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', PACK, '--port', '0', ...(freeze ? ['--freeze-clock'] : []), ...extra], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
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

async function withPage(route, id, body, { before = null } = {}) {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  try {
    const context = await browser.newContext({ viewport: { width: 1920, height: 1080 } });
    const page = await context.newPage();
    const errors = [], posts = [];
    page.on('pageerror', (e) => errors.push(e.message));
    page.on('request', (r) => { if (r.method() !== 'GET') posts.push({ path: new URL(r.url()).pathname, body: r.postData() }); });
    if (before) await before(page);
    await page.goto(server.origin + route);
    await page.waitForFunction((want) => document.documentElement.dataset.ready === want, id, { timeout: 30000 });
    await body({ page, posts });
    assert.deepEqual(errors, []);
  } finally {
    await server.stop();
    await browser.close();
  }
}

test('Server and access: no access panel, sessions and audit log side by side, every section open', { skip: SKIP, timeout: 120000 }, async () => {
  await withPage('/settings/server', 'settings-server', async ({ page }) => {
    const text = await page.innerText('main');
    assert.doesNotMatch(text, /How access works/i);
    const help = page.locator('.ss-duo .ss-help');
    assert.match(await help.getAttribute('title'), /HTTPS/, 'the rules on hover, HTTPS for passwords among them');
    const [s, a] = await Promise.all(['.ss-duo .ss-sessions', '.ss-duo .ss-audit'].map((sel) => page.locator(sel).boundingBox()));
    assert.ok(Math.abs(s.y - a.y) < 2 && a.x > s.x + s.width - 2, `side by side: ${JSON.stringify([s, a])}`);
    const boxes = await page.locator('.ss-duo .tbl-box').evaluateAll((els) => els.map((e) => ({ h: Math.round(e.getBoundingClientRect().height), scroll: getComputedStyle(e).overflowY })));
    assert.equal(boxes.length, 2);
    assert.equal(boxes[0].h, boxes[1].h, 'the same fixed height');
    assert.ok(boxes.every((b) => b.scroll === 'auto'), 'each scrolls in its own box');
    assert.equal(await page.locator('main details').count(), 0, 'no folded section');
    for (const id of ['storage', 'full-rebuild', 'move']) assert.ok(await page.locator(`#${id}`).isVisible(), `#${id} open`);
    assert.ok(await page.locator('.ss-sessions button', { hasText: 'Sign out' }).first().isVisible(), 'a session can still be ended');
    assert.ok(await page.locator('.ss-audit select').count() === 2, 'the audit log keeps What and Who');
    const height = await page.evaluate(() => document.documentElement.scrollHeight);
    assert.ok(height < 4 * 1080, `the page is at most about four screens high, not ${height} px`);
    // the short panels and the certificate in one grid: updates over two-step sign-in, how the server is reached beside
    // them, the certificate across under them (a third column on a wider screen)
    const boxes4 = await page.locator('.ss-top > .panel').evaluateAll((els) => els.map((e) => { const r = e.getBoundingClientRect(); return { x: Math.round(r.left), y: Math.round(r.top), b: Math.round(r.bottom) }; }));
    assert.equal(boxes4.length, 4);
    const [upd, host, two] = boxes4;
    assert.ok(host.x > upd.x && Math.abs(host.y - upd.y) < 2, `how the server is reached beside the updates: ${JSON.stringify(boxes4)}`);
    assert.ok(Math.abs(two.x - upd.x) < 2 && two.y < host.b, `two-step sign-in under the updates, beside how it is reached: ${JSON.stringify(boxes4)}`);
    // the certificate: the SHA-256 on one line with Copy, Make a new certificate in the panel's head, the recovery key
    // and the encryption at rest as rows of the same panel (no boxes of their own)
    const safety = page.locator('.ss-safety');
    assert.equal(await safety.locator('.panel-head button', { hasText: 'Make a new certificate' }).count(), 1);
    const sha = await safety.locator('.ss-sha').evaluate((e) => ({ h: e.getBoundingClientRect().height, lh: parseFloat(getComputedStyle(e).lineHeight) }));
    assert.ok(sha.h < 2 * sha.lh, `the SHA-256 on one line: ${JSON.stringify(sha)}`);
    const [shaBox, copyBox] = await Promise.all([safety.locator('.ss-sha').boundingBox(), safety.locator('.ss-sha + .ss-copy').boundingBox()]);
    assert.ok(Math.abs(shaBox.y + shaBox.height / 2 - (copyBox.y + copyBox.height / 2)) < 4, 'Copy beside the SHA-256');
    assert.match(await safety.locator('.ss-status').innerText(), /Everything is encrypted at rest[\s\S]*recovery key/i);
    assert.equal(await safety.locator('.ss-status > li').count(), 3);
    const rows = await safety.locator('.ss-status > li').evaluateAll((l) => l.map((e) => { const r = e.getBoundingClientRect(); return { t: r.top, b: r.bottom }; }));
    for (const a of rows) for (const b of rows) if (b.t >= a.b) assert.ok(b.t - a.b >= 7, `the rows keep apart: ${JSON.stringify(rows)}`);
    // (side by side they have no row under another: the gap itself then)
    assert.ok(await safety.locator('.ss-status').evaluate((e) => parseFloat(getComputedStyle(e).rowGap)) >= 7, 'the gap between two rows');
    // "Signed in as" and "sees every car" on one line of text, though the "?" is higher than both
    const words = await page.locator('.ss-you').evaluate((p) => [p.firstChild, p.querySelector('.nowrap').firstChild].map((n) => { const r = document.createRange(); r.selectNodeContents(n); return r.getBoundingClientRect().top; }));
    assert.ok(Math.abs(words[0] - words[1]) <= 1, `level words: ${words}`);
    // how to update: behind an "i", not a line of its own
    assert.doesNotMatch(await page.locator('#updates').innerText(), /docs\/install\.md/);
    assert.match(await page.locator('#updates .ss-upd-how .tip-text').textContent(), /docs\/install\.md/);
    const inView = (id) => page.waitForFunction((i) => {
      const r = document.getElementById(i).getBoundingClientRect();
      return r.top >= 0 && r.top < innerHeight / 2;
    }, id, { timeout: 5000 });
    await page.evaluate(() => { location.hash = 'full-rebuild'; });
    await inView('full-rebuild');
    // a link to Storage while the page is open: it comes into view
    await page.evaluate(() => { window.scrollTo(0, 0); location.hash = 'storage'; });
    await page.waitForFunction(() => {
      const d = document.getElementById('storage');
      const r = d.getBoundingClientRect();
      return r.top >= 0 && r.top < innerHeight / 2;
    }, null, { timeout: 5000 });
    // the release check's explanation, by keyboard: a focusable "i" that opens its text
    const relTip = page.locator('#release-check .tip-btn');
    await relTip.focus();
    await page.keyboard.press('Enter');
    assert.equal(await relTip.getAttribute('aria-expanded'), 'true');
    assert.match(await page.locator('#release-check .tip-text').innerText(), /GitHub/);
    await page.keyboard.press('Escape');
    assert.equal(await relTip.getAttribute('aria-expanded'), 'false');
    assert.ok(await page.locator('.ss-check--quiet .tip-btn').count() >= 1, 'a one-line check keeps its explanation behind an "i"');
    // a 1440p screen: the certificate is a third column beside the others, the four panels in one band
    await page.setViewportSize({ width: 2560, height: 1440 });
    await page.waitForTimeout(300);
    const wide = await page.locator('.ss-top > .panel').evaluateAll((els) => els.map((e) => { const r = e.getBoundingClientRect(); return { x: Math.round(r.left), y: Math.round(r.top) }; }));
    assert.ok(wide[3].x > wide[1].x && Math.abs(wide[3].y - wide[0].y) < 2, `the certificate beside the others: ${JSON.stringify(wide)}`);
    const [st, fr, mv] = await Promise.all(['#storage', '#full-rebuild', '#move'].map((sel) => page.locator(sel).boundingBox()));
    assert.ok(Math.abs(st.y - fr.y) < 2 && fr.x > st.x + st.width - 2 && mv.y > fr.y + fr.height - 2, `Storage beside the full rebuild, the move under them: ${JSON.stringify([st, fr, mv])}`);
    // Storage: its four figures in one line, the space by kind in two columns or more
    const figTops = await page.locator('#storage .st-fig').evaluateAll((els) => els.map((e) => Math.round(e.getBoundingClientRect().top)));
    assert.equal(figTops.length, 4);
    assert.equal(new Set(figTops).size, 1, `the four figures in one line: ${figTops}`);
    const groupXs = await page.locator('#storage .st-group').evaluateAll((els) => els.map((e) => Math.round(e.getBoundingClientRect().left)));
    assert.ok(new Set(groupXs).size >= 2, `the space by kind in columns: ${groupXs}`);
    // Full rebuild: the automatic run's switch in the head, the explanation one line with the rest behind an "i", the
    // lines two or more abreast, the problems and the recent rebuilds right under them
    const frp = page.locator('#full-rebuild');
    assert.equal(await frp.locator('.panel-head #ss-fr-auto').count(), 1, 'Rebuild automatically in the head');
    assert.match(await frp.locator('.fr-explain .tip-text').textContent(), /never changes the stored logs/i);
    // no run to tell of: the State line alone, no labels with nothing beside them, no bar at nothing
    assert.deepEqual(await frp.locator('.fr-line:visible dt').allInnerTexts(), ['State']);
    assert.equal(await frp.locator('.fr-line:visible dd').innerText(), 'Not running');
    assert.ok(await frp.locator('.fr-bar-row').isHidden() && await frp.locator('.fr-errors-box').first().isHidden(), 'no bar and no problems without a run');
    assert.ok(await frp.locator('.fr-history li').first().isVisible(), 'the recent rebuilds stay');
    // as during a run: every line there
    await frp.evaluate((el) => { for (const x of el.querySelectorAll('.fr-panel [hidden]')) if (!x.matches('a')) x.hidden = false; });
    const lineXs = await frp.locator('.fr-line').evaluateAll((els) => els.map((e) => Math.round(e.getBoundingClientRect().left)));
    assert.ok(new Set(lineXs).size >= 2, `the lines in columns: ${lineXs}`);
    const gap = await frp.evaluate((el) => el.querySelector('.fr-errors-box').getBoundingClientRect().top - el.querySelector('.fr-lines').getBoundingClientRect().bottom);
    assert.ok(gap < 24, `the problems right under the lines, not ${gap} px below`);
    const sha2 = await page.locator('.ss-safety .ss-sha').evaluate((e) => e.getBoundingClientRect().height < 2 * parseFloat(getComputedStyle(e).lineHeight));
    assert.ok(sha2, 'the SHA-256 on one line');
    // a 1440 px window: the sessions have room for their Sign out buttons, nothing is cut at the edge of their box
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.waitForTimeout(300);
    const cut = await page.locator('.ss-sessions .tbl-box').evaluate((e) => e.scrollWidth - e.clientWidth);
    assert.ok(cut <= 1, `the sessions fit their box, not ${cut} px wider`);
  });
});

test('Server and access: a compaction that failed shows its reason in the Storage panel', { skip: SKIP, timeout: 120000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  try {
    const context = await browser.newContext({ viewport: { width: 1920, height: 1080 } });
    const page = await context.newPage();
    // no live stream: the page reads the detail again every 30 s by itself (the same failure each time)
    await page.route('**/api/v1/events**', (route) => route.abort());
    let reads = 0;
    await page.route('**/api/v1/system/storage/detail', async (route) => {
      reads++;
      // (asked for in full each time: a 304 has no body to change)
      const headers = { ...route.request().headers() };
      delete headers['if-none-match']; delete headers['if-modified-since'];
      const res = await route.fetch({ headers });
      const d = await res.json();
      Object.assign(d.compaction, { status: 'failed', step: null, error: 'No space left on the disk (made up).' });
      await route.fulfill({ response: res, json: d });
    });
    await page.goto(`${server.origin}/settings/server`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-server', null, { timeout: 30000 });
    const stor = page.locator('#storage');
    assert.ok(await stor.isVisible(), 'open');
    assert.match(await stor.locator('.ss-prog-head').innerText(), /last pass failed.*No space left/i);
    // read again: still said
    const first = reads;
    const until = Date.now() + 45000;
    while (reads === first && Date.now() < until) await page.waitForTimeout(500);
    assert.ok(reads > first, 'the detail was read again');
    await page.waitForTimeout(500);
    assert.match(await stor.locator('.ss-prog-head').innerText(), /last pass failed.*No space left/i, 'still failed');
    await context.close();
  } finally {
    await server.stop();
    await browser.close();
  }
});

test('Import: rows that need a car in one line per file and likely car, given a car in one request', { skip: SKIP, timeout: 120000 }, async () => {
  await withPage('/settings/import', 'import', async ({ page, posts }) => {
    const groups = page.locator('.im-grp');
    assert.equal(await groups.count(), 4, 'two TeslaFi files, one named lot and one run of lots moved off Maple, not 78 lines');
    assert.equal(await page.locator('.im-grps-head .tbl-count').innerText(), '78 lots in 4 lines');
    const first = groups.filter({ hasText: 'TeslaFiData-2025-01-to-2025-07.csv.gz' });
    assert.match(await first.innerText(), /40 lots\s· 844 rows/);
    assert.match(await first.locator('.im-fits').innerText(), /odometer fits maple/i);
    assert.equal(await first.locator('.im-grp-head select').inputValue(), 'c2', 'the car the odometer fits, chosen already');
    assert.equal(await groups.filter({ hasText: 'Grey Seal' }).locator('.im-fits').count(), 0, 'no car fits Grey Seal');
    assert.deepEqual(posts, [], 'nothing given a car without Apply');
    // why the car fits, by keyboard too
    const fitTip = first.locator('.tip-btn');
    await fitTip.focus();
    await page.keyboard.press('Space');
    assert.match(await first.locator('.tip-text').innerText(), /odometer carries on from Maple/);
    // a focused choice keeps its focus while the page reads its jobs again (the list is not drawn again)
    const sel = first.locator('.im-grp-head select');
    await sel.focus();
    const before = await sel.elementHandle();
    await page.waitForTimeout(4500);
    assert.equal(await before.evaluate((e) => e.isConnected && e === document.activeElement), true, 'the same select, still focused');
    // the lots one by one, in a box of fixed height
    await first.locator('.im-grp-toggle').click();
    const box = page.locator('.im-grp.is-open .tbl-box');
    await box.waitFor();
    const b = await box.evaluate((e) => ({ h: e.clientHeight, sh: e.scrollHeight }));
    assert.ok(b.h < 420 && b.sh > b.h, `a box that scrolls: ${JSON.stringify(b)}`);
    const place = await page.evaluate(() => [...document.querySelectorAll('.im-grp')].indexOf(document.querySelector('.im-grp.is-open')));
    await page.locator('.im-grp.is-open .im-grp-head button', { hasText: 'Apply' }).click();
    await page.waitForFunction(() => document.querySelectorAll('.im-grp').length === 3);
    assert.equal(posts.length, 1, JSON.stringify(posts));
    assert.equal(posts[0].path, '/api/v1/import-holds');
    const sent = JSON.parse(posts[0].body);
    assert.deepEqual([sent.holds.length, sent.match, sent.suggested], [40, 'c2', undefined]);
    assert.match(await page.locator('.flash').last().innerText(), /844 rows in 40 lots moved to Maple/);
    // the line is gone: the keyboard goes on at the line now in its place, not lost to the page
    const at = await page.evaluate((i) => [document.activeElement?.classList.contains('im-grp-toggle'), document.activeElement?.closest('.im-grp') === [...document.querySelectorAll('.im-grp')].slice(0, i + 1).pop()], place);
    assert.deepEqual(at, [true, true], 'the focus on the next line');
  });
});

test('Import: lots moved off one car day after day are one line that opens to the lots one by one', { skip: SKIP, timeout: 120000 }, async () => {
  await withPage('/settings/import', 'import', async ({ page, posts }) => {
    const run = page.locator('.im-grp--run');
    assert.equal(await run.count(), 1, 'the 30 day-lots moved off Maple in one line');
    const text = await run.locator('.im-grp-head').innerText();
    assert.match(text, /Rows moved off Maple/);
    assert.match(text, /\S+ to .+\s· 30 lots\s· [\d,]+\srows\s· [\d,]+\s(km|mi) to [\d,]+\s(km|mi)/, 'the same order as every line: dates, lots, rows, odometer');
    assert.match(text, /27 of 30 fit Maple/i, 'three lots fit no car');
    const tipText = await run.locator('.im-grp-head .tip-btn').getAttribute('title');
    assert.match(tipText, /27 of them fit Maple now/);
    assert.doesNotMatch(tipText, /can't be that car's/, 'the line does not say both that they fit Maple and that they cannot be its');
    assert.equal(await run.locator('.im-grp-head .tip').count(), 1, 'one short tip');
    assert.equal(await run.locator('.im-grp-head select').inputValue(), '', 'not every lot fits Maple: no car chosen for the line');
    assert.equal(await run.locator('.im-grp-head button', { hasText: 'Apply' }).isDisabled(), true);
    await run.locator('.im-grp-toggle').click();
    await page.locator('.im-grp--run.is-open .tbl-box').waitFor();
    const lotSels = page.locator('.im-grp--run.is-open .im-grp-body .im-goes select');
    assert.equal(await lotSels.count(), 30, 'a choice per lot');
    const picked = await lotSels.evaluateAll((els) => els.map((e) => [e.value, e.selectedOptions[0]?.textContent]));
    assert.equal(picked.filter(([v, t]) => v === 'c2' && /odometer fits/.test(t)).length, 27, 'each lot that fits Maple has it chosen and says so');
    assert.equal(picked.filter(([v]) => v === '').length, 3);
    assert.deepEqual(posts, [], 'nothing sent by opening it');
    // the first lot given its car one by one: the line stays open, its lots one fewer
    const first = page.locator('.im-grp--run.is-open .im-grp-body .im-goes').filter({ has: page.locator('select', { hasText: 'odometer fits' }) }).first();
    await first.locator('button', { hasText: 'Apply' }).click();
    await page.waitForFunction(() => document.querySelectorAll('.im-grp--run.is-open .im-grp-body .im-goes select').length === 29);
    assert.equal(await page.locator('.im-grp--run.is-open').count(), 1, 'still open');
    assert.equal(posts.length, 1);
    assert.deepEqual(JSON.parse(posts[0].body), { match: 'c2' });
  });
});

test('Import: one line some lots of which fit still offers "Apply every suggestion"', { skip: SKIP, timeout: 120000 }, async () => {
  // only the lots moved off Maple: one run, 27 of 30 fit
  const before = (page) => page.route('**/api/v1/import-holds', async (route) => {
    if (route.request().method() !== 'GET') return route.continue();
    const res = await route.fetch();
    const d = await res.json();
    d.items = d.items.filter((x) => !x.import);
    await route.fulfill({ response: res, json: d });
  });
  await withPage('/settings/import', 'import', async ({ page, posts }) => {
    assert.equal(await page.locator('.im-grp').count(), 1);
    assert.match(await page.locator('.im-bulk button', { hasText: 'Apply every suggestion' }).innerText(), /27 lots in 1 line/);
    assert.equal(await page.locator('.im-bulk button', { hasText: 'Give all' }).evaluate((e) => e.classList.contains('btn--primary')), true, 'the main action looks it');
    await page.locator('.im-bulk button', { hasText: 'Apply every suggestion' }).click();
    const said = await page.locator('dialog[open]').innerText();
    assert.match(said, /27 lots go back to Maple, which they were moved off once for their odometer: it fits Maple's own drives now/);
    assert.match(said, /can't be given another car here afterwards/);
    await page.locator('dialog[open] .dialog-actions button', { hasText: 'Cancel' }).click();
    assert.deepEqual(posts, []);
  }, { before });
});

test('Import: one send at a time, and a send that stopped part way says what it gave', { skip: SKIP, timeout: 120000 }, async () => {
  const before = (page) => page.route('**/api/v1/import-holds', async (route) => {
    if (route.request().method() !== 'POST') return route.continue();
    await new Promise((r) => setTimeout(r, 1500));
    await route.fulfill({ status: 500, json: { error: { code: 'partly_moved', count: 2,
      message: 'The server had a problem part way: 2 lots of these went to Maple and stay there. Load the list again and give the rest.' } } });
  });
  await withPage('/settings/import', 'import', async ({ page, posts }) => {
    await page.locator('.im-grp-head button:not([disabled])', { hasText: 'Apply' }).first().click();
    await page.waitForFunction(() => document.querySelectorAll('.im-grps-wrap button.btn:not([disabled]):not(.im-more)').length === 0);
    assert.equal(await page.locator('.im-bulk button', { hasText: 'Give all' }).isDisabled(), true, 'nothing else sends meanwhile');
    await page.locator('.im-holds .im-err:not([hidden])').waitFor();
    assert.match(await page.locator('.im-holds .im-err').innerText(), /part way: 2 lots of these went to Maple/, 'the server\'s own words, not "try again"');
    assert.equal(await page.evaluate(() => document.activeElement?.classList.contains('im-err')), true, 'the keyboard taken to the error');
    assert.equal(posts.length, 1);
    assert.equal(await page.locator('.im-grp-head button:not([disabled])', { hasText: 'Apply' }).count() > 0, true, 'free again');
  }, { before });
});

test('Import: "Apply every suggestion" asks first, then sends one request per car with suggested', { skip: SKIP, timeout: 120000 }, async () => {
  await withPage('/settings/import', 'import', async ({ page, posts }) => {
    const btn = page.locator('.im-bulk button', { hasText: 'Apply every suggestion' });
    assert.match(await btn.innerText(), /Apply every suggestion \(74 lots in 3 lines\)/);
    await btn.click();
    const dlg = page.locator('dialog[open]');
    await dlg.waitFor();
    assert.match(await dlg.innerText(), /Maple: 74 lots · [\d,]+\srows · .+ to .+ · [\d,]+\s(km|mi) to [\d,]+\s(km|mi)/);
    await dlg.locator('.dialog-actions button', { hasText: 'Cancel' }).click();
    await page.waitForTimeout(300);
    assert.deepEqual(posts, [], 'nothing sent on Cancel');
    await btn.click();
    await page.locator('dialog[open] .dialog-actions button', { hasText: 'Give 74 lots' }).click();
    await page.waitForFunction(() => document.querySelector('.im-grps-head .tbl-count')?.textContent === '4 lots in 2 lines');
    assert.equal(posts.length, 1, JSON.stringify(posts));
    const sent = JSON.parse(posts[0].body);
    assert.deepEqual([posts[0].path, sent.holds.length, sent.match, sent.suggested], ['/api/v1/import-holds', 74, 'c2', true]);
    assert.match(await page.locator('.flash').last().innerText(), /in 74 lots moved to Maple/);
    assert.equal(await page.locator('.im-bulk button', { hasText: 'Apply every suggestion' }).count(), 0, 'no suggestion left');
  });
});

test('Import: "Give all" gives every waiting lot one car, and lots left aside only when ticked', { skip: SKIP, timeout: 120000 }, async () => {
  await withPage('/settings/import', 'import', async ({ page, posts }) => {
    // Grey Seal's lot left aside first
    const seal = page.locator('.im-grp', { hasText: 'Grey Seal' });
    await seal.locator('.im-grp-head select').selectOption('ignore');
    await seal.locator('.im-grp-head button', { hasText: 'Apply' }).click();
    await page.waitForFunction(() => /1 left aside/.test([...document.querySelectorAll('.im-grp')].map((e) => e.textContent).join()));
    assert.equal(posts.length, 1);
    const give = page.locator('.im-bulk button', { hasText: 'Give all' });
    assert.equal(await page.locator('.im-bulk select').inputValue(), '', 'more than one car: none chosen for it');
    assert.equal(await give.isDisabled(), true);
    assert.match(await page.locator('.im-bulk').innerText(), /Give every waiting lot \(77\) to/);
    await page.locator('.im-bulk select').selectOption('c2');
    await give.click();
    const dlg = page.locator('dialog[open]');
    await dlg.waitFor();
    const said = await dlg.innerText();
    assert.match(said, /77 lots go to Maple: [\d,]+ rows · \d+ drives, \d+ charges · .+ to .+ · odometer/);
    assert.match(said, /3 lots have no car suggested/);
    assert.match(said, /27 lots go back to Maple, which they were moved off once for their odometer: it fits Maple's own drives now/);
    assert.match(said, /can't be given another car here afterwards/);
    assert.doesNotMatch(said, /another car later/, 'no undo is promised');
    assert.equal(await dlg.locator('input[type=checkbox]').isChecked(), false, 'left-aside lots are not ticked');
    assert.match(said, /Also give the 1 lot left aside/);
    assert.equal(posts.length, 1, 'nothing sent before the answer');
    await dlg.locator('.dialog-actions button', { hasText: 'Give all' }).click();
    await page.waitForFunction(() => document.querySelector('.im-grps-head .tbl-count')?.textContent === '1 lot in 1 line');
    assert.equal(posts.length, 2, JSON.stringify(posts));
    const sent = JSON.parse(posts[1].body);
    assert.deepEqual([sent.holds.length, sent.match, sent.suggested], [77, 'c2', undefined]);
    assert.match(await page.locator('.im-grp').innerText(), /Grey Seal/, 'the lot left aside still waits');
    assert.equal(await page.evaluate(() => document.activeElement?.getAttribute('data-fk')), 'bulk:give', 'the keyboard back on Give all, on again');
  });
});

test('Import: the first ten lines, then "Show N more"', { skip: SKIP, timeout: 120000 }, async () => {
  // the lots moved off Maple made to read lower each day: none folds with the next, so each is a line of its own
  const before = (page) => page.route('**/api/v1/import-holds', async (route) => {
    if (route.request().method() !== 'GET') return route.continue();
    const res = await route.fetch();
    const d = await res.json();
    let k = 0;
    for (const x of d.items) if (!x.import && x.odometer_km) { x.odometer_km = [90000 - 100 * k, 90000 - 100 * k + 20]; k++; }
    await route.fulfill({ response: res, json: d });
  });
  await withPage('/settings/import', 'import', async ({ page, posts }) => {
    assert.equal(await page.locator('.im-grps-head .tbl-count').innerText(), '78 lots in 30 lines', 'a lot with no odometer still folds with the one before');
    assert.equal(await page.locator('.im-grp').count(), 10);
    const more = page.locator('button.im-more');
    assert.match(await more.innerText(), /Show 20 more/);
    await more.click();
    assert.equal(await page.locator('.im-grp').count(), 30);
    assert.equal(await more.isVisible(), false);
    const focused = await page.evaluate(() => document.activeElement?.closest('.im-grp') === document.querySelectorAll('.im-grp')[10]);
    assert.ok(focused, 'the keyboard goes on at the first line that was not shown');
    assert.deepEqual(posts, []);
  }, { before });
});
