// The look of the detail pages (Drive, Charge, Trip, Timeline, Statistics, Efficiency, Battery) in Chromium on the dev
// server with made-up data, on an upright phone (390 x 844) and a computer (1440 x 900): each fix pinned by what it changed.
// Run: node --test ui/tools/look-details.test.js. Skipped when Playwright is not installed.
'use strict';

const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
const PAGES = path.join(UI_DIR, 'packs', 'instrument', 'web', 'pages');
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const OPTS = { skip: !playwright && 'Playwright is not installed', timeout: 120000 };
const PHONE = { width: 390, height: 844 }, COMPUTER = { width: 1440, height: 900 };

function devServer(extra) {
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

let browser = null, server = null;
before(async () => {
  if (!playwright) return;
  browser = await playwright.chromium.launch();
  server = await devServer(['--freeze-clock']);
});
after(async () => {
  await browser?.close();
  await server?.stop();
});

/** A page of one size; body({ page, open }) runs on it, and no script error may happen meanwhile. */
async function withPage(viewport, body) {
  const context = await browser.newContext({ viewport, locale: 'en-US', timezoneId: 'America/Los_Angeles', serviceWorkers: 'block' });
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  const open = async (at, id) => {
    await page.goto(server.origin + at);
    await page.waitForFunction((x) => document.documentElement.dataset.ready === x, id, { timeout: 30000 });
    await page.evaluate(() => document.fonts.ready.then(() => null));
  };
  try {
    await body({ page, open });
    assert.deepEqual(errors, []);
  } finally { await context.close(); }
}
/** A finished drive or charge of the first car, the newest with one before and one after it. */
async function idOf(page, kind) {
  const { items } = await (await page.request.get(`${server.origin}/api/v1/cars/c1/${kind}?limit=25`)).json();
  return items.filter((x) => !x.flags?.in_progress && x.end_ms != null)[1].id;
}
const detail = async (page, kind) => `/cars/c1/${kind}/${await idOf(page, kind)}`;
/** The boxes of what a selector finds, as shown. */
const boxes = (page, sel) => page.locator(sel).filter({ visible: true }).evaluateAll((l) => l.map((e) => {
  const b = e.getBoundingClientRect();
  return { left: b.left, right: b.right, top: b.top, bottom: b.bottom, width: b.width, height: b.height };
}));
const one = async (page, sel) => {
  const got = await boxes(page, sel);
  assert.ok(got.length, `${sel} is on the page`);
  return got[0];
};
const near = (a, b, by = 2) => Math.abs(a - b) <= by;
const style = (page, sel, name) => page.locator(sel).first().evaluate((e, n) => getComputedStyle(e)[n], name);

test('heads: the button that opens the car switcher, and the two arrows, carry their class', OPTS, () => withPage(COMPUTER, async ({ page, open }) => {
  for (const [at, id] of [['timeline', 'timeline'], ['battery', 'battery'], ['efficiency', 'efficiency'], ['trip?preset=7d', 'trip']]) {
    await open(`/cars/c1/${at}`, id);
    assert.equal(await page.locator('.page-actions > .head-car', { hasText: 'Switch car' }).count(), 1, id);
  }
  for (const [kind, id, words] of [['drives', 'drive', 'drive'], ['charges', 'charge', 'charge']]) {
    await open(await detail(page, kind), id);
    assert.deepEqual(await page.locator('.page-actions > .page-steps > a').evaluateAll((l) => l.map((a) => a.getAttribute('aria-label'))), [`Previous ${words}`, `Next ${words}`]);
  }
}));

test('the side bar in a low window: its search button keeps its height, open and as a rail of icons', OPTS, () => withPage(COMPUTER, async ({ page, open }) => {
  await open('/cars/c1/charges', 'charges');
  for (const width of [1440, 1100]) {
    const high = async (height) => {
      await page.setViewportSize({ width, height });
      await page.waitForTimeout(150);
      return (await one(page, '.sidebar > .finder-btn')).height;
    };
    const [tall, low] = [await high(1600), await high(560)];
    // (a low window's sizes are a little smaller throughout; pressed flat it had about half its height)
    assert.ok(tall >= 28 && low >= tall * 0.9, `${width}: ${low} px, ${tall} in a tall window`);
  }
}));

test('Charge on a phone: Back stands after the other buttons of the head', OPTS, () => withPage(PHONE, async ({ page, open }) => {
  await open(await detail(page, 'charges'), 'charge');
  assert.equal(await style(page, '.charge-page .page-actions .back', 'order'), '1');
}));

for (const [kind, id] of [['drives', 'drive'], ['charges', 'charge']]) {
  test(`${id}: the figures above the charts are left out on a phone until a part is picked`, OPTS, () => withPage(COMPUTER, async ({ page, open }) => {
    await open(await detail(page, kind), id);
    const box = page.locator('.selection');
    assert.ok(await box.isVisible(), 'shown on a computer');
    await page.setViewportSize(PHONE);
    await page.waitForFunction(() => document.documentElement.dataset.phone === 'tall');
    assert.ok(!(await box.isVisible()), 'the same figures stand in Figures');
    await page.setViewportSize(COMPUTER);
    await page.waitForFunction(() => !document.documentElement.dataset.phone);
    // a part picked by dragging: its own figures stand on a phone too
    const plot = page.locator('.charts-panel .u-over').first();
    await plot.scrollIntoViewIfNeeded();
    await page.waitForTimeout(800); // (the charts are drawn again for the new width)
    const b = await plot.boundingBox();
    await page.mouse.move(b.x + b.width * 0.3, b.y + b.height / 2);
    await page.mouse.down();
    await page.mouse.move(b.x + b.width * 0.6, b.y + b.height / 2, { steps: 5 });
    await page.mouse.up();
    await page.locator('.selection[data-zoomed]').waitFor({ timeout: 10000 });
    await page.setViewportSize(PHONE);
    await page.waitForFunction(() => document.documentElement.dataset.phone === 'tall');
    assert.ok(await box.isVisible(), 'the picked part');
  }));

  test(`${id}: the buttons in the charts' head are pushed right on a computer only`, OPTS, () => withPage(COMPUTER, async ({ page, open }) => {
    await open(await detail(page, kind), id);
    assert.match(await style(page, '.charts-panel .panel-head > .row', 'justifyContent'), /^(flex|flow)-end$/); // (one value, two names)
    await page.setViewportSize(PHONE);
    await page.waitForFunction(() => document.documentElement.dataset.phone === 'tall');
    assert.doesNotMatch(await style(page, '.charts-panel .panel-head > .row', 'justifyContent'), /^(flex|flow)-end$/);
    // there the button is at the card's edge, after the time pointed at, not somewhere in the middle
    const [head, btn] = [await one(page, '.charts-panel .panel-head'), await one(page, '.charts-panel .panel-head .csv-btn')];
    assert.ok(near(btn.right, head.right, 1), `${btn.right} of ${head.right}`);
  }));
}

test('Drive: whose range it is stands once under the bar, the source is short, and speed names take their own width', OPTS, async () => {
  for (const view of [PHONE, COMPUTER]) {
    await withPage(view, async ({ page, open }) => {
      await open(await detail(page, 'drives'), 'drive');
      const strip = await page.locator('.drive-soc').innerText();
      assert.equal(strip.match(/as the car shows/g)?.length, 1, strip);
      assert.ok((await one(page, '.drive-soc-how')).top >= (await one(page, '.drive-soc .bar')).bottom, 'under the bar');
      assert.doesNotMatch(await page.locator('.drive-odo .src-text').textContent(), /^Data from/);
      const list = page.locator('.drive-lower .hbars');
      const got = await list.evaluate((ul) => {
        const wide = (e) => { const r = document.createRange(); r.selectNodeContents(e); return r.getBoundingClientRect().width; };
        return { names: Math.max(...[...ul.querySelectorAll('.hbar-label')].map(wide)), column: ul.querySelector('.hbar-label').getBoundingClientRect().width };
      });
      assert.ok(got.column - got.names <= 3, `the names are ${got.names} px wide, their column ${got.column}`);
    });
  }
});

test('Drive: the export is one strip on a computer, and its choices stand two by two on a phone', OPTS, async () => {
  await withPage(COMPUTER, async ({ page, open }) => {
    await open(await detail(page, 'drives'), 'drive');
    const [bands, card, note, row, checks] = [await one(page, '.drive-lower > .panel'), await one(page, '.export-panel'), await one(page, '.export-panel > .note'), await one(page, '.export-panel > .row'), await one(page, '.export-extras')];
    assert.ok(near(card.width, bands.width) && card.top >= bands.bottom, 'as wide as the page');
    assert.ok(note.right <= row.left && row.right <= checks.left, 'side by side');
  });
  await withPage(PHONE, async ({ page, open }) => {
    await open(await detail(page, 'drives'), 'drive');
    const c = await boxes(page, '.export-extras .check');
    assert.equal(c.length, 4);
    assert.ok(near(c[0].top, c[1].top) && near(c[2].top, c[3].top) && c[2].top > c[0].top, 'two rows of two');
    assert.ok(near(c[0].left, c[2].left) && near(c[1].left, c[3].left), 'in two columns');
  });
});

test('Charge on a computer: the first figure has a row of its own, and the two lower cards end level', OPTS, () => withPage(COMPUTER, async ({ page, open }) => {
  await open(await detail(page, 'charges'), 'charge');
  const f = await boxes(page, '.charge-figures > .metric');
  assert.ok(f[1].top > f[0].top && near(f[1].top, f[2].top) && near(f[2].top, f[3].top), 'one, then three');
  const cards = await boxes(page, '.charge-lower > .panel');
  assert.equal(cards.length, 2);
  assert.ok(near(cards[0].bottom, cards[1].bottom, 1), `${cards[0].bottom} ${cards[1].bottom}`);
  await page.locator('.charge-lower .curve-chart').scrollIntoViewIfNeeded();
  await page.locator('.charge-lower .curve-chart .uplot').waitFor({ timeout: 15000 });
  const [chart, drawn] = [await one(page, '.charge-lower .curve-chart'), await one(page, '.charge-lower .curve-chart .uplot')];
  assert.ok(chart.height >= 17 * 16 - 1 && near(chart.height, drawn.height, 1), 'the curve fills its room');
}));

test('Charge on a phone: each fact of the cost stands under its name, from the left', OPTS, () => withPage(PHONE, async ({ page, open }) => {
  await open(await detail(page, 'charges'), 'charge');
  const rows = await page.locator('.cost-left .kv-row').evaluateAll((l) => l.map((r) => {
    const a = r.querySelector('dt').getBoundingClientRect(), d = r.querySelector('dd'), b = d.getBoundingClientRect();
    return { under: b.top >= a.bottom, off: Math.abs(a.left - b.left), align: getComputedStyle(d).textAlign };
  }));
  assert.ok(rows.length >= 4);
  assert.deepEqual(rows.filter((r) => !r.under || r.off > 1 || r.align !== 'left'), []);
  // a long name without a space wraps inside the card
  const past = await page.locator('.cost-left .kv-row').first().evaluate((r) => {
    const d = r.querySelector('dd');
    d.textContent = 'Madeupchargingpark'.repeat(6);
    return d.getBoundingClientRect().right - r.getBoundingClientRect().right;
  });
  assert.ok(past <= 1, `it reaches ${past} px past the row`);
}));

test('Charge: an invoice whose PDF is still to come says so once', OPTS, () => withPage(COMPUTER, async ({ page, open }) => {
  const id = await idOf(page, 'charges');
  await page.route((u) => u.pathname === `/api/v1/cars/c1/charges/${id}`, async (route) => {
    const { 'if-none-match': _, ...headers } = route.request().headers(); // (whole, never a 304)
    const res = await route.fetch({ headers });
    const body = await res.json();
    Object.assign(body, {
      manual_cost: null,
      cost: { amount: 12, currency: 'USD', source: 'tesla_invoice', tax_note: 'no_pdf' },
      cost_breakdown: { parts: [{ rate: 'Charging', per_kwh: 0.4, per_minute: null, kwh: 30, minutes: null, cost: 12, from_kwh: null, to_kwh: null }] },
      invoices: [{ id: 'made-up', source: 'tesla', applied: true, site: 'Testville', total: 12, before_tax: 12, tax: null, tax_note: 'no_pdf', currency: 'USD', fees: [], pdf: false }],
    });
    await route.fulfill({ response: res, json: body });
  });
  await open(`/cars/c1/charges/${id}`, 'charge');
  const card = await page.locator('.cost-panel').innerText();
  assert.equal(card.match(/PDF\)? is not downloaded yet/g)?.length, 1, card);
  assert.match(await page.locator('.cost-invoice').innerText(), /before tax \(the invoice PDF is not downloaded yet\)/);
  assert.match(await page.locator('.cost-now').innerText(), /before tax/);
  assert.equal(await page.locator('.cost-invoice [data-cover~="inv.charge.pdf"]').count(), 1);
}));

test('Trip on a phone: the shortcuts, the lists, the figures and the energy use the width of the card', OPTS, () => withPage(PHONE, async ({ page, open }) => {
  await open('/cars/c1/trip?preset=7d', 'trip');
  const s = await boxes(page, '.trip-shortcuts > .btn');
  assert.equal(s.length, 4);
  assert.ok(near(s[0].top, s[1].top) && near(s[2].top, s[3].top) && s[2].top > s[0].top && near(s[0].width, s[3].width) && near(s[0].width, s[1].width), 'two equal columns');
  const row = await one(page, '.trip-window-row');
  for (const sel of ['.trip-vs > .select', '.trip-window-row > .select', '.trip-window-row > .btn--primary']) assert.ok(near((await one(page, sel)).width, row.width), `${sel} is as wide as the card's text`);
  const f = await boxes(page, '.trip-fig-grid > .metric');
  assert.ok(f[1].top > f[0].top && near(f[1].top, f[2].top) && f[2].left > f[1].left, 'one across, then two');
  assert.ok(near(s[1].right, row.right, 1), 'the shortcuts end at the edge');
  const money = await boxes(page, '.trip-fig-grid .money-stack > span');
  assert.ok(money.every((b) => near(b.height, money[0].height)), `an amount and what it is per on one line: ${money.map((b) => b.height)}`);
  const bad = await page.locator('.trip-energy li').evaluateAll((l) => l.filter((li) => {
    const [name, bar, val] = ['.hbar-label', '.hbar', '.hbar-val'].map((x) => li.querySelector(x).getBoundingClientRect()), all = li.getBoundingClientRect();
    return !(val.top < name.bottom && val.bottom > name.top && bar.top >= Math.max(name.bottom, val.bottom) && Math.abs(bar.width - all.width) <= 1);
  }).length);
  assert.equal(bad, 0, 'a name and its figure on one line, the bar under them');
}));

test('Trip on a computer: the hint about dragging stands over the charts only, and Save is as high as the list beside it', OPTS, () => withPage(COMPUTER, async ({ page, open }) => {
  await open('/cars/c1/trip?preset=7d', 'trip');
  const hints = page.locator('.trip-page .zoom-hint');
  assert.equal(await hints.count(), 1);
  assert.match(await page.locator('.trip-charts .zoom-hint').innerText(), /Drag across a chart.*Back returns to the wider one/);
  assert.ok(near((await one(page, '.trip-window-row > .select')).height, (await one(page, '.trip-window-row > .btn--primary')).height, 1));
  // an address too long for its line goes on in a second one
  const wrap = await page.locator('.trip-table').first().evaluate((t) => {
    const cell = t.querySelector('td.col-place .cell-text'), sub = document.createElement('span');
    sub.className = 'sub two-lines';
    sub.textContent = '1234 Made-up Boulevard of the Long Names, Testville, XA 00000, near the old mill';
    cell.append(sub);
    const s = getComputedStyle(sub);
    return { space: s.whiteSpace, lines: s.webkitLineClamp };
  });
  assert.deepEqual(wrap, { space: 'normal', lines: '2' });
  assert.match(fs.readFileSync(path.join(PAGES, 'trip.js'), 'utf8'), /class: 'sub two-lines', title: p\.address\.short/);
}));

test('Trip: a short time in a long trip is under 1%, never 0%', OPTS, () => withPage(COMPUTER, async ({ page, open }) => {
  await page.route((u) => u.pathname === '/api/v1/cars/c1/trip', async (route) => {
    const { 'if-none-match': _, ...headers } = route.request().headers(); // (whole, never a 304)
    const res = await route.fetch({ headers });
    const body = await res.json();
    body.time_ms.charging_dc = 28 * 60000;
    await route.fulfill({ response: res, json: body });
  });
  await open('/cars/c1/trip?preset=30d', 'trip');
  const row = await page.locator('.trip-split-legend li', { hasText: 'Charging DC (fast)' }).innerText();
  assert.match(row, /28\smin/); // (a no-break space)
  assert.match(row, /<1%/);
}));

test('Drives: a speed driven for a moment is under 1%, never 0%', OPTS, () => withPage(COMPUTER, async ({ page, open }) => {
  await page.route((u) => u.pathname === '/api/v1/cars/c1/drive-stats', async (route) => {
    const { 'if-none-match': _, ...headers } = route.request().headers(); // (whole, never a 304)
    const res = await route.fetch({ headers });
    const body = await res.json();
    body.speed_bands = [[40, 72000, 99.96], [60, 22, 0.03], [70, 2, 0]].map(([from, seconds, share_pct]) => ({ from_kph: from, to_kph: from + 10, seconds, share_pct }));
    await route.fulfill({ response: res, json: body });
  });
  await open('/cars/c1/drives?preset=30d', 'drives');
  const list = page.locator('.pattern-lists > div', { hasText: 'Time at each speed' }).locator('.hbar-val');
  await list.nth(2).waitFor();
  const said = (await list.allInnerTexts()).map((x) => x.split('·')[0].trim());
  assert.deepEqual(said, ['100%', '<1%', '<1%']);
}));

test('Timeline on a phone: the CSV button is on the line of the title', OPTS, () => withPage(PHONE, async ({ page, open }) => {
  await open('/cars/c1/timeline', 'timeline');
  await page.locator('.tl-rows .csv-btn').waitFor({ timeout: 15000 });
  for (const width of [360, 390]) {
    await page.setViewportSize({ width, height: 844 });
    await page.waitForTimeout(150); // (the whole-pixel run after a change)
    const [bar, title, csv] = [await one(page, '.tl-rows .tbl-bar'), await one(page, '.tl-rows .panel-title'), await one(page, '.tl-rows .csv-btn')];
    assert.ok(csv.top < title.bottom && title.top < csv.bottom, `${width}: ${JSON.stringify([title, csv])}`);
    assert.ok(csv.left >= title.right && near(csv.right, bar.right - 16, 6), `${width}: at the right edge: ${JSON.stringify([bar, csv])}`);
  }
}));

test('Timeline on a phone: the facts of an entry use the whole width, and press areas keep apart', OPTS, () => withPage(PHONE, async ({ page, open }) => {
  await open('/cars/c1/timeline', 'timeline');
  const choices = await page.locator('.tl-filters .seg.seg--grid > .seg-btn').evaluateAll((l) => l.map((b) => {
    const r = b.getBoundingClientRect(), d = b.querySelector('.dot')?.getBoundingClientRect();
    return { top: Math.round(r.top), right: r.right, cut: b.scrollWidth - b.clientWidth, dot: d ? d.width - d.height : 0 };
  }));
  assert.equal(choices.length, 7);
  assert.deepEqual([...new Set(choices.map((c) => c.top))].map((t) => choices.filter((c) => c.top === t).length), [4, 3], 'two full lines');
  assert.ok(near(choices[3].right, choices[6].right, 1.1), JSON.stringify(choices));
  assert.ok(choices.every((c) => c.cut <= 0 && Math.abs(c.dot) < 0.6), `whole words, round dots: ${JSON.stringify(choices)}`);
  await page.locator('.tl-item[data-kind="drive"]').first().waitFor({ timeout: 15000 });
  const got = await page.locator('.tl-item[data-kind="drive"]').evaluateAll((rows) => rows.map((r) => {
    const box = (s) => r.querySelector(s).getBoundingClientRect();
    const kind = r.querySelector('a.tl-kind'), k = kind.getBoundingClientRect(), a = getComputedStyle(kind, '::after');
    const time = box('.tl-time'), chev = box('a.row-chev'), item = r.getBoundingClientRect(), body = box('.tl-body');
    const detail = r.querySelector('.detail'), high = () => detail.getBoundingClientRect().height;
    const now = high(), keep = detail.style.width;
    // (as it was: the room of the arrow, a finger wide and its gap, kept free beside the text)
    detail.style.width = `${detail.getBoundingClientRect().width - chev.width - 10}px`;
    const was = high();
    detail.style.width = keep;
    const top = k.top + parseFloat(a.top);
    return { end: item.right - body.right, was, now, line: parseFloat(getComputedStyle(detail).lineHeight), word: k.height,
      area: parseFloat(a.height), overTime: time.bottom - top, overChev: chev.bottom - body.top };
  }));
  assert.ok(got.length > 3);
  for (const g of got) {
    assert.ok(g.end <= 9, `the text ends ${g.end} px before the card`);
    assert.ok(g.word < 30, `the kind takes ${g.word} px in the text`);
    assert.ok(g.area >= 44, `its press area is ${g.area} px high`);
    assert.ok(g.overTime <= 1, `it lies ${g.overTime} px over the time`);
    assert.ok(g.overChev <= 1, 'the arrow stands beside the time alone');
  }
  assert.ok(got.some((g) => g.was - g.now >= g.line - 1), `at least one drive is a line shorter: ${JSON.stringify(got[0])}`);
  // the line down the left goes on from row to row (a row's own border is the most there is between two)
  const breaks = await page.locator('.tl-item + .tl-item .tl-rail').evaluateAll((l) => l.map((e) => e.getBoundingClientRect().top - e.closest('.tl-item').previousElementSibling.querySelector('.tl-rail').getBoundingClientRect().bottom));
  assert.ok(breaks.length && breaks.every((b) => Math.abs(b) <= 1.1), `the line is whole: ${breaks}`);
}));

test('Timeline on a phone: a choice\'s dot stands right before its words, however many lines they take', OPTS, () => withPage(PHONE, async ({ page, open }) => {
  await open('/cars/c1/timeline', 'timeline');
  const gaps = await page.locator('.tl-filters .seg--grid > .seg-btn:has(> .dot)').evaluateAll((l) => l.map((b) => {
    const w = document.createTreeWalker(b, NodeFilter.SHOW_TEXT); w.nextNode();
    const r = document.createRange(); r.selectNodeContents(w.currentNode);
    return Math.min(...[...r.getClientRects()].map((x) => x.left)) - b.querySelector('.dot').getBoundingClientRect().right;
  }));
  assert.ok(gaps.length > 5 && Math.max(...gaps) - Math.min(...gaps) <= 1, gaps.join());
}));

test('Timeline on a computer: the kinds have a line of their own, the list and the search share the next', OPTS, () => withPage(COMPUTER, async ({ page, open }) => {
  await open('/cars/c1/timeline', 'timeline');
  const [kinds, list, search] = [await one(page, '.tl-kinds'), await one(page, '.tl-filters .select'), await one(page, '.tl-filters .field--search')];
  assert.ok(near(kinds.width, (await one(page, '.tl-filters')).width) && list.top >= kinds.bottom);
  assert.ok(list.top < search.bottom && search.top < list.bottom && search.left > list.right);
}));

test('Statistics: three totals a row on a computer, two on a phone under the distance', OPTS, async () => {
  await withPage(COMPUTER, async ({ page, open }) => {
    await open('/cars/c1/statistics', 'statistics');
    const m = await boxes(page, '.st-totals > .metric');
    assert.equal(m.length, 9);
    assert.equal(new Set(m.map((b) => Math.round(b.left))).size, 3);
    assert.equal(await page.locator('.st-filter > .seg--grid').count(), 1);
  });
  await withPage(PHONE, async ({ page, open }) => {
    await open('/cars/c1/statistics', 'statistics');
    const m = await boxes(page, '.st-totals > .metric');
    assert.ok(m[1].top > m[0].top && near(m[1].top, m[2].top) && m[2].left > m[1].left && m[0].width > m[1].width * 1.9);
    // a cost of many digits stays in its column
    const past = await page.locator('.st-totals .st-money > span').first().evaluate((e) => {
      e.textContent = 'IDR 123,456,789,000.00';
      return e.getBoundingClientRect().right - e.closest('.metric').getBoundingClientRect().right;
    });
    assert.ok(past <= 1, `it reaches ${past} px past its column`);
    // a card has no hover to say when: its captions do, each on one line
    for (const name of ['Outside, driving', 'Overhead, parked']) {
      const cell = page.locator(`.st-table td[data-label="${name}"]`).first();
      await cell.waitFor({ timeout: 15000 });
      const fits = await cell.evaluate((td) => {
        const s = getComputedStyle(td, '::before'), probe = document.createElement('span');
        Object.assign(probe.style, { position: 'absolute', whiteSpace: 'nowrap', font: s.font, letterSpacing: s.letterSpacing });
        probe.textContent = td.dataset.label;
        td.append(probe);
        const wide = probe.getBoundingClientRect().width;
        probe.remove();
        return td.getBoundingClientRect().width - wide;
      });
      assert.ok(fits >= 0, `${name}: ${fits} px left`);
    }
  });
});

test('Statistics: a second line in the table says only what the first does not', OPTS, () => withPage(COMPUTER, async ({ page, open }) => {
  await page.route((u) => u.pathname === '/api/v1/cars/c1/statistics', async (route) => {
    const { 'if-none-match': _, ...headers } = route.request().headers(); // (whole, never a 304)
    const res = await route.fetch({ headers });
    const body = await res.json();
    const rows = body.items.filter((r) => r.distance_odometer_km != null && r.distance_logged_km);
    rows.forEach((r, i) => { r.distance_logged_km = i ? r.distance_odometer_km : r.distance_odometer_km / 2; });
    await route.fulfill({ response: res, json: body });
  });
  // 2 km of thousands were driven without a log
  await page.route((u) => u.pathname === '/api/v1/cars/c1/mileage', async (route) => {
    const { 'if-none-match': _, ...headers } = route.request().headers();
    const res = await route.fetch({ headers });
    const body = await res.json();
    body.items.forEach((r, i) => Object.assign(r, { distance_km: 1000, logged_km: i ? 1000 : 998, not_logged_km: i ? 0 : 2 }));
    await route.fulfill({ response: res, json: body });
  });
  await open('/cars/c1/statistics?preset=year', 'statistics');
  const subs =await page.locator('.st-table .cell-num .sub').allTextContents();
  assert.ok(subs.length > 0);
  assert.deepEqual(subs.filter((x) => /while driving|parked on top/.test(x)), []);
  assert.equal(subs.filter((x) => /^logged \d/.test(x)).length, 1, subs.join(' | '));
  const titles = (await page.locator('.st-table thead [title]').evaluateAll((l) => l.map((e) => e.title))).join(' | ');
  assert.match(titles, /while driving/);
  assert.match(titles, /parked use added on top/);
  // a car with distance that was not logged is never "100%" logged
  const cars = await page.locator('.st-percar tbody tr').evaluateAll((l) => l.map((r) => ['Logged', 'Not logged'].map((x) => r.querySelector(`td[data-label="${x}"]`).textContent)));
  assert.equal(cars.length, 1);
  assert.match(cars[0][1], /driven in gaps/);
  assert.match(cars[0][0], /99\.\d% of it/);
}));

test('Efficiency: the source under the kind, short names, one size for the three temperatures', OPTS, () => withPage(COMPUTER, async ({ page, open }) => {
  await open('/cars/c1/efficiency', 'efficiency');
  await page.locator('.ef-factor-tbl tbody tr').first().waitFor({ timeout: 15000 });
  for (const sel of ['.tp-col-figs', '.tp-stats', '.tp-chg .tp-figs']) await page.locator(sel).first().waitFor({ timeout: 15000 });
  assert.equal(await page.locator('.ef-factor-tbl thead th').count(), 3);
  assert.equal(await page.locator('.ef-factor-tbl td:first-child > .ef-rowhead + .sub').count(), await page.locator('.ef-factor-tbl tbody tr').count());
  assert.equal(await style(page, '.ef-factor-tbl tbody td', 'paddingLeft'), '0px');
  assert.equal(await style(page, '.ef-factor-tbl tbody td:last-child', 'paddingRight'), '0px');
  const sizes = await page.locator('.tp-col-figs').first().locator('.metric-value').evaluateAll((l) => l.map((e) => [getComputedStyle(e).fontSize, Number(getComputedStyle(e).fontWeight)]));
  assert.equal(new Set(sizes.map((x) => x[0])).size, 1);
  assert.ok(sizes[1][1] > sizes[0][1] && sizes[1][1] > sizes[2][1], 'the average is bolder');
  assert.equal(await page.getByText('Mean of daily means').count(), 0);
  const chips = await page.locator('.tp-hist .legend-chip > span:not(.steady)').allTextContents();
  assert.ok(chips.includes('Set point'), chips.join());
  assert.match(await page.locator('.tp-stats').innerText(), /Set point \(climate on\)/);
  const [figs, hint] = [await one(page, '.tp-chg .tp-figs'), await one(page, '.tp-chg .ef-readout')];
  assert.ok(hint.top >= figs.bottom, 'the hint has the next line');
  assert.equal(await page.locator('.tp-chg .ef-readout').innerText(), 'Point at a dot; click it to open the charge.');
  assert.match(await page.locator('main').innerText(), /\(America\/Los Angeles\)/, 'the zone as the other pages write it');
}));

test('Efficiency on a wide screen: the cars to compare begin with the other filters, their menu inside the card', OPTS, () => withPage(COMPUTER, async ({ page, open }) => {
  await open('/cars/c1/efficiency', 'efficiency');
  await page.locator('.ef-cars-pop > summary').waitFor({ timeout: 15000 });
  for (const width of [768, 1024, 1180, 1440, 1920]) {
    await page.setViewportSize({ width, height: 900 });
    // the page follows a resize with its next frame (768 is the phone's layout, 1024 not): measured only once it has, and
    // once the frames after it have set the boxes on whole pixels
    await page.waitForFunction((w) => innerWidth === w && (document.documentElement.dataset.phone === 'tall') === (w <= 768), width);
    await page.evaluate(() => new Promise((r) => { requestAnimationFrame(() => requestAnimationFrame(() => r())); }));
    const row = await one(page, '.ef-filter-row'), card = await one(page, '.ef-filters'), segs = await boxes(page, '.ef-filter-row > .filter'), cars = await one(page, '.ef-cars > .filter');
    const beside = segs.filter((s) => s.top < cars.bottom && s.bottom > cars.top);
    if (beside.length) assert.ok(cars.left - Math.max(...beside.map((s) => s.right)) <= 30, `${width}: right after the filter before it`);
    else assert.ok(near(cars.left, row.left), `${width}: a row of its own begins at the left`);
    await page.locator('.ef-cars-pop > summary').click();
    const menu = await one(page, '.ef-cars-menu');
    assert.ok(menu.left >= card.left && menu.right <= card.right && menu.width >= 180 && menu.top >= cars.bottom, `${width}: ${JSON.stringify([menu, card])}`);
    await page.keyboard.press('Escape');
  }
}));

test('Efficiency on a phone: each filter\'s name stands over buttons as wide as the card, and touch has its own words', OPTS, () => withPage(PHONE, async ({ page, open }) => {
  await open('/cars/c1/efficiency', 'efficiency');
  const row = await one(page, '.ef-filter-row'), names = await boxes(page, '.ef-filter-row > .filter > .form-label'), segs = await boxes(page, '.ef-filter-row > .filter > .seg');
  assert.equal(segs.length, 2);
  segs.forEach((s, i) => assert.ok(near(s.width, row.width) && s.top >= names[i].bottom, `filter ${i + 1}`));
  await page.locator('.ef-cars-pop > summary').waitFor({ timeout: 15000 });
  const [cars, menu] = [await one(page, '.ef-cars .form-label'), await one(page, '.ef-cars-pop > summary')];
  assert.ok(near(menu.width, row.width) && menu.top >= cars.bottom, 'the cars to compare');
  await page.locator('.ef-factor-tbl tbody tr').first().waitFor({ timeout: 15000 });
  assert.equal(await style(page, '.ef-factor-tbl tbody tr', 'paddingLeft'), '0px');
  await page.locator('.tp-chg .ef-readout').waitFor({ timeout: 15000 });
  assert.equal(await page.locator('.tp-chg .ef-readout').textContent(), 'Tap a dot; tap it again to open the charge.');
  // the lowest and the mean of a line of the chart: two short names, two values on one line
  await page.locator('.tp-stats tbody td.is-num').first().waitFor({ timeout: 15000 });
  const tops = await page.locator('.tp-stats tbody tr').evaluateAll((l) => l.filter((r) => r.cells.length === 5).map((r) => [1, 2].map((i) => { const x = document.createRange(); x.selectNodeContents(r.cells[i]); return x.getBoundingClientRect().top; })));
  assert.ok(tops.length);
  for (const [a, b] of tops) assert.ok(near(a, b, 1), JSON.stringify(tops));
}));

test('Battery on a computer: Now and Range stand over each other beside Capacity, and are about as high', OPTS, () => withPage(COMPUTER, async ({ page, open }) => {
  await open('/cars/c1/battery', 'battery');
  await page.locator('.bat-range .range-figs').waitFor({ timeout: 15000 });
  await page.locator('.bat-life .life-cols').waitFor({ timeout: 15000 });
  const [now, range, cap, life, grid] = [await one(page, '.bat-nowp'), await one(page, '.bat-range'), await one(page, '.bat-cap'), await one(page, '.bat-life'), await one(page, '.bat-grid')];
  assert.ok(near(now.left, range.left) && range.top > now.bottom && cap.left > now.right && near(cap.top, now.top) && near(cap.bottom, range.bottom));
  assert.ok(near(life.width, grid.width) && life.top > cap.bottom);
  // what each card needs by itself, not how far the row stretches it
  const need = (sel) => page.locator(sel).evaluate((e) => {
    const last = Math.max(...[...e.children].filter((x) => x.getClientRects().length).map((x) => x.getBoundingClientRect().bottom));
    return last - e.getBoundingClientRect().top + parseFloat(getComputedStyle(e).paddingBottom);
  });
  const left = await need('.bat-nowp') + await need('.bat-range') + (range.top - now.bottom), right = await need('.bat-cap');
  assert.ok(Math.abs(left - right) <= right * 0.15, `Now and Range need ${left.toFixed(0)} px, Capacity ${right.toFixed(0)}`);
  // the three charts of the projected range stand as far under their names
  await page.waitForFunction(() => document.querySelectorAll('.pr-label').length === 3, null, { timeout: 20000 });
  const gaps = await page.locator('.pr-label').evaluateAll((l) => l.map((e) => e.parentElement.querySelector('.chart').getBoundingClientRect().top - e.querySelector('.name').getBoundingClientRect().top));
  assert.ok(Math.max(...gaps) - Math.min(...gaps) <= 1, gaps.join());
}));

test('Battery: the warranty line says which capacity it is of, on the basis health is told on', OPTS, async () => {
  for (const full of [false, true]) {
    await withPage(COMPUTER, async ({ page, open }) => {
      await page.route((u) => ['/api/v1/cars/c1/battery', '/api/v1/cars/c1/battery/capacity'].includes(u.pathname), async (route) => {
        const { 'if-none-match': _, ...headers } = route.request().headers(); // (whole, never a 304)
        const res = await route.fetch({ headers });
        const body = await res.json();
        // a value when new that is a whole pack: 80 kWh, 3 of them the buffer
        if (full && body.capacity) Object.assign(body.capacity, { new_basis: 'full_pack', new_kwh: 80, new_usable_kwh: 77 });
        if (body.trend) body.trend = { slope_kwh_per_10000_km: -0.5, projection: { warranty_pct: 70, full_pack_kwh_at_warranty: full ? 56 : 53.9, usable_kwh_at_warranty: full ? 53 : 53.9, odometer_km: 300000, t_ms: Date.UTC(2040, 0, 15), method: 'linear' } };
        await route.fulfill({ response: res, json: body });
      });
      await open('/cars/c1/battery', 'battery');
      await page.waitForFunction(() => /At this rate the pack reaches/.test(document.querySelector('main').textContent), null, { timeout: 20000 });
      const text = (await page.locator('main').innerText()).replace(/\s+/g, ' ');
      assert.match(text, full ? /warranty line \(53(\.0)? kWh usable, 56(\.0)? kWh with the buffer\)/ : /warranty line \(53\.9 kWh\)/);
      assert.match(text, full ? /Health is the full pack now as a share of the full pack when new/ : /Health is usable now as a share of usable when new/);
    });
  }
});

test('Battery on a phone: the capacity figures stand two by two, and a share beside its name', OPTS, () => withPage(PHONE, async ({ page, open }) => {
  await open('/cars/c1/battery', 'battery');
  await page.locator('.cap-figs > .metric').first().waitFor({ timeout: 15000 });
  const f = await boxes(page, '.cap-figs > .metric');
  assert.equal(f.length, 5);
  assert.ok(near(f[0].top, f[1].top) && near(f[2].top, f[3].top) && f[4].top > f[3].top && f[4].width > f[3].width * 1.9);
  // a name of two lines does not put its value lower than the one beside it
  const v = await boxes(page, '.cap-figs > .metric > .metric-value');
  assert.ok(near(v[0].top, v[1].top, 0.5) && near(v[2].top, v[3].top, 0.5), `the values: ${v.map((b) => b.top)}`);
  await page.waitForFunction(() => document.querySelectorAll('.vd-summary > .metric').length === 4 && document.querySelector('.vd-table .tbl-count')?.textContent.trim(), null, { timeout: 20000 });
  const d = await boxes(page, '.vd-summary > .metric > .metric-value');
  assert.ok(near(d[0].top, d[1].top, 0.5) && near(d[2].top, d[3].top, 0.5), `the values of parked drain: ${d.map((b) => b.top)}`);
  const [bar, count, csv] = [await one(page, '.vd-table .tbl-bar'), await one(page, '.vd-table .tbl-count'), await one(page, '.vd-table .csv-btn')];
  assert.ok(count.right <= csv.left && near(csv.right, bar.right - 16, 1.5), `the count, then the button at the edge: ${JSON.stringify([bar, count, csv])}`);
  await page.locator('.cl-shares .metric').first().waitFor({ timeout: 15000 });
  const [name, value] = [await one(page, '.cl-shares .metric-label'), await one(page, '.cl-shares .metric-value')];
  assert.ok(value.left >= name.right && value.top < name.bottom && value.bottom > name.top);
  const key = await page.locator('.soc-key .k-limit').first().evaluate((e) => { const s = getComputedStyle(e); return e.getBoundingClientRect().width + parseFloat(s.marginLeft) + parseFloat(s.marginRight); });
  assert.ok(near(key, 12, 0.1), `the limit's key takes ${key} px, the square one 12`);
}));

test('heights on a phone do not follow its toolbar: no dvh on the detail pages', () => {
  for (const id of ['drive', 'charge', 'trip', 'timeline', 'statistics', 'efficiency', 'battery']) {
    assert.doesNotMatch(fs.readFileSync(path.join(PAGES, `${id}.css`), 'utf8'), /\ddvh/, id);
  }
});
