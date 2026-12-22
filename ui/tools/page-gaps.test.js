// The gaps of every page, measured in Chromium on the dev API server, at a desktop, a laptop, a phone, a 4K screen at
// 125 % (a bigger text size, and sizes between two CSS pixels), a narrow window at 80 % and a wide dark one at 160 %:
//   - no note, table, chart, list or strip touches the block before it, and none stands two gaps away from it;
//   - the room between a page's head and its first block is the same on every page;
//   - no page is wider than the screen, and a table that fits its box is no wider than it (no scrollbar under it);
//   - a name or an address in a column that takes the spare room is not cut while its row has room;
//   - the name of a chart is never cut, and a search box shows all of its placeholder.
// Then single parts: the Overview's gauge, a drive's panel heads and its figures, Battery's range figures.
// Run: node --test ui/tools/page-gaps.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');
const { pathToFileURL } = require('url');

const UI_DIR = path.dirname(__dirname);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const opts = (timeout) => ({ skip: !playwright && 'Playwright is not installed', timeout });

const VIEWS = {
  desktop: { viewport: { width: 1440, height: 900 } },
  laptop: { viewport: { width: 1024, height: 768 } },
  phone: { viewport: { width: 390, height: 844 }, deviceScaleFactor: 3, isMobile: true, hasTouch: true },
  // 3840 x 2160 at 125 %: the page is drawn 1.306 times as big
  screen4k: { viewport: { width: 1440, height: 900 }, screen: { width: 3072, height: 1728 }, deviceScaleFactor: 1.25 },
  // the two ends of Interface size, one of them dark
  narrow: { viewport: { width: 640, height: 900 }, prefs: { interface_size: 80, follow_screen: false, theme: 'light' } },
  wide: { viewport: { width: 1920, height: 1080 }, prefs: { interface_size: 160, follow_screen: false, theme: 'dark' } },
};

function devServer(extra = []) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'), '--port', '0', '--freeze-clock', ...extra],
      { cwd: path.dirname(UI_DIR), stdio: ['ignore', 'pipe', 'ignore'] });
    let out = '';
    const timer = setTimeout(() => { child.kill('SIGKILL'); reject(new Error('no dev server in 60 s')); }, 60000);
    child.stdout.on('data', (d) => {
      out += d;
      const m = /listening on (http:\/\/\S+?)\/?\s/.exec(out);
      if (m) { clearTimeout(timer); resolve({ origin: m[1], stop: () => new Promise((r) => { child.once('exit', r); child.kill('SIGTERM'); }) }); }
    });
  });
}

async function withPage(view, f) {
  const server = await devServer();
  const browser = await playwright.chromium.launch({ ignoreDefaultArgs: ['--hide-scrollbars'] });
  try {
    const { prefs, ...device } = VIEWS[view];
    const context = await browser.newContext({ ...device, serviceWorkers: 'block' });
    await context.route(/^https?:\/\/(?!127\.0\.0\.1)/, (r) => r.abort()); // nothing leaves the machine
    if (prefs) {
      const saved = await context.request.patch(`${server.origin}/api/v1/me/preferences`, { headers: { 'X-Sentry-Mate': '1' }, data: prefs });
      assert.equal(saved.status(), 200);
    }
    const page = await context.newPage();
    const open = async (at) => {
      await page.goto(server.origin + at);
      await page.waitForFunction(() => document.documentElement.dataset.ready, null, { timeout: 30000 });
      await page.evaluate(() => document.fonts.ready.then(() => null));
      await page.waitForTimeout(400); // late parts, and the page set on whole pixels
    };
    const idOf = async (kind) => {
      const answer = await (await context.request.get(`${server.origin}/api/v1/cars/c1/${kind}?limit=25`)).json();
      return Object.values(answer).find(Array.isArray).find((x) => !x.flags?.in_progress && x.end_ms != null).id;
    };
    await f({ page, open, idOf });
  } finally {
    await browser.close();
    await server.stop();
  }
}

/** Every page with an account: each route of ui/shared/state.js with the car c1, one of its drives and one of its charges. */
async function addresses(idOf) {
  const { ROUTES } = await import(pathToFileURL(path.join(UI_DIR, 'shared', 'state.js')).href);
  const ids = { car: 'c1', drive: await idOf('drives'), charge: await idOf('charges') };
  return ROUTES.filter((r) => !['sign-in', 'setup'].includes(r.page)).map((r) => r.pattern.replace(/:(\w+)/g, (_, k) => encodeURIComponent(ids[k])));
}

/** What is wrong with the page as it is drawn now, and the room under its head (null without one). In the browser. */
function measure() {
  const root = document.documentElement, em = parseFloat(getComputedStyle(root).fontSize) / 16, main = document.querySelector('main'), bad = [];
  const shown = (e) => e.getClientRects().length > 0 && e.getBoundingClientRect().height > 1 && !/absolute|fixed/.test(getComputedStyle(e).position);
  const say = (e) => `${e.localName}.${String(e.className).trim().split(/\s+/).join('.')}`;
  const px = (v) => parseFloat(v) || 0;
  if (root.scrollWidth > root.clientWidth) bad.push(`the page is ${root.scrollWidth - root.clientWidth} px wider than the screen`);

  // a block and the one before it. A chart right under its label, a list right under its heading, and two charts drawn as
  // one (the 4 px between them are meant), belong together. A phone's table is a list of cards: the first has room of its own
  const BLOCK = '.kv, .strip, .chart, .chart-block, .figures, .hbars, .tbl-scroll, .tbl-bar, .panel, .setting, .delta-chart, .curve-wrap, .list-head, .wcr-conn-list, .wcr-readout, ul, ol';
  const NOTE = '.note, .setting-note';
  for (const b of main.querySelectorAll(`:is(${BLOCK}, ${NOTE}):not(li *, table *, dialog *)`)) {
    if (!shown(b)) continue;
    let a = b.previousElementSibling;
    while (a && !shown(a)) a = a.previousElementSibling;
    if (!a || !a.matches(`${BLOCK}, ${NOTE}`) || (a.localName === 'p' && b.localName === 'p') || (a.matches('.chart') && b.matches('.chart'))) continue;
    const x = a.getBoundingClientRect(), y = b.getBoundingClientRect();
    // side by side, whichever stands left (a grid may put the later one in an earlier column)
    if (y.top < x.bottom - 3 && (y.left >= x.right - 3 || x.left >= y.right - 3)) continue;
    const plain = (e) => getComputedStyle(e).borderBottomStyle === 'none';
    const card = root.dataset.phone && b.matches('.tbl-scroll:not(.tbl-box)') ? b.querySelector(':scope > .tbl:not(.tbl--keep) > tbody > tr') : null;
    const gap = y.top - x.bottom + px(getComputedStyle(b).paddingTop) + (card ? px(getComputedStyle(card).paddingTop) : 0) + (plain(a) || a.matches('.tbl-bar') ? px(getComputedStyle(a).paddingBottom) : 0);
    if (gap < 5 * em) bad.push(`${say(b)} is ${gap.toFixed(1)} px under ${say(a)}`);
    if (b.matches(NOTE) && gap > 40 * em) bad.push(`${say(b)} is ${gap.toFixed(1)} px away from ${say(a)}`);
  }

  // a table that is no wider than its box to the pixel has no scrollbar: not even one of a part of a pixel
  for (const t of main.querySelectorAll('.tbl-scroll > .tbl')) {
    const box = t.parentElement;
    if (!shown(t)) continue;
    const over = t.getBoundingClientRect().width - box.getBoundingClientRect().width;
    if (over > 0.01 && over < 1.5) bad.push(`${t.getAttribute('aria-label')}: the table is ${over.toFixed(2)} px wider than its box`);
  }

  // text cut in a column that takes the spare room, while the table's other cells leave room
  if (!root.dataset.phone) {
    for (const cell of main.querySelectorAll('.tbl td:is(.col-grow, .col-route, .col-place, .col-name)')) {
      const text = cell.querySelector(':scope > .cell-text');
      if (!text || !shown(text)) continue;
      const cs = getComputedStyle(cell), room = cell.clientWidth - px(cs.paddingLeft) - px(cs.paddingRight) - text.getBoundingClientRect().width;
      for (const line of text.children) if (line.scrollWidth > line.clientWidth + 1 && room > 4) bad.push(`"${line.textContent.trim().slice(0, 40)}" is cut with ${room.toFixed(0)} px free beside it`);
    }
  }
  for (const n of main.querySelectorAll('.chart-label > .name')) {
    if (shown(n) && n.scrollWidth > n.clientWidth + 1 && n.clientWidth < n.parentElement.clientWidth - 2) bad.push(`the chart's name "${n.textContent.trim()}" is cut`);
  }
  const pen = document.createElement('canvas').getContext('2d');
  for (const i of main.querySelectorAll('.field--search .input')) {
    if (!shown(i) || !i.placeholder) continue;
    const s = getComputedStyle(i);
    pen.font = `${s.fontStyle} ${s.fontWeight} ${s.fontSize} ${s.fontFamily}`;
    if (pen.measureText(i.placeholder).width > i.clientWidth - px(s.paddingLeft) - px(s.paddingRight) + 1) bad.push(`the search box cuts "${i.placeholder}"`);
  }

  // a map's pin stands on its point: in the page's flow the second one stood its own height below it
  for (const p of main.querySelectorAll('.maplibregl-marker')) if (getComputedStyle(p).position !== 'absolute') bad.push(`${say(p)} is ${getComputedStyle(p).position}, not on its point`);

  // the head and the first thing under it (the Overview draws its head in a box of its own: what follows the box)
  const head = main.querySelector('.page-head');
  let next = null;
  for (let e = head; e && e !== main && !next; e = e.parentElement) {
    next = e.nextElementSibling;
    while (next && !shown(next)) next = next.nextElementSibling;
  }
  return { bad: [...new Set(bad)], head: head && next ? +((next.getBoundingClientRect().top - head.getBoundingClientRect().bottom) / em).toFixed(2) : null };
}

for (const view of Object.keys(VIEWS)) {
  test(`${view}: on every page the blocks keep their gaps, nothing is wider than the screen and no text is cut beside free room`, opts(600000), () => withPage(view, async ({ page, open, idOf }) => {
    const bad = [];
    for (const at of await addresses(idOf)) {
      await open(at);
      for (const b of (await page.evaluate(measure)).bad) bad.push(`${at}: ${b}`);
    }
    assert.deepEqual(bad, [], bad.join('\n'));
  }));

  test(`${view}: the first block stands as far under the head on the pages that space their parts themselves as on the others`, opts(300000), () => withPage(view, async ({ page, open }) => {
    const heads = {};
    for (const at of ['/cars/c1/drives', '/cars/c1', '/cars/c1/thermal', '/cars/c1/controls', '/cars/c1/schedules', '/cars/c1/signals-chart', '/reports/wall-connector', '/settings/import', '/']) {
      await open(at);
      heads[at] = (await page.evaluate(measure)).head;
    }
    // 22 px at the standard text size, to a pixel (the sizes are set on steps of 2 px at any other)
    for (const [at, gap] of Object.entries(heads)) assert.ok(gap != null && Math.abs(gap - 22) <= 1.5, `${at}: ${gap} px; all: ${JSON.stringify(heads)}`);
  }));
}

test('the words in the Overview\'s gauge keep clear of its end ticks', opts(120000), async () => {
  for (const view of ['desktop', 'phone']) {
    await withPage(view, async ({ page, open }) => {
      await open('/cars/c1');
      const near = await page.evaluate(() => {
        const range = document.createRange(), out = [];
        for (const c of document.querySelectorAll('.gauge-caption')) {
          range.selectNodeContents(c);
          for (const w of range.getClientRects()) {
            for (const t of document.querySelectorAll('.gauge-tick')) {
              const b = t.getBoundingClientRect();
              if (w.left < b.right + 3 && w.right > b.left - 3 && w.top < b.bottom && w.bottom > b.top) out.push(c.textContent);
            }
          }
        }
        return { out, captions: document.querySelectorAll('.gauge-caption').length };
      });
      assert.ok(near.captions > 0);
      assert.deepEqual(near.out, [], view);
    });
  }
});

test('a drive: the figures of the picked part stand on one line, and the head of the charts keeps its title on one line', opts(120000), async () => {
  for (const view of ['desktop', 'screen4k']) {
    await withPage(view, async ({ page, open, idOf }) => {
      for (const at of [`/cars/c1/drives/${await idOf('drives')}`, `/cars/c1/charges/${await idOf('charges')}`]) {
        await open(at);
        const got = await page.evaluate(() => {
          const figures = [...document.querySelectorAll('.selection .metric')].filter((e) => e.getClientRects().length).map((e) => ({ line: e.getBoundingClientRect(), top: e.querySelector('.metric-label').getBoundingClientRect().top }));
          const title = document.querySelector('.charts-panel .panel-title'), icon = title.querySelector('.ico');
          return { uneven: figures.filter((f) => figures.some((g) => g !== f && g.line.top < f.line.bottom && f.line.top < g.line.bottom && Math.abs(g.top - f.top) > 1)).length,
            count: figures.length, high: title.getBoundingClientRect().height, line: Math.max(parseFloat(getComputedStyle(title).lineHeight) || 0, icon ? icon.getBoundingClientRect().height : 0) };
        });
        assert.ok(got.count > 1, at);
        assert.equal(got.uneven, 0, `${view} ${at}: figures of one line at different heights`);
        assert.ok(got.high < got.line * 1.6, `${view} ${at}: the title is ${got.high} px high, a line is ${got.line}`);
      }
    });
  }
});

test('Battery: the three range figures stand beside each other where their panel is as wide as the page', opts(120000), async () => {
  for (const [view, tops] of [['laptop', 1], ['screen4k', 1], ['phone', 3]]) {
    await withPage(view, async ({ page, open }) => {
      await open('/cars/c1/battery');
      const got = await page.locator('.range-figs > *').evaluateAll((l) => l.map((e) => Math.round(e.getBoundingClientRect().top)));
      assert.equal(got.length, 3);
      assert.equal(new Set(got).size, tops, `${view}: ${got.join()}`);
    });
  }
});

test('a panel head too narrow for its title does not squeeze the switch beside it', opts(120000), () => withPage('desktop', async ({ page, open }) => {
  await open('/cars/c1/drives');
  const got = await page.evaluate(() => {
    const el = (tag, cls, parent) => { const e = document.createElement(tag); e.className = cls; parent.append(e); return e; };
    const head = el('div', 'panel-head', document.querySelector('main'));
    head.style.width = '160px';
    el('h2', 'panel-title', head).textContent = 'Seventeencharacter wordsinarow';
    const width = el('span', 'switch', head).getBoundingClientRect().width;
    head.remove();
    return width;
  });
  assert.equal(got, 40);
}));
