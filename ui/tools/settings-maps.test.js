// Settings: Maps and addresses, in Chromium on the dev API server with its saves held by the test: two changes made
// right after each other are both saved (each with the version the one before it got back), never refused as "someone
// else changed the settings"; a click whose press began while a save was answered still counts; an address that was
// refused stays, with its reason, when a choice is saved.
// Run: node --test ui/tools/settings-maps.test.js. Skipped when Playwright is not installed.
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

const SETTINGS = /\/api\/v1\/settings$/;
const read = (page) => page.evaluate(async () => (await fetch('/api/v1/settings')).json());
const saved = async (page, want) => {
  let tiles;
  for (let i = 0; i < 100; i++) {
    tiles = (await read(page)).tiles;
    if (Object.entries(want).every(([k, v]) => JSON.stringify(tiles[k]) === JSON.stringify(v))) return;
    await page.waitForTimeout(100);
  }
  assert.fail(`not saved: ${JSON.stringify(want)}, but ${JSON.stringify(tiles)}`);
};
const open = async (page, origin) => {
  // nothing leaves the machine
  await page.context().route(/^https?:\/\/(?!127\.0\.0\.1)/, (r) => r.abort());
  await page.goto(`${origin}/settings/maps`);
  await isReady(page, 'settings-maps');
};
const credit = (page) => page.locator('main input[name="tattr"]');
const offline = (page) => page.locator('[role="radiogroup"][aria-label="Map tiles"] button[data-v="offline"]');

test('two quick changes are both saved', { skip, timeout: 120000 }, async () => {
  await withPage([], async ({ origin, page }) => {
    await open(page, origin);
    let hold = null;
    await page.route(SETTINGS, async (route) => {
      const g = route.request().method() === 'PATCH' ? hold : null;
      if (g) { hold = null; g.asked.open(); await g.go.held; }
      await route.continue();
    });
    const holdNext = () => { hold = { asked: gate(), go: gate() }; return hold; };

    // a credit typed, then "Offline" clicked straight from the field, while the credit is still being saved
    let g = holdNext();
    await credit(page).fill('Made-up maps');
    await offline(page).click();
    await g.asked.held;
    g.go.open();
    await saved(page, { attribution: 'Made-up maps', mode: 'offline' });
    await page.waitForFunction(() => document.querySelector('main input[name="tattr"]').value === 'Made-up maps'
      && document.querySelector('[aria-label="Map tiles"] button[data-v="offline"]').getAttribute('aria-checked') === 'true', null, { timeout: 5000 });

    // two maps allowed right after each other
    const boxes = page.locator('.tp-styles input');
    const ids = await boxes.evaluateAll((all) => all.map((b) => ({ id: b.id, on: b.checked })));
    const off = ids.filter((b) => !b.on).slice(0, 2);
    assert.equal(off.length, 2, JSON.stringify(ids));
    g = holdNext();
    for (const b of off) await page.locator(`label[for="${b.id}"]`).click();
    await g.asked.held;
    g.go.open();
    await saved(page, { styles: ids.filter((b) => b.on || off.includes(b)).map((b) => b.id.replace('sm-style-', '')) });
    assert.doesNotMatch(await page.evaluate(() => document.body.innerText), /Someone else changed the settings/);
  });
});

test('a click counts when the save it caused is answered before the button is let go', { skip, timeout: 120000 }, async () => {
  await withPage([], async ({ origin, page }) => {
    await open(page, origin);
    await credit(page).fill('Pressed maps');
    await offline(page).scrollIntoViewIfNeeded();
    const at = await offline(page).boundingBox();
    await page.mouse.move(at.x + at.width / 2, at.y + at.height / 2);
    const answered = Promise.all([/\/geocode\/status$/, /\/maps\/config$/].map((re) => page.waitForResponse((r) => re.test(r.url())).then((r) => r.finished())));
    await page.mouse.down();
    await answered;
    // (the page has had the answers: a drawing they bring has happened)
    await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));
    await page.mouse.up();
    await saved(page, { attribution: 'Pressed maps', mode: 'offline' });
  });
});

test('an address that was refused stays with its reason when a choice is saved', { skip, timeout: 120000 }, async () => {
  await withPage([], async ({ origin, page }) => {
    await open(page, origin);
    const address = page.locator('main input[name="turl"]');
    await address.fill('http://tiles.example.org/{z}/{x}/{y}.png');
    await offline(page).click();
    await saved(page, { mode: 'offline' });
    // (the line about the online map goes when the page is drawn again)
    await page.waitForFunction(() => !/Maps load pictures from the online source/.test(document.querySelector('main').innerText), null, { timeout: 10000 });
    assert.equal(await address.inputValue(), 'http://tiles.example.org/{z}/{x}/{y}.png');
    assert.equal(await address.getAttribute('aria-invalid'), 'true');
    await page.locator('main .form-error', { hasText: 'An https:// address, or empty.' }).waitFor({ timeout: 5000 });
  });
});

test('Display and units: the map note is true of the maps there are, and a pack\'s name is whole', { skip, timeout: 120000 }, async () => {
  await withPage([], async ({ origin, page }) => {
    await page.setViewportSize({ width: 390, height: 844 });
    let tiles = null;
    await page.route((u) => u.pathname === '/api/v1/maps/config', (route) => (tiles
      ? route.fulfill({ json: { tiles, geocode: { mode: 'offline' } } }) : route.fulfill({ status: 503, json: { error: { code: 'busy', message: 'The made-up server is busy.' } } })));
    const note = async () => {
      await page.goto(`${origin}/settings/display`);
      await isReady(page, 'settings-display');
      return page.locator('.setting', { has: page.locator('h3', { hasText: /^Map style$/ }) }).innerText();
    };
    assert.match(await note(), /map settings could not be read/);
    tiles = { mode: 'offline', offline_present: false, offline_data_present: false, styles: [] };
    const none = await note();
    assert.match(none, /no map yet/);
    assert.doesNotMatch(none, /one map to show/);
    tiles = { ...tiles, offline_present: true, offline_data_present: true };
    assert.match(await note(), /offline map, so there is one map to show/);
    // the picker names the pack; what it is stands under it
    assert.equal(await page.locator('#set-pack option:checked').innerText(), 'Instrument');
    assert.ok((await page.locator('#set-pack-note').innerText()).length > 5);
  });
});

test('on a phone the sign of the line at the top is beside its words, not on a line of its own', { skip, timeout: 120000 }, async () => {
  await withPage([], async ({ origin, page }) => {
    await page.setViewportSize({ width: 390, height: 844 });
    await open(page, origin);
    const [sign, words] = await page.locator('.saving-note').evaluate((el) => {
      const r = document.createRange();
      r.selectNodeContents([...el.firstElementChild.childNodes].find((n) => n.nodeType === 3 && n.data.trim()));
      const box = (x) => ({ top: x.top, bottom: x.bottom });
      return [box(el.querySelector('svg').getBoundingClientRect()), box(r.getClientRects()[0])];
    });
    assert.ok(sign.top < words.bottom && sign.bottom > words.top, JSON.stringify([sign, words]));
    // a map's facts that go on in a second line begin it with words, not with the dot between them
    const metas = await page.locator('.tp-meta').allTextContents();
    assert.ok(metas.some((x) => /United States only/.test(x)));
    for (const x of metas) assert.doesNotMatch(x, / \u00b7/, x);
  });
});
