// The blue Updating tag of a car that installs a software update (pages/car.js updatingTag, pages/fleet.js): under the
// battery's gauge on the Overview, first and beside the cable's, still, with the version in its title and its age once the last word of it is old (the car restarts
// and is silent meanwhile); a small one in the car list. Gone once the word is off, stale or 2 hours old, never on a sold car.
// The Software update row and the awake reason say the same.
// Run: node --test ui/tools/updating-tag.test.js. Skipped without Playwright.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const OPTS = { skip: !playwright && 'Playwright is not installed', timeout: 240000 };
const MIN = 60000, VERSION = '2026.38.4';
const WIDE = { viewport: { width: 1440, height: 900 } };
const phone = (width) => ({ viewport: { width, height: 844 }, isMobile: true, hasTouch: true });

async function withServer(more, run) {
  const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'), '--port', '0', ...more], { cwd: path.dirname(UI_DIR), stdio: ['ignore', 'pipe', 'ignore'] });
  let browser = null;
  try {
    const origin = await new Promise((resolve, reject) => {
      let out = '';
      const timer = setTimeout(() => reject(new Error('no dev server in 60 s')), 60000);
      child.stdout.on('data', (d) => { out += d; const m = /listening on (http:\/\/\S+?)\/?\s/.exec(out); if (m) { clearTimeout(timer); resolve(m[1]); } });
    });
    browser = await playwright.chromium.launch();
    await run(browser, origin);
  } finally { if (browser) await browser.close(); child.kill('SIGTERM'); }
}

/** The Overview of `car` with `install` ({ on, old, stale } or null) as its `off_can.update_installing`. */
async function overview(browser, origin, install, { size = WIDE, service = false, waits = true, car = 'c1', clock = false } = {}) {
  const context = await browser.newContext(size);
  const page = await context.newPage();
  if (clock) await page.clock.install();
  let first = null;
  await page.route('**/api/v1/events', (r) => r.abort());
  await page.route(new RegExp(`/cars/${car}/now(\\?|$)`), async (r) => {
    const res = await r.fetch(), b = await res.json();
    first ??= Number(res.headers()['x-sentry-mate-now-ms']);
    const pair = (value, old, stale = false) => ({ value, at_ms: first - old, sources: [{ kind: 'tesla_api', label: 'Data from the Tesla API' }], stale });
    b.state = 'parked';
    b.awake_reasons = ['software_update'];
    b.off_can.update_installing = install && pair(install.on, install.old, install.stale);
    b.off_can.update_available = waits ? pair(true, 0) : null;
    b.off_can.update_version = pair(VERSION, 0);
    b.flags.service_mode = service ? pair(true, install.old) : null;
    delete b.flags.service_mode_plus;
    await r.fulfill({ response: res, json: b });
  });
  await page.goto(`${origin}/cars/${car}`);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 });
  const read = () => page.evaluate(() => {
    const box = (e) => { if (!e) return null; const r = e.getBoundingClientRect(); return { left: r.left, right: r.right, top: r.top, bottom: r.bottom, height: r.height }; };
    const e = document.querySelector('.gauge-status .pill--updating');
    const why = [...document.querySelectorAll('.why-list li')].map((x) => x.textContent).find((x) => /^Software update/.test(x)) || null;
    return {
      count: document.querySelectorAll('.pill--updating').length, tag: e && e.textContent.replace(/\s/g, ' '), title: e && e.title,
      moves: !!e && [e, ...e.children].some((x) => getComputedStyle(x).animationName !== 'none'),
      box: box(e), beside: [...document.querySelectorAll('.gauge-status .pill:not(.pill--updating)')].map(box), first: !!e && e.parentElement.firstElementChild === e,
      service: box(document.querySelector('h1 .pill--service')), spot: box(document.querySelector('.gauge-status')),
      wide: innerWidth, over: document.documentElement.scrollWidth - innerWidth, why, row: (/Installing(?: [\d.]+)?/.exec(document.body.textContent) || [null])[0],
    };
  });
  return { page, read, close: () => context.close() };
}

test('the Overview shows one steady blue Updating tag, with its version, its age and the same words in its cards', OPTS, () => withServer([], async (browser, origin) => {
  const look = async (install, opts) => { const o = await overview(browser, origin, install, opts); const got = await o.read(); await o.close(); return got; };
  const inside = (b, g) => b.left >= 0 && b.right <= g.wide && b.top >= g.spot.top - 1 && b.bottom <= g.spot.bottom + 1;

  const on = await look({ on: true, old: 1000 }, { service: true });
  assert.deepEqual([on.count, on.tag, on.moves, on.over <= 0], [1, 'Updating', false, true], JSON.stringify(on));
  assert.ok(on.title.includes(VERSION) && inside(on.box, on), JSON.stringify(on));
  assert.ok(Math.abs(on.box.height - on.service.height) < 1, `as high as the service tag: ${JSON.stringify(on)}`);
  assert.ok(on.first && on.beside.length && Math.abs(on.box.top - on.beside[0].top) < 1 && on.box.right <= on.beside[0].left, `on the line of the cable's: ${JSON.stringify(on)}`);
  assert.equal(on.row, `Installing ${VERSION}`);
  assert.match(on.why, /is installing an update/);

  // old, with an old service tag above, on phones: whole, apart, and nothing wider than the window
  for (const width of [320, 390, 430]) {
    const g = await look({ on: true, old: 22 * MIN }, { size: phone(width), service: true });
    const say = `${width} px: ${JSON.stringify(g)}`;
    assert.match(g.tag, /^Updating· 2[2-4] min ago$/, say);
    assert.ok(g.over <= 0 && inside(g.box, g) && g.service.left >= 0 && g.service.right <= g.wide, say);
    const a = g.box;
    for (const b of g.beside) assert.ok(a.right <= b.left + 0.5 || b.right <= a.left + 0.5 || a.bottom <= b.top + 0.5 || b.bottom <= a.top + 0.5, `the tags do not overlap, ${say}`);
  }

  // an install only the car itself told of: no input says an update waits
  assert.equal((await look({ on: true, old: 1000 }, { waits: false })).row, `Installing ${VERSION}`);

  // no install, or a word too old: no tag, and neither card says so
  for (const [name, install] of [['off', { on: false, old: 1000 }], ['not known', null], ['stale', { on: true, old: 1000, stale: true }], ['over 2 h', { on: true, old: 121 * MIN }]]) {
    const g = await look(install);
    assert.deepEqual([g.count, g.row], [0, null], `${name}: ${JSON.stringify(g)}`);
    // (the reason the server listed is a download, unless its own word was an install)
    if (install?.on) assert.equal(g.why, null, name);
    else assert.match(g.why, /is downloading an update/, name);
  }
  assert.equal((await look({ on: true, old: 1000 }, { car: 'c0' })).count, 0, 'a sold car');
}));

test('with nothing new from the car the tag tells its age by the clock, and goes after 2 hours', OPTS, () => withServer([], async (browser, origin) => {
  const o = await overview(browser, origin, { on: true, old: 1000 }, { clock: true });
  const first = await o.read();
  assert.deepEqual([first.tag, first.row], ['Updating', `Installing ${VERSION}`]);
  assert.match(first.why, /is installing an update/);
  // (an answer would tell the page the server's clock again, which did not move)
  await o.page.route('**/api/**', (r) => r.abort());
  await o.page.clock.fastForward(12 * MIN);
  await o.page.waitForFunction(() => /^Updating· \d+ min ago$/.test(document.querySelector('.gauge-status .pill--updating')?.textContent.replace(/\s/g, ' ')), null, { timeout: 10000, polling: 100 });
  await o.page.clock.fastForward(125 * MIN);
  await o.page.waitForFunction(() => !document.querySelector('.pill--updating'), null, { timeout: 10000, polling: 100 });
  // the cards beside it no longer say so either
  const last = await o.read();
  assert.deepEqual([last.row, last.why], [null, null], JSON.stringify(last));
  await o.close();
}));

test('the car list shows a small Updating tag on that car alone, at phone and desktop width', OPTS, () => withServer(['--now-scene', 'updating'], async (browser, origin) => {
  for (const size of [WIDE, phone(390), phone(320)]) {
    const context = await browser.newContext(size);
    const page = await context.newPage();
    await page.goto(`${origin}/`);
    await page.waitForFunction(() => document.documentElement.dataset.ready === 'fleet', null, { timeout: 30000 });
    await page.waitForSelector('.fleet-table .pill--updating', { timeout: 15000 });
    const got = await page.evaluate(() => [...document.querySelectorAll('.pill--updating')].map((e) => {
      const r = e.getBoundingClientRect();
      return { text: e.textContent, title: e.title, car: e.closest('tr').querySelector('a.car-name').getAttribute('href'), inside: r.left >= 0 && r.right <= innerWidth, over: document.documentElement.scrollWidth - innerWidth };
    }));
    assert.equal(got.length, 1, JSON.stringify(got));
    assert.ok(got[0].text === 'Updating' && got[0].title.includes(VERSION) && /\/cars\/c1(\?|$)/.test(got[0].car), JSON.stringify(got));
    assert.ok(got[0].inside && got[0].over <= 0, JSON.stringify(got));
    await context.close();
  }
}));
