// Settings > Server and access and Settings > Import kept compact, in Chromium on the dev API server at 1920x1080:
//   - Server and access has no "How access works" panel; the rules are one hover title on the "?" beside who is
//     signed in; Your sessions and the audit log are side by side in one panel, each scrolling in a box of the same
//     fixed height; Storage, Full rebuild and the move are open panels (none folded), Storage beside the full rebuild
//     on a wide screen, and #full-rebuild lands on its panel; the page is at most about four screens high;
//   - Import's rows that need a car (the dev server's 47 day-lots of two TeslaFi files, and one named lot) are one
//     line per file and likely car, with the car their odometer fits chosen already ("Odometer fits Maple"), never
//     given without Apply; Apply sends one request for the whole group; the lots one by one open under their line,
//     in a box of fixed height; the list is not drawn again while nothing in it changed, so a focused choice keeps
//     its focus;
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

async function withPage(route, id, body) {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  try {
    const context = await browser.newContext({ viewport: { width: 1920, height: 1080 } });
    const page = await context.newPage();
    const errors = [], posts = [];
    page.on('pageerror', (e) => errors.push(e.message));
    page.on('request', (r) => { if (r.method() !== 'GET') posts.push({ path: new URL(r.url()).pathname, body: r.postData() }); });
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
    const lineXs = await frp.locator('.fr-line').evaluateAll((els) => els.map((e) => Math.round(e.getBoundingClientRect().left)));
    assert.ok(new Set(lineXs).size >= 2, `the lines in columns: ${lineXs}`);
    const gap = await frp.evaluate((el) => el.querySelector('.fr-errors-box').getBoundingClientRect().top - el.querySelector('.fr-lines').getBoundingClientRect().bottom);
    assert.ok(gap < 24, `the problems right under the lines, not ${gap} px below`);
    const sha2 = await page.locator('.ss-safety .ss-sha').evaluate((e) => e.getBoundingClientRect().height < 2 * parseFloat(getComputedStyle(e).lineHeight));
    assert.ok(sha2, 'the SHA-256 on one line');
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
    assert.equal(await groups.count(), 3, 'two TeslaFi files and one named lot, not 48 lines');
    const first = groups.filter({ hasText: 'TeslaFiData-2025-01-to-2025-07.csv.gz' });
    assert.match(await first.innerText(), /40 lots · 844 rows/);
    assert.match(await first.locator('.im-fits').innerText(), /odometer fits maple/i);
    assert.equal(await first.locator('.im-grp-head select').inputValue(), 'c2', 'the car the odometer fits, chosen already');
    assert.equal(await groups.filter({ hasText: 'Grey Seal' }).locator('.im-fits').count(), 0, 'no car fits Grey Seal');
    assert.deepEqual(posts, [], 'nothing given a car without Apply');
    // why the car fits, by keyboard too
    const fitTip = first.locator('.tip-btn');
    await fitTip.focus();
    await page.keyboard.press('Space');
    assert.match(await first.locator('.tip-text').innerText(), /odometer readings carry on from Maple/);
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
    await page.locator('.im-grp.is-open .im-grp-head button', { hasText: 'Apply' }).click();
    await page.waitForFunction(() => document.querySelectorAll('.im-grp').length === 2);
    assert.equal(posts.length, 1, JSON.stringify(posts));
    assert.equal(posts[0].path, '/api/v1/import-holds');
    const sent = JSON.parse(posts[0].body);
    assert.deepEqual([sent.holds.length, sent.match], [40, 'c2']);
    assert.match(await page.locator('.flash').last().innerText(), /844 rows in 40 lots moved to Maple/);
  });
});
