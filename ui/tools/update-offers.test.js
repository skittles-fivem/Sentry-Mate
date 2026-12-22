// The updates a car was offered. The words (pages/update-offer-words.js) in Node: gone with its window, waiting,
// installed, replaced, not heard of since, service mode as a fact beside it. In Chromium on the dev server: the
// Software page's list, the Overview's word of one that went, and the Timeline's entries. Made-up cars and versions.
// Run: node --test ui/tools/update-offers.test.js. The page test is skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');
const { pathToFileURL } = require('url');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

const load = () => import(pathToFileURL(path.join(UI_DIR, 'packs', 'instrument', 'web', 'pages', 'update-offer-words.js')).href);
const plain = (s) => s.replace(/[\u00a0\u202f]/g, ' ');
const TZ = 'UTC';
const at = (d, h, m = 0) => Date.UTC(2026, 11, d, h, m);
const NOW = at(22, 12);
const API = [{ kind: 'tesla_api', label: 'Data from the Tesla API' }];
const step = (kind, first_ms, pct = null, last_ms = first_ms) => ({ kind, first_ms, last_ms, pct });
const offer = (more) => ({
  id: String(at(20, 9, 10)), version: '2026.44.5', installed_version: '2026.38.4', state: 'gone', first_ms: at(20, 9, 10), first_known: true,
  last_waiting_ms: at(20, 13, 40), download_pct: 100, steps: [step('offered', at(20, 9, 10), 0), step('downloading', at(20, 9, 30), 90), step('downloaded', at(20, 11, 2), 100)],
  ended_from_ms: at(20, 13, 40), ended_to_ms: at(20, 14, 5), replaced_by: null, installed_later_ms: null, service_mode: false, sources: API, ended_sources: API, ...more });

test('an offer in one plain line', async () => {
  const { offerWords, goneWords } = await load();
  const line = (more) => plain(offerWords(offer(more), TZ, NOW).text);
  assert.equal(line(), '2026.44.5 was offered Dec 20, 9:10 AM, downloaded 100% at 11:02 AM, gone without installing between 1:40 PM and 2:05 PM (Tesla API)');
  assert.equal(line({ ended_to_ms: at(21, 8) }),
    '2026.44.5 was offered Dec 20, 9:10 AM, downloaded 100% at 11:02 AM, gone without installing between 1:40 PM and Dec 21, 8:00 AM (Tesla API)');
  assert.equal(line({ state: 'installed', ended_from_ms: at(21, 2), ended_to_ms: at(21, 2, 30) }),
    '2026.44.5 was offered Dec 20, 9:10 AM, downloaded 100% at 11:02 AM, installed between Dec 21, 2:00 AM and 2:30 AM (Tesla API)');
  assert.match(line({ state: 'replaced', replaced_by: '2026.44.6' }), /, replaced by 2026\.44\.6 between 1:40 PM and 2:05 PM \(Tesla API\)$/);
  const open = { ended_from_ms: null, ended_to_ms: null, ended_sources: [] };
  assert.match(line({ ...open, state: 'waiting' }), /, still waiting \(Tesla API\)$/);
  assert.match(line({ ...open, state: 'not_heard' }), /, last seen waiting at 1:40 PM, not seen waiting since \(Tesla API\)$/);
  assert.match(line({ first_known: false }), /^2026\.44\.5 waited already on Dec 20, 9:10 AM, /);
  assert.match(line({ version: null }), /^An update was offered /);
  // facts stand beside the line, never as its cause
  assert.deepEqual(offerWords(offer(), TZ, NOW).facts, []);
  const facts = offerWords(offer({ service_mode: true, installed_later_ms: at(21, 9) }), TZ, NOW).facts.map(plain);
  assert.deepEqual(facts, ['The car said it was in service mode in that time.', 'The car ran it later, first seen Dec 21, 9:00 AM.']);
  const [word, rest] = goneWords({ version: '2026.44.5', from_ms: at(20, 13, 40), to_ms: at(20, 14, 5), service_mode: false, sources: API }, TZ, NOW);
  assert.equal(word, 'An update that waited is gone');
  assert.equal(plain(rest), ' · 2026.44.5, between Dec 20, 1:40 PM and 2:05 PM');
});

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

test('the Software page lists the updates offered; the Overview and the Timeline tell of one that went', { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  try {
    const page = await (await browser.newContext({ viewport: { width: 1440, height: 900 } })).newPage();
    const errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    const open = async (address, id) => {
      await page.goto(`${server.origin}${address}`);
      await page.waitForFunction((x) => document.documentElement.dataset.ready === x, id, { timeout: 30000 });
    };
    await open('/cars/c2/software', 'software');
    const rows = page.locator('#updates-offered li');
    assert.deepEqual(await rows.evaluateAll((els) => els.map((e) => e.dataset.state)), ['gone', 'installed']);
    assert.match(plain(await rows.first().innerText()),
      /^2026\.44\.5 was offered Nov 15, 9:10 AM, downloaded 100% at 11:02 AM, gone without installing between 1:40 PM and 2:05 PM \(Tesla API\)$/);
    await open('/cars/c1/software', 'software');
    assert.match(plain(await rows.first().innerText()), /still waiting \(Tesla API\)$/);

    await open('/cars/c2', 'car');
    const pair = page.locator('.off-pair', { hasText: 'Software update' });
    assert.match(plain(await pair.innerText()), /An update that waited is gone · 2026\.44\.5, between Nov 15, 1:40 PM and 2:05 PM/);

    await open('/cars/c2/timeline?preset=all&kinds=update_offered,update_gone', 'timeline');
    const kinds = page.locator('.tl-rows .tl-item:not(.tl-skel)');
    await kinds.first().waitFor({ timeout: 20000 });
    assert.deepEqual(await kinds.evaluateAll((els) => els.map((e) => e.dataset.kind)), ['update_gone', 'update_offered', 'update_offered']);
    assert.match(await kinds.first().locator('a.tl-kind').getAttribute('href'), /#updates-offered$/);
    // one that went between two moments has both and how long; one offered was seen at a moment: one time, no length
    assert.match(plain(await kinds.first().locator('.tl-time').innerText()), /1:40 PM – 2:05 PM$/);
    assert.match(plain(await kinds.first().locator('.tl-dur').innerText()), /25 min/);
    for (const row of [kinds.nth(1), kinds.nth(2)]) {
      assert.match(plain(await row.locator('.tl-time').innerText()), /\d+:\d\d [AP]M$/);
      assert.doesNotMatch(plain(await row.locator('.tl-time').innerText()), /–/);
      assert.equal(plain(await row.locator('.tl-dur').innerText()), '');
    }
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
    await server.stop();
  }
});
