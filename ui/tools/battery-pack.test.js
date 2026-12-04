// The Battery page's Pack card (ui/packs/instrument/web/pages/battery-pack.js) in Chromium on the dev server: a map of
// the pack with the voltage of every brick, drawn as the real layout the brick count picks. A Model Y (c1) has 96 bricks
// in four modules of 23, 25, 25 and 23 tiles numbered 1 to 96, the lowest and highest outlined, a readout of the brick
// under the pointer, at 1440 and 390 px wide in the light and the dark theme, without a horizontal scroll and with tiles a
// finger can tap; the LFP car (c2) has 106 bricks in modules of 25, 28, 28 and 25; --pack-bricks gives c1 110 (five
// modules across the car), 108 and 92 (marked as guesses) or a count with no published layout (a plain numbered grid);
// the two numbering choices (Brick 1 at, Modules numbered) renumber the map, are kept for the car in this browser and
// are the same in the Overview's Vehicle view; an asleep car's map is dimmed and says Last known; a car that
// never sent bricks says so with no tiles; a brick with no reading is an empty tile, never 0 V; and with the clock
// running, a brick's voltage changes on the open page with no reload; and the panel grid has no empty columns at any
// width tier, the Pack card on the last row.
// Run: node --test ui/tools/battery-pack.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

function devServer(extra = ['--freeze-clock']) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'),
      '--port', '0', ...extra], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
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

const skip = !playwright && 'Playwright is not installed';
const READOUT = /^Brick \d+: \d\.\d{4} V \([+−]?\d+ mV\)$/;

async function open(browser, origin, car, { viewport = { width: 1440, height: 900 }, theme = 'dark', prepare } = {}) {
  const context = await browser.newContext({ viewport, colorScheme: theme });
  await context.route(/^https?:\/\/(?!127\.0\.0\.1)/, (r) => r.abort()); // nothing leaves the machine
  const saved = await context.request.patch(`${origin}/api/v1/me/preferences`, { headers: { 'X-Sentry-Mate': '1' }, data: { theme } });
  assert.equal(saved.status(), 200);
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  if (prepare) await prepare(page);
  await page.goto(`${origin}/cars/${car}/battery`);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'battery', null, { timeout: 30000 });
  await page.waitForSelector('.bat-pack');
  return { page, context, errors };
}

// what the card shows: the tiles by strip, the extremes, the side label, the texts
function card() {
  const el = document.querySelector('.bat-pack');
  const strips = [...el.querySelectorAll('.pk-strip')].map((s) => [...s.querySelectorAll('.pk-b')].map((b) => Number(b.dataset.n)));
  const tiles = [...el.querySelectorAll('.pk-b')];
  const doc = document.documentElement;
  return {
    strips,
    tiles: tiles.length,
    seq: el.querySelectorAll('.pk-seq .pk-b').length,
    min: el.querySelectorAll('.pk-b.is-min').length,
    max: el.querySelectorAll('.pk-b.is-max').length,
    empty: el.querySelectorAll('.pk-b.is-empty').length,
    stale: !!el.querySelector('.pk-pack.is-stale'),
    side: el.querySelector('.panel-side')?.textContent.replace(/\s+/g, ' ').trim() ?? '',
    text: el.innerText,
    labels: tiles.map((b) => b.getAttribute('aria-label')),
    heights: tiles.map((b) => b.getBoundingClientRect().height),
    summary: [...el.querySelectorAll('.pk-sum .metric')].map((m) => m.textContent.replace(/\s+/g, ' ').trim()),
    overflow: doc.scrollWidth - doc.clientWidth,
    visible: el.getBoundingClientRect().width > 0,
  };
}

for (const [width, height, name] of [[1440, 900, 'desktop'], [390, 844, 'phone']]) {
  for (const theme of ['light', 'dark']) {
    test(`c1 ${name} ${theme}: 96 bricks in modules of 23, 25, 25 and 23, the extremes outlined, a readout of the brick under the pointer`,
      { skip, timeout: 180000 }, async () => {
        const server = await devServer();
        const browser = await playwright.chromium.launch();
        try {
          const { page, context, errors } = await open(browser, server.origin, 'c1', { viewport: { width, height }, theme });
          const c = await page.evaluate(card);
          assert.deepEqual(c.strips.map((s) => s.length), [23, 25, 25, 23]);
          assert.deepEqual(c.strips.map((s) => [s[0], s[s.length - 1]]), [[1, 23], [24, 48], [49, 73], [74, 96]], 'module 1 on the left, brick 1 at the front');
          assert.deepEqual(c.strips.flat(), Array.from({ length: 96 }, (_, i) => i + 1), 'numbered 1 to 96 in order');
          assert.equal(c.tiles, 96);
          assert.equal(c.min, 1);
          assert.equal(c.max, 1);
          assert.equal(c.empty, 0);
          assert.equal(c.stale, false);
          assert.match(c.side, /^Live$/);
          assert.equal(c.summary.length, 6, JSON.stringify(c.summary));
          assert.match(c.summary[0], /^Average\s*\d\.\d{4}\s*V/, c.summary[0]);
          // the mock's pack level follows its state of charge, so any plausible Li-ion brick voltage is right
          const avgV = Number(/(\d\.\d{4})/.exec(c.summary[0])[1]);
          assert.ok(avgV >= 2.5 && avgV <= 4.25, `a brick average of ${avgV} V`);
          assert.match(c.summary[1], /^Spread\s*\d+\s*mV/, c.summary[1]);
          assert.match(c.summary[2], /^Lowest\s*\d\.\d{4}\s*V\s*Brick \d+$/, c.summary[2]);
          assert.match(c.summary[4], /^Coolest\s*[\d.]+\s*°C\s*Sensor \d+$/, c.summary[4]);
          assert.ok(c.overflow <= 1, `a horizontal scroll of ${c.overflow} px`);
          if (name === 'phone') assert.ok(Math.min(...c.heights) >= 24, `a tile ${Math.min(...c.heights)} px tall`);
          assert.deepEqual(await page.locator('.pk-end').allTextContents(), ['Front', 'Rear'], 'the ends of the pack outline');
          // pointing at a brick, then tapping one
          await page.locator('.pk-b[data-n="17"]').hover();
          assert.match(await page.locator('.pk-read').innerText(), READOUT);
          assert.match(await page.locator('.pk-read').innerText(), /^Brick 17:/);
          await page.locator('.pk-b[data-n="60"]').click();
          await page.mouse.move(2, 2);
          assert.match(await page.locator('.pk-read').innerText(), /^Brick 60: /, 'a tap keeps its brick');
          assert.equal(await page.locator('.pk-b.is-on').count(), 1);
          assert.equal(await page.locator('.pk-b[data-n="60"]').getAttribute('class').then((x) => /is-on/.test(x)), true);
          assert.deepEqual(errors, []);
          await context.close();
        } finally { await browser.close(); await server.stop(); }
      });
  }
}

// every row of the panel grid is filled edge to edge at each width tier, the Pack card included (no empty columns)
for (const width of [1440, 1100, 800, 2800]) {
  test(`c1 at ${width} px: the panel grid has no holes, the Pack card on a row of its own`, { skip, timeout: 180000 }, async () => {
    const server = await devServer();
    const browser = await playwright.chromium.launch();
    try {
      const { page, context, errors } = await open(browser, server.origin, 'c1', { viewport: { width, height: 1000 } });
      const rows = await page.evaluate(() => {
        const grid = document.querySelector('.bat-grid');
        const right = grid.getBoundingClientRect().right;
        const byTop = new Map();
        for (const p of grid.children) {
          const r = p.getBoundingClientRect();
          if (!r.width) continue;
          const key = Math.round(r.top);
          if (!byTop.has(key)) byTop.set(key, []);
          byTop.get(key).push({ cls: p.className, right: r.right });
        }
        return { right, rows: [...byTop.values()].map((row) => ({ cls: row.map((x) => x.cls.split(' ').find((c) => c.startsWith('bat-'))), edge: Math.max(...row.map((x) => x.right)) })) };
      });
      for (const row of rows.rows) assert.ok(Math.abs(row.edge - rows.right) <= 2, `a row of ${row.cls.join(', ')} stops ${Math.round(rows.right - row.edge)} px short of the grid edge`);
      const last = rows.rows[rows.rows.length - 1];
      assert.deepEqual(last.cls, ['bat-pack'], 'the Pack card is a full row of its own');
      assert.deepEqual(errors, []);
      await context.close();
    } finally { await browser.close(); await server.stop(); }
  });
}

test('c2 (LFP): 106 bricks in four modules of 25, 28, 28 and 25 slabs, high certainty, no texture', { skip, timeout: 180000 }, async () => {
  const server = await devServer();
  const browser = await playwright.chromium.launch();
  try {
    const { page, context, errors } = await open(browser, server.origin, 'c2');
    const c = await page.evaluate(card);
    assert.deepEqual(c.strips.map((s) => s.length), [25, 28, 28, 25]);
    assert.deepEqual(c.strips.flat(), Array.from({ length: 106 }, (_, i) => i + 1));
    assert.equal(c.tiles, 106);
    assert.equal(c.seq, 0, 'not the plain grid');
    assert.equal(await page.locator('.pk-end').count(), 2, 'the front and rear of the pack outline');
    assert.equal(await page.locator('.pk-pack').getAttribute('data-cells'), 'slab');
    assert.equal(await page.locator('.pk-flag').count(), 0, 'a known layout is not marked as a guess');
    assert.match(c.text, /Model 3 LFP pack \(prismatic cells\), 4 modules of 25 and 28 bricks\. How sure: high\./);
    assert.match(c.text, /Tesla does not publish where brick 1 is/);
    assert.match(c.text, /The brick numbers on the tiles are always the car’s own\./);
    // the outer modules are 25/28 as long as the centre ones, centred on them
    const h = await page.evaluate(() => [...document.querySelectorAll('.bat-pack .pk-strip')].map((s) => { const bs = s.querySelectorAll('.pk-b'), b = bs[0].getBoundingClientRect(), e = bs[bs.length - 1].getBoundingClientRect(); return [b.top, e.bottom]; }));
    assert.ok(h[1][0] < h[0][0] && h[1][1] > h[0][1], 'the centre modules stick out at both ends');
    assert.ok(c.overflow <= 1, `a horizontal scroll of ${c.overflow} px`);
    await page.locator('.pk-b[data-n="106"]').hover();
    assert.match(await page.locator('.pk-read').innerText(), /^Brick 106: \d\.\d{4} V \([+−]?\d+ mV\)$/);
    assert.deepEqual(errors, []);
    await context.close();
  } finally { await browser.close(); await server.stop(); }
});

test('the 96-brick pack has the cell texture on its tiles (a background, not a node per cell) and the module captions', { skip, timeout: 180000 }, async () => {
  const server = await devServer();
  const browser = await playwright.chromium.launch();
  try {
    const { page, context, errors } = await open(browser, server.origin, 'c1');
    assert.equal(await page.locator('.pk-pack').getAttribute('data-cells'), 'round');
    assert.notEqual(await page.locator('.pk-b[data-n="5"]').evaluate((e) => getComputedStyle(e).backgroundImage), 'none', 'the ring texture');
    assert.equal(await page.locator('.pk-b > *').count(), 0, 'no node per cell');
    assert.deepEqual(await page.locator('.pk-cap').allTextContents(), ['23 bricks', '25 bricks', '25 bricks', '23 bricks']);
    assert.equal(await page.locator('.pk-strip').nth(1).getAttribute('aria-label'), 'Module 2, bricks 24 to 48');
    assert.deepEqual(errors, []);
    await context.close();
  } finally { await browser.close(); await server.stop(); }
});

// each pack the brick count can pick, with --pack-bricks (car c1): modules, whether it lies across the car, its mark
for (const [count, sizes, across, mark, sure] of [[110, [22, 22, 22, 22, 22], true, null, 'medium for a Model S, low for a Model X'], [108, [26, 28, 28, 26], false, 'Probable layout', 'low, from a single report'], [92, [23, 23, 23, 23], false, 'Estimated layout', 'low']]) {
  test(`--pack-bricks ${count}: ${sizes.length} modules of ${[...new Set(sizes)].join(' and ')}${across ? ', lying across the car' : ''}${mark ? `, marked "${mark}"` : ''}`, { skip, timeout: 180000 }, async () => {
    const server = await devServer(['--freeze-clock', '--pack-bricks', String(count)]);
    const browser = await playwright.chromium.launch();
    try {
      for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
        const { page, context, errors } = await open(browser, server.origin, 'c1', { viewport });
        const c = await page.evaluate(card);
        assert.deepEqual(c.strips.map((s) => s.length), sizes);
        assert.deepEqual(c.strips.flat(), Array.from({ length: count }, (_, i) => i + 1), 'numbered in order by default');
        assert.equal(c.seq, 0);
        assert.equal(await page.locator('.pk-pack.is-across').count(), across ? 1 : 0);
        if (mark) assert.equal(await page.locator('.pk-flag').innerText(), mark);
        else assert.equal(await page.locator('.pk-flag').count(), 0);
        assert.ok(c.text.includes(`How sure: ${sure}.`), c.text);
        assert.ok(c.overflow <= 1, `a horizontal scroll of ${c.overflow} px`);
        // the lowest and highest brick's ring is raised over the next tile, which would paint over its edge in the thin rows
        const raised = await page.evaluate(() => [...document.querySelectorAll('.bat-pack .pk-b.is-min, .bat-pack .pk-b.is-max')].map((t) => getComputedStyle(t).zIndex));
        assert.ok(raised.length > 0 && raised.every((z) => Number(z) >= 1), JSON.stringify(raised));
        if (across) {
          // the modules are stacked front to rear, each as wide as the pack, each brick a thin row running side to side
          const g = await page.evaluate(() => [...document.querySelectorAll('.bat-pack .pk-strip')].map((s) => { const r = s.getBoundingClientRect(), b = s.querySelector('.pk-b').getBoundingClientRect(); return { top: r.top, bottom: r.bottom, width: r.width, bw: b.width, bh: b.height }; }));
          for (let i = 1; i < g.length; i++) assert.ok(g[i].top >= g[i - 1].bottom - 1, 'front to rear');
          // (a thin row on a wide screen; on the phone every row is a tap target of at least 24 px)
          assert.ok(g.every((x) => Math.abs(x.bw - x.width) <= 1 && (viewport.width === 390 ? x.bh >= 24 : x.bh < 24)), JSON.stringify(g[0]));
          if (viewport.width === 390) {
            const rows = await page.evaluate(() => [...document.querySelectorAll('.bat-pack .pk-b')].map((t) => t.getBoundingClientRect().height));
            assert.equal(rows.length, count);
            assert.ok(Math.min(...rows) >= 24, `a row ${Math.min(...rows)} px tall`);
          }
          assert.match(await page.locator('.pk-cap').first().innerText(), /^Module 1 · 22 bricks$/);
          await page.locator('.pk-b[data-n="100"]').hover();
          assert.match(await page.locator('.pk-read').innerText(), /^Brick 100: /);
        } else if (viewport.width === 390) {
          assert.ok(Math.min(...c.heights) >= 24, `a tile ${Math.min(...c.heights)} px tall`);
        }
        assert.deepEqual(errors, []);
        await context.close();
      }
    } finally { await browser.close(); await server.stop(); }
  });
}

test('a pack with no published layout (64 bricks): the plain numbered grid and a note that says so, no numbering choices', { skip, timeout: 180000 }, async () => {
  const server = await devServer(['--freeze-clock', '--pack-bricks', '64']);
  const browser = await playwright.chromium.launch();
  try {
    const { page, context, errors } = await open(browser, server.origin, 'c1');
    const c = await page.evaluate(card);
    assert.equal(c.seq, 64);
    assert.deepEqual(c.strips, []);
    assert.equal(await page.locator('.pk-end').count(), 0, 'no front or rear for a layout that is not known');
    assert.match(c.text, /Layout not published for this pack \(64 bricks\)/);
    assert.match(c.text, /The brick numbers on the tiles are always the car’s own\./);
    assert.equal(await page.locator('.pk-orient').isVisible(), false, 'nothing to number differently');
    assert.deepEqual(errors, []);
    await context.close();
  } finally { await browser.close(); await server.stop(); }
});

test('the numbering choices: Brick 1 at and Modules numbered renumber the map, are kept for this car in this browser only, and the Overview follows', { skip, timeout: 240000 }, async () => {
  const server = await devServer();
  const browser = await playwright.chromium.launch();
  const KEY = (id) => `sentrymate.pack-orient.${id}`;
  try {
    const { page, context, errors } = await open(browser, server.origin, 'c1');
    const start = page.getByLabel('Brick 1 at'), order = page.getByLabel('Modules numbered');
    assert.equal(await start.inputValue(), 'front');
    assert.equal(await order.inputValue(), 'ltr');
    assert.deepEqual(await order.locator('option').allTextContents(), ['Left to right', 'Right to left']);
    assert.deepEqual(await start.locator('option').allTextContents(), ['Front', 'Rear']);
    assert.match(await page.locator('.pk-note').innerText(), /modules numbered left to right, brick 1 at the front of each module/);
    // brick 1 at the rear: the same bricks upside down in each module, the modules as they were
    await start.selectOption('rear');
    let c = await page.evaluate(card);
    assert.deepEqual(c.strips.map((s) => [s[0], s[s.length - 1]]), [[23, 1], [48, 24], [73, 49], [96, 74]]);
    assert.match(await page.locator('.pk-note').innerText(), /brick 1 at the rear of each module/);
    // modules numbered right to left: the left module is number 4 (bricks 74 to 96)
    await order.selectOption('rtl');
    c = await page.evaluate(card);
    assert.deepEqual(c.strips.map((s) => [s[0], s[s.length - 1]]), [[96, 74], [73, 49], [48, 24], [23, 1]]);
    assert.deepEqual(await page.locator('.pk-strip').evaluateAll((els) => els.map((e) => e.getAttribute('aria-label'))), ['Module 4, bricks 74 to 96', 'Module 3, bricks 49 to 73', 'Module 2, bricks 24 to 48', 'Module 1, bricks 1 to 23']);
    assert.deepEqual(c.strips.map((s) => s.length), [23, 25, 25, 23], 'the shapes stay');
    assert.match(await page.locator('.pk-note').innerText(), /modules numbered right to left, brick 1 at the rear/);
    assert.equal(await page.locator('.pk-b').count(), 96, 'still one tile per brick');
    assert.equal(await page.locator('.pk-b[tabindex="0"]').count(), 1, 'still one tab stop');
    // the readout of a brick is the car's own number whatever the choice
    await page.locator('.pk-b[data-n="1"]').hover();
    assert.match(await page.locator('.pk-read').innerText(), /^Brick 1: /);
    // kept in this browser under the car's id, nothing for another car
    const stored = await page.evaluate(() => Object.fromEntries(Object.entries(localStorage).filter(([k]) => k.startsWith('sentrymate.pack-orient.'))));
    assert.deepEqual(stored, { [KEY('c1')]: JSON.stringify({ start: 'rear', order: 'rtl' }) });
    // no request carries the choice: it is not sent to the server
    // a reload keeps it
    await page.reload();
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'battery', null, { timeout: 30000 });
    await page.waitForSelector('.bat-pack .pk-b');
    assert.equal(await page.getByLabel('Brick 1 at').inputValue(), 'rear');
    assert.equal(await page.getByLabel('Modules numbered').inputValue(), 'rtl');
    assert.deepEqual((await page.evaluate(card)).strips.map((s) => s[0]), [96, 73, 48, 23]);
    // the Overview's Vehicle view draws the same numbering (module 1 at the right, brick 1 at the rear)
    await page.goto(`${server.origin}/cars/c1`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'car' && document.querySelector('.veh-module'), null, { timeout: 30000 });
    const view = await page.evaluate(() => [...document.querySelectorAll('.veh .veh-module')].map((g) => [Number(g.dataset.module), Number(/\d+/.exec(g.querySelector('rect.veh-b title').textContent)[0])]));
    assert.deepEqual(view, [[4, 96], [3, 73], [2, 48], [1, 23]]);
    // another car (c2) in the same browser is not changed
    await page.goto(`${server.origin}/cars/c2/battery`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'battery', null, { timeout: 30000 });
    await page.waitForSelector('.bat-pack .pk-b');
    assert.equal(await page.getByLabel('Brick 1 at').inputValue(), 'front');
    assert.deepEqual((await page.evaluate(card)).strips.map((s) => s[0]), [1, 26, 54, 82]);
    // going back to the defaults forgets the choice
    await page.goto(`${server.origin}/cars/c1/battery`);
    await page.waitForSelector('.bat-pack .pk-b');
    await page.getByLabel('Brick 1 at').selectOption('front');
    await page.getByLabel('Modules numbered').selectOption('ltr');
    assert.deepEqual(await page.evaluate(() => Object.keys(localStorage).filter((k) => k.startsWith('sentrymate.pack-orient.'))), []);
    assert.deepEqual((await page.evaluate(card)).strips.map((s) => s[0]), [1, 24, 49, 74]);
    assert.deepEqual(errors, []);
    await context.close();
  } finally { await browser.close(); await server.stop(); }
});

test('the numbering choices of the pack lying across (110): modules numbered front to rear or rear to front', { skip, timeout: 180000 }, async () => {
  const server = await devServer(['--freeze-clock', '--pack-bricks', '110']);
  const browser = await playwright.chromium.launch();
  try {
    const { page, context, errors } = await open(browser, server.origin, 'c1');
    assert.deepEqual(await page.getByLabel('Modules numbered').locator('option').allTextContents(), ['Front to rear', 'Rear to front'], 'there is no left or right to number them by');
    assert.deepEqual((await page.evaluate(card)).strips.map((s) => s[0]), [1, 23, 45, 67, 89]);
    await page.getByLabel('Modules numbered').selectOption('rtl');
    assert.deepEqual((await page.evaluate(card)).strips.map((s) => s[0]), [89, 67, 45, 23, 1]);
    assert.match(await page.locator('.pk-note').innerText(), /modules numbered rear to front/);
    await page.getByLabel('Brick 1 at').selectOption('rear');
    assert.deepEqual((await page.evaluate(card)).strips[0].slice(0, 2), [110, 109]);
    assert.deepEqual(errors, []);
    await context.close();
  } finally { await browser.close(); await server.stop(); }
});

test('an asleep car: the map is dimmed and says Last known with its age', { skip, timeout: 180000 }, async () => {
  const server = await devServer(['--freeze-clock', '--now-scene', 'asleep']);
  const browser = await playwright.chromium.launch();
  try {
    const { page, context, errors } = await open(browser, server.origin, 'c1');
    const c = await page.evaluate(card);
    assert.equal(c.tiles, 96);
    assert.equal(c.stale, true);
    assert.match(c.side, /^Last known · .*ago/, c.side);
    assert.match(c.text, /The car is asleep: these are the voltages it sent last/);
    assert.equal(await page.locator('.pk-pack.is-stale').evaluate((e) => getComputedStyle(e).opacity), '0.55');
    assert.deepEqual(errors, []);
    await context.close();
  } finally { await browser.close(); await server.stop(); }
});

test('a car that never sent bricks: it says so, with no tiles', { skip, timeout: 180000 }, async () => {
  const server = await devServer(['--freeze-clock', '--now-scene', 'never-seen']);
  const browser = await playwright.chromium.launch();
  try {
    const { page, context, errors } = await open(browser, server.origin, 'c1');
    const c = await page.evaluate(card);
    assert.equal(c.tiles, 0);
    assert.match(c.text, /No brick voltages yet: the car sends them on its CAN bus \(SMO\) while it is awake\./);
    assert.doesNotMatch(c.text, /0\.0000/);
    assert.deepEqual(errors, []);
    await context.close();
  } finally { await browser.close(); await server.stop(); }
});

test('a brick with no reading is an empty tile, never 0 V', { skip, timeout: 180000 }, async () => {
  const server = await devServer();
  const browser = await playwright.chromium.launch();
  try {
    const { page, context, errors } = await open(browser, server.origin, 'c1', {
      prepare: async (p) => {
        // brick 5 said it has no reading (and no live event brings the true value back)
        await p.route('**/api/v1/events**', (r) => r.abort());
        await p.route('**/api/v1/cars/c1/now', async (route) => {
          const r = await route.fetch();
          const j = await r.json();
          j.bricks.v[4] = null;
          await route.fulfill({ response: r, json: j });
        });
      },
    });
    const c = await page.evaluate(card);
    assert.equal(c.empty, 1);
    assert.equal(await page.locator('.pk-b[data-n="5"]').getAttribute('class').then((x) => /is-empty/.test(x)), true);
    assert.equal(c.labels[4], 'Brick 5: no reading');
    assert.doesNotMatch(c.text + c.labels.join(' '), /0\.0000/);
    await page.locator('.pk-b[data-n="5"]').hover();
    assert.equal(await page.locator('.pk-read').innerText(), 'Brick 5: no reading');
    assert.equal(c.min + c.max, 2, 'the extremes are of the bricks that have a reading');
    assert.deepEqual(errors, []);
    await context.close();
  } finally { await browser.close(); await server.stop(); }
});

test('the clock running: a brick’s voltage changes on the open page, with no reload', { skip, timeout: 240000 }, async () => {
  const server = await devServer(['--sse-interval-ms', '500']);
  const browser = await playwright.chromium.launch();
  try {
    const { page, context, errors } = await open(browser, server.origin, 'c1');
    await page.evaluate(() => { window.__same_page = true; });
    const first = (await page.evaluate(card)).labels;
    // (the mock's brick noise changes every 5 s)
    await page.waitForFunction((was) => [...document.querySelectorAll('.bat-pack .pk-b')].map((b) => b.getAttribute('aria-label')).join('|') !== was, first.join('|'), { timeout: 60000 });
    const next = await page.evaluate(card);
    assert.equal(next.tiles, 96);
    assert.notDeepEqual(next.labels, first);
    assert.equal(await page.evaluate(() => window.__same_page === true), true, 'the page was not loaded again');
    assert.match(next.side, /^Live$/);
    assert.deepEqual(errors, []);
    await context.close();
  } finally { await browser.close(); await server.stop(); }
});

test('the keyboard: the tiles are one tab stop, the arrows move along the series order, Enter and Space keep a brick', { skip, timeout: 180000 }, async () => {
  const server = await devServer();
  const browser = await playwright.chromium.launch();
  try {
    const { page, context, errors } = await open(browser, server.origin, 'c1');
    assert.equal(await page.locator('.bat-pack .pk-b[tabindex="0"]').count(), 1, 'a single tab stop, not 96');
    assert.equal(await page.locator('.bat-pack .pk-b[role="button"]').count(), 96);
    await page.locator('.bat-pack .pk-b[tabindex="0"]').focus();
    assert.match(await page.locator('.pk-read').innerText(), /^Brick 1: /, 'focusing a brick reads it');
    await page.keyboard.press('ArrowDown');
    assert.match(await page.locator('.pk-read').innerText(), /^Brick 2: /);
    await page.keyboard.press('ArrowRight');
    assert.match(await page.locator('.pk-read').innerText(), /^Brick 3: /);
    await page.keyboard.press('ArrowUp');
    assert.match(await page.locator('.pk-read').innerText(), /^Brick 2: /);
    await page.keyboard.press('End');
    assert.match(await page.locator('.pk-read').innerText(), /^Brick 96: /);
    await page.keyboard.press('ArrowDown');
    assert.match(await page.locator('.pk-read').innerText(), /^Brick 96: /, 'the last brick has no next one');
    await page.keyboard.press('Home');
    assert.match(await page.locator('.pk-read').innerText(), /^Brick 1: /);
    // Enter keeps the brick, the same key again lets it go; Space does the same
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('Enter');
    assert.equal(await page.locator('.pk-b.is-on').count(), 1);
    assert.equal(await page.locator('.pk-b.is-on').getAttribute('data-n'), '2');
    assert.equal(await page.locator('.pk-b[data-n="2"]').getAttribute('aria-pressed'), 'true');
    await page.keyboard.press('End');
    assert.match(await page.locator('.pk-read').innerText(), /^Brick 96: /, 'the brick under the focus first');
    await page.keyboard.press('Home');
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('Space');
    assert.equal(await page.locator('.pk-b.is-on').count(), 0);
    assert.equal(await page.locator('.pk-b[data-n="2"]').getAttribute('aria-pressed'), 'false');
    // one Tab leaves the pack for the next control, and the readout goes back to what is kept
    await page.keyboard.press('Tab');
    assert.equal(await page.evaluate(() => !!document.activeElement?.closest?.('.pk-b')), false);
    assert.equal(await page.locator('.pk-read').innerText(), 'Point at, tap or focus a brick for its voltage.');
    assert.deepEqual(errors, []);
    await context.close();
  } finally { await browser.close(); await server.stop(); }
});

test('the keyboard follows the drawn order once the numbering is changed: Down goes to the brick drawn below, Right to the module drawn to the right', { skip, timeout: 180000 }, async () => {
  const server = await devServer();
  const browser = await playwright.chromium.launch();
  try {
    const { page, context, errors } = await open(browser, server.origin, 'c1');
    const at = async () => (await page.locator('.pk-read').innerText()).match(/^Brick (\d+): /)?.[1];
    // brick 1 at the rear: module 1 is drawn 23 down to 1, so Down from brick 10 reaches brick 9 and Up brick 11
    await page.getByLabel('Brick 1 at').selectOption('rear');
    await page.locator('.pk-b[data-n="10"]').focus();
    assert.equal(await at(), '10');
    await page.keyboard.press('ArrowDown');
    assert.equal(await at(), '9');
    await page.keyboard.press('ArrowUp');
    await page.keyboard.press('ArrowUp');
    assert.equal(await at(), '11');
    await page.keyboard.press('Home');
    assert.equal(await at(), '23', 'Home is the first brick drawn');
    await page.keyboard.press('ArrowUp');
    assert.equal(await at(), '23', 'nothing is drawn before it');
    await page.keyboard.press('End');
    assert.equal(await at(), '74', 'End is the last brick drawn');
    // modules numbered right to left: the last brick of the module drawn first goes on to the module drawn to its right
    await page.getByLabel('Brick 1 at').selectOption('front');
    await page.getByLabel('Modules numbered').selectOption('rtl');
    await page.locator('.pk-b[data-n="96"]').focus();
    assert.equal(await at(), '96');
    await page.keyboard.press('ArrowRight');
    assert.equal(await at(), '49', 'the module to its right is module 3, drawn next');
    await page.keyboard.press('ArrowLeft');
    assert.equal(await at(), '96');
    assert.deepEqual(errors, []);
    await context.close();
  } finally { await browser.close(); await server.stop(); }
});

test('a delta that changes nothing the card shows draws nothing again; a new state does',{ skip, timeout: 180000 }, async () => {
  const server = await devServer(['--freeze-clock', '--now-scene', 'asleep']);
  const browser = await playwright.chromium.launch();
  try {
    const { page, context, errors } = await open(browser, server.origin, 'c1', {
      prepare: (p) => p.addInitScript(() => {
        // a stream the test drives by hand: window.__emit('now', { car, now })
        const listeners = new Map();
        window.__emit = (type, data) => { for (const f of listeners.get(type) || []) f({ data: JSON.stringify(data), lastEventId: '' }); };
        window.EventSource = class {
          constructor() { setTimeout(() => window.__emit('open', null), 0); }
          addEventListener(type, f) { listeners.set(type, [...(listeners.get(type) || []), f]); }
          close() {}
        };
      }),
    });
    const c = await page.evaluate(card);
    assert.match(c.text, /The car is asleep: these are the voltages it sent last/);
    await page.evaluate(() => {
      window.__changes = 0;
      new MutationObserver((list) => { window.__changes += list.length; }).observe(document.querySelector('.bat-pack'), { subtree: true, childList: true, characterData: true, attributes: true });
    });
    // twenty seconds of the car driving off to nowhere: its speed and position, no bricks, no state
    await page.evaluate(() => { for (let i = 0; i < 20; i++) window.__emit('now', { car: 'c1', now: { at_ms: 1_000_000 + i, drive: { speed_kmh: { value: i, at_ms: 1_000_000 + i } } } }); });
    await page.waitForTimeout(300);
    assert.equal(await page.evaluate(() => window.__changes), 0, 'the summary, the side label and the status line were left alone');
    // the car wakes up: that is a change to show
    await page.evaluate(() => window.__emit('now', { car: 'c1', now: { state: 'parked' } }));
    await page.waitForTimeout(300);
    assert.ok(await page.evaluate(() => window.__changes) > 0, 'a new state is drawn');
    assert.deepEqual(errors, []);
    await context.close();
  } finally { await browser.close(); await server.stop(); }
});
