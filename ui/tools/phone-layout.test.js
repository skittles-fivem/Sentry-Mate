// The pages on a phone, measured in Chromium on the dev API server, 390 px wide and 634 px wide at an Interface size of
// 160 % (set in the account):
//   - the Overview's map buttons stand under the map, the credit is one line high, and "Live" has no blank line under it;
//   - a drive's battery bar keeps its room, its cards do not cover the route, and a charge's place stands above its map;
//   - a select has one arrow, in the middle at any height; the figures of a summary stand in even columns, not touching;
//   - the texts of stacked panels start at one distance from the edge;
//   - the bars of a list all have the same room, here and on a desktop, where a number column's word ends over its numbers.
// And without a browser: no style sheet asks for the window's width in a media query. There 1rem is always 16 px, so such
// a rule is wrong at every other Interface size (app.css says how: container queries in rem).
// Run: node --test ui/tools/phone-layout.test.js. The page parts are skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const WEB = path.join(UI_DIR, 'packs', 'instrument', 'web');
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const OPTS = { skip: !playwright && 'Playwright is not installed', timeout: 180000 };

const PHONE = { viewport: { width: 390, height: 844 }, deviceScaleFactor: 3, isMobile: true, hasTouch: true };
const WIDE = { viewport: { width: 634, height: 1000 }, deviceScaleFactor: 2, isMobile: true, hasTouch: true };
const VIEWS = [['390 px', PHONE, null], ['634 px at 160 %', WIDE, 160]];

async function withServer(args, f) {
  const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'), '--port', '0', ...args],
    { cwd: path.dirname(UI_DIR), stdio: ['ignore', 'pipe', 'ignore'] });
  const browser = await playwright.chromium.launch();
  try {
    const origin = await new Promise((resolve, reject) => {
      let out = '';
      const timer = setTimeout(() => reject(new Error('no dev server in 60 s')), 60000);
      child.stdout.on('data', (d) => { out += d; const m = /listening on (http:\/\/\S+?)\/?\s/.exec(out); if (m) { clearTimeout(timer); resolve(m[1]); } });
    });
    await f({ browser, origin });
  } finally { await browser.close(); child.kill('SIGTERM'); }
}

async function open(browser, origin, at, id, view = PHONE, size = null) {
  const context = await browser.newContext({ ...view, serviceWorkers: 'block' });
  await context.route(/^https?:\/\/(?!127\.0\.0\.1)/, (r) => r.abort()); // nothing leaves the machine
  if (size) {
    const saved = await context.request.patch(`${origin}/api/v1/me/preferences`, { headers: { 'X-Sentry-Mate': '1' }, data: { interface_size: size, follow_screen: false } });
    assert.equal(saved.status(), 200);
  }
  const page = await context.newPage();
  await page.goto(origin + at);
  await page.waitForFunction((x) => document.documentElement.dataset.ready === x, id, { timeout: 30000 });
  await page.waitForTimeout(500); // late parts, and the page set on whole pixels
  return page;
}
const box = (page, sel) => page.locator(sel).filter({ visible: true }).first().boundingBox();
const over = (a, b) => a.x < b.x + b.width - 0.5 && b.x < a.x + a.width - 0.5 && a.y < b.y + b.height - 0.5 && b.y < a.y + a.height - 0.5;
const rootSize = (page) => page.evaluate(() => parseFloat(getComputedStyle(document.documentElement).fontSize) / 16);
const finished = async (page, origin, kind) => {
  const answer = await (await page.request.get(`${origin}/api/v1/cars/c1/${kind}?limit=25`)).json();
  return Object.values(answer).find(Array.isArray).find((x) => !x.flags?.in_progress && x.end_ms != null).id;
};

test('no style sheet has a media query on the width of the window', () => {
  const files = ['app.css', 'first.css', ...fs.readdirSync(path.join(WEB, 'pages')).filter((f) => f.endsWith('.css')).map((f) => path.join('pages', f))];
  assert.ok(files.length > 10);
  const wrong = files.flatMap((f) => [...fs.readFileSync(path.join(WEB, f), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '').matchAll(/@media[^{]*\bwidth\b[^{]*/g)].map(([rule]) => `${f}: ${rule.trim()}`));
  assert.deepEqual(wrong, []);
});

for (const [name, view, size] of VIEWS) {
  test(`${name}: the Overview's map buttons stand under the map, and its figures keep their columns`, OPTS, () => withServer(['--freeze-clock'], async ({ browser, origin }) => {
    const page = await open(browser, origin, '/cars/c1', 'car', view, size);
    await page.locator('.now-hero .map').scrollIntoViewIfNeeded();
    await page.locator('.now-hero .car-marker').first().waitFor({ timeout: 20000 });
    await page.waitForTimeout(500);
    const map = await box(page, '.now-hero .map'), tools = await box(page, '.now-hero .map-tools'), em = await rootSize(page);
    assert.ok(!over(tools, map), 'the buttons are not on the map');
    assert.ok(tools.y >= map.y + map.height - 1, 'they stand under it');
    const credit = page.locator('.now-hero .maplibregl-ctrl-attrib').filter({ visible: true });
    if (await credit.count()) {
      const c = await credit.first().evaluate((e) => ({ high: e.getBoundingClientRect().height, words: (e.querySelector('.maplibregl-ctrl-attrib-inner') || e).getBoundingClientRect().height }));
      assert.ok(c.high - c.words <= 14 * em, `the credit's band is ${c.high} px high, its words ${c.words}`);
    }
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'the page is as wide as the screen');
  }));

  test(`${name}: a drive's battery bar keeps its room, and nothing stands on its route`, OPTS, () => withServer(['--freeze-clock'], async ({ browser, origin }) => {
    const first = await open(browser, origin, '/cars/c1/drives', 'drives', view, size);
    const page = await open(browser, origin, `/cars/c1/drives/${await finished(first, origin, 'drives')}`, 'drive', view, size);
    assert.ok((await box(page, '.drive-soc .bar')).width >= 60 * await rootSize(page) * 0.9, 'the bar is a bar');
    await page.locator('.drive-layout .map').scrollIntoViewIfNeeded();
    await page.waitForTimeout(500);
    const map = await box(page, '.drive-layout .map');
    for (const card of ['.route-legend', '.route-colour']) assert.ok(!over(await box(page, card), map), `${card} is not on the map`);
    const pins = await page.locator('.drive-layout .maplibregl-marker.route-pin').all(), feet = await page.locator('.drive-layout .maplibregl-ctrl-attrib, .drive-layout .map-style').filter({ visible: true }).all();
    assert.equal(pins.length, 2);
    for (const pin of pins) {
      const p = await pin.boundingBox();
      assert.ok(p.x >= map.x - 1 && p.y >= map.y - 1 && p.x + p.width <= map.x + map.width + 1 && p.y + p.height <= map.y + map.height + 1, 'the pin is on the map');
      for (const f of feet) assert.ok(!over(p, await f.boundingBox()), 'the pin is clear of the map\'s foot');
    }
  }));
}

test('live, the Overview\'s status has no blank line under it', OPTS, () => withServer(['--live-now', 'live'], async ({ browser, origin }) => {
  const page = await open(browser, origin, '/cars/c1', 'car');
  await page.locator('.now-live[data-state="live"]').first().waitFor({ timeout: 20000 });
  assert.ok((await box(page, '.now-live[data-state="live"]')).height - (await box(page, '.now-live[data-state="live"] .pill')).height <= 2);
}));

test('a charge: its place stands above the map', OPTS, () => withServer(['--freeze-clock'], async ({ browser, origin }) => {
  const first = await open(browser, origin, '/cars/c1/charges', 'charges');
  const page = await open(browser, origin, `/cars/c1/charges/${await finished(first, origin, 'charges')}`, 'charge');
  const map = await box(page, '.charge-map > .map'), place = await box(page, '.charge-place');
  assert.ok(place.y + place.height <= map.y + 1, JSON.stringify({ map, place }));
}));

test('a select has one arrow, in the middle of the field', OPTS, () => withServer(['--freeze-clock'], async ({ browser, origin }) => {
  const page = await open(browser, origin, '/cars/c1/charges', 'charges');
  const looks = await page.locator('main select.select:not([multiple])').evaluateAll((l) => l.map((e) => { const s = getComputedStyle(e); return [s.backgroundImage.match(/gradient\(/g)?.length, s.backgroundPositionY]; }));
  assert.ok(looks.length > 0);
  for (const l of looks) assert.deepEqual(l, [1, '50%']);
}));

test('the summaries of Drives and Charges: even columns that do not touch', OPTS, () => withServer(['--freeze-clock'], async ({ browser, origin }) => {
  let page = await open(browser, origin, '/cars/c1/drives', 'drives');
  const x = await page.locator('.drives-metrics .metric-label').evaluateAll((l) => l.map((e) => e.getBoundingClientRect().left));
  assert.ok(x.length >= 4 && Math.abs(x[1] - x[3]) < 1 && Math.abs(x[0] - x[2]) < 1, x.join());
  page = await open(browser, origin, '/cars/c1/charges', 'charges');
  const gap = await page.locator('.charges-summary .metric').evaluateAll((l) => {
    const b = l.map((e) => e.getBoundingClientRect()), out = [];
    for (const p of b) for (const q of b) if (q.left > p.left && q.top < p.bottom && p.top < q.bottom) out.push(q.left - p.right);
    return Math.min(...out);
  });
  assert.ok(gap >= 12, `${gap} px between the columns`);
}));

test('All cars in your own order, its longest note under the filters, is as wide as the phone', OPTS, () => withServer(['--freeze-clock'], async ({ browser, origin }) => {
  const page = await open(browser, origin, '/?sort=custom', 'fleet');
  assert.match(await page.locator('.toolbar-note').innerText(), /^Pinned cars first/);
  const [note, wide] = await page.evaluate(() => [document.querySelector('.toolbar-note').getBoundingClientRect().right, document.documentElement.scrollWidth]);
  assert.ok(note <= PHONE.viewport.width && wide <= PHONE.viewport.width, `${note} ${wide}`);
}));

test('bars of one list have one length to fill; on a desktop a number column\'s word ends where its numbers do', OPTS, () => withServer(['--freeze-clock'], async ({ browser, origin }) => {
  for (const view of [PHONE, { viewport: { width: 1440, height: 900 } }]) {
    const page = await open(browser, origin, '/cars/c1/drives', 'drives', view);
    const charges = await open(browser, origin, '/cars/c1/charges', 'charges', view);
    for (const [p, list] of [[page, '.hbars'], [charges, '.band-list']]) {
      await p.locator(`${list} .hbar`).first().waitFor({ state: 'attached', timeout: 20000 });
      const lists = await p.locator('.hbars').evaluateAll((l) => l.map((ul) => new Set([...ul.querySelectorAll('.hbar')].map((e) => { const b = e.getBoundingClientRect(); return `${b.left.toFixed(1)} ${b.width.toFixed(1)}`; })).size));
      assert.ok(lists.length && lists.every((n) => n === 1), lists.join());
    }
    if (view === PHONE) continue;
    const off = await page.locator('.drives-table th.is-num .tbl-sort').filter({ visible: true }).evaluateAll((l) => l.map((b) => {
      const word = document.createRange(), th = b.closest('th'), cs = getComputedStyle(th);
      word.selectNodeContents([...b.childNodes].find((n) => n.textContent.trim()));
      return Math.abs(th.getBoundingClientRect().right - parseFloat(cs.paddingRight) - word.getBoundingClientRect().right);
    }));
    assert.ok(off.length && off.every((d) => d <= 2), off.join());
  }
}));

test('the texts of stacked panels start 16 px in from the edge', OPTS, () => withServer(['--freeze-clock'], async ({ browser, origin }) => {
  for (const [at, id] of [['/cars/c1', 'car'], ['/cars/c1/charges', 'charges'], ['/cars/c1/drives', 'drives'], ['/cars/c1/battery', 'battery'], ['/travel', 'travel']]) {
    const page = await open(browser, origin, at, id);
    const pads = await page.locator('main :is(.panel-pad, .charts-panel, .charges-summary, .trip-charts, .gauge-panel, .tl-panel, .tv-map-head, .tv-map-help, .tbl-note)').filter({ visible: true })
      .evaluateAll((l) => [...new Set(l.map((e) => getComputedStyle(e).paddingLeft))]);
    assert.ok(pads.length <= 1 && (!pads.length || pads[0] === '16px'), `${at}: ${pads.join()}`);
  }
}));

test('the only time under a short strip stays on the screen, wherever in the window it is', OPTS, () => withServer(['--freeze-clock'], async ({ browser, origin }) => {
  const midnight = 1794816000000, MIN = 60000; // Nov 16 in the car's zone (Pacific time), before the held clock
  for (const [from, to] of [[midnight, midnight + 13 * MIN], [midnight - 7 * MIN, midnight + 6 * MIN], [midnight - 13 * MIN, midnight + MIN]]) {
    const page = await open(browser, origin, `/cars/c1/trip?from=${from}&to=${to}`, 'trip');
    const axis = page.locator('.tl-axis').first();
    await axis.waitFor({ state: 'attached', timeout: 20000 });
    const got = await axis.evaluate((e) => ({ box: e.getBoundingClientRect().toJSON(), labels: [...e.children].map((s) => s.getBoundingClientRect().toJSON()) }));
    assert.equal(got.labels.length, 1, `${from}: one time`);
    assert.ok(got.labels[0].width > 0 && got.labels[0].left >= got.box.left - 1 && got.labels[0].right <= got.box.right + 1, JSON.stringify(got));
    await page.context().close();
  }
}));

test('small links take a press 20 px over and under their middle, and none takes the press of the next', OPTS, () => withServer(['--freeze-clock'], async ({ browser, origin }) => {
  const page = await open(browser, origin, '/cars/c1', 'car');
  // what is pressed on the middle of each, and 20 px over and under it: the control itself?
  const presses = (sel) => page.locator(sel).filter({ visible: true }).evaluateAll((l) => l.map((e) => {
    e.scrollIntoView({ block: 'center', behavior: 'instant' });
    const b = e.getBoundingClientRect();
    return [-20, 0, 20].map((dy) => document.elementFromPoint(b.left + b.width / 2, b.top + b.height / 2 + dy)?.closest('a, button') === e);
  }));
  await page.locator('.car-fw-links > .link').first().waitFor({ timeout: 20000 });
  assert.deepEqual(await presses('.car-fw-links > .link'), [[true, true, true], [true, true, true]]);
  // (the links in the rows around it keep their own middle)
  const around = await presses('.kv-row:not(:has(.car-fw-links)) dd a.link');
  assert.ok(around.length && around.every((p) => p[1]), JSON.stringify(around));
  await page.locator('.top-car').click();
  await page.locator('.sw-all').waitFor();
  await page.waitForTimeout(500); // (the sheet has come up)
  assert.deepEqual(await presses('.sw-all'), [[true, true, true]]);
}));
