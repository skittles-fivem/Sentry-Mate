// How the lists look in Chromium on the dev server with made-up data, on a phone (390 px) and a computer (1440 px):
// - Drives, Charges, Places and Travel as cards: what each row says, in what order, in how little room, nothing lost;
// - the summaries: no last figure alone beside empty room;
// - Charges, Places and Travel on a computer: rows of two lines, prices on one edge, no table wider than its box;
// - Logbook: the purposes' buttons, its rules and its held column; Travel: its filters and its bars.
// Run: node --test ui/tools/look-lists.test.js. Skipped when Playwright is not installed.
'use strict';

const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
const PAGES_DIR = path.join(UI_DIR, 'packs', 'instrument', 'web', 'pages');
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const RUN = { skip: !playwright && 'Playwright is not installed', timeout: 120000 };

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

const DESKTOP = { viewport: { width: 1440, height: 900 } };
const PHONE = { viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true };

/** A page of its own; body(page) runs on it, and no script error may happen meanwhile. */
async function withPage(view, body) {
  const context = await browser.newContext({ ...view, locale: 'en-US', timezoneId: 'America/Los_Angeles', serviceWorkers: 'block' });
  await context.route(/^https?:\/\/(?!127\.0\.0\.1)/, (r) => r.abort()); // nothing leaves the machine
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  try {
    await body(page);
    assert.deepEqual(errors, []);
  } finally { await page.unrouteAll({ behavior: 'ignoreErrors' }); await context.close(); }
}
const open = async (page, address, id) => {
  await page.goto(server.origin + address);
  await page.waitForFunction((x) => document.documentElement.dataset.ready === x, id, { timeout: 30000 });
  await page.evaluate(() => document.fonts.ready.then(() => null));
};
/** The JSON answers of one path, each changed by change(body). */
const edited = (page, pathname, change) => page.route((u) => u.pathname === pathname, async (route) => {
  const { 'if-none-match': _, ...headers } = route.request().headers();
  const res = await route.fetch({ headers }), body = await res.json();
  await route.fulfill({ response: res, json: change(body) ?? body });
});
const ROWS = 'tbody tr:not(.tbl-empty, .tbl-skel)';
const median = (l) => [...l].sort((a, b) => a - b)[Math.floor(l.length / 2)];

/** What every card of a list shows. `folded`: the cells whose values stand in other cells there; `lead`: the cell on top. */
const cards = (page, list, folded, lead) => page.locator(`${list} ${ROWS}`).evaluateAll((rows, [foldedSel, leadSel]) => {
  const plain = (t) => t.replace(/\s+/g, ' ').trim();
  const mid = (e) => { const b = e.getBoundingClientRect(); return (b.top + b.bottom) / 2; };
  return rows.map((row) => {
    const text = plain(row.innerText), lost = [];
    for (const td of row.cells) {
      const says = plain(td.textContent), hidden = !td.getClientRects().length;
      if (td.matches(foldedSel)) {
        if (!hidden) lost.push(`${td.dataset.label} has a cell of its own`);
        else if (says && says !== '\u2014' && !text.includes(says)) lost.push(`${td.dataset.label}: ${says}`);
      } else if (hidden && says) lost.push(`${td.dataset.label} is hidden`);
    }
    const top = row.querySelector(leadSel).getBoundingClientRect(), start = row.querySelector('td.col-start');
    return { lost, height: row.getBoundingClientRect().height, lead: top.height, leadFirst: top.bottom <= start.getBoundingClientRect().top + 1,
      oneLine: Math.abs(mid(start.querySelector('.main')) - mid(start.querySelector('.start-sub'))) };
  });
}, [folded, lead]);

/* ------------------------------------------------------------------ cards on a phone */

for (const [size, view] of [['a phone', PHONE], ['a computer', DESKTOP]]) {
  test(`All cars on ${size}: a sold car is listed only while "Sold cars" is pressed`, RUN, () => withPage(view, async (page) => {
    await open(page, '/', 'fleet');
    const sold = page.locator('.fleet-table tbody tr.is-sold').first(), button = page.locator('.sold-toggle');
    await sold.waitFor({ state: 'attached' });
    assert.equal(await button.getAttribute('aria-pressed'), 'false');
    assert.equal(await sold.isVisible(), false);
    assert.equal(await page.locator('.fleet-table tbody tr:not(.is-sold)').first().isVisible(), true);
    await button.click();
    await sold.waitFor({ state: 'visible' });
    await button.click();
    await sold.waitFor({ state: 'hidden' });
  }));
}

test('Drives on a phone: the route heads the card, the start and the end share a line, and every value is there', RUN, () => withPage(PHONE, async (page) => {
  await open(page, '/cars/c1/drives?preset=30d', 'drives');
  await page.locator(`.drives-table ${ROWS}`).nth(3).waitFor();
  const all = await cards(page, '.drives-table', '.col-time, .col-outside', 'td.col-route');
  assert.ok(all.length > 3);
  for (const c of all) {
    assert.deepEqual(c.lost, []);
    assert.ok(c.leadFirst, 'the route is above the start');
    assert.ok(c.oneLine < 6, `the end is ${c.oneLine} px off the start's line`);
  }
  // (a route's third and fourth line, of long addresses, are its own)
  const high = all.map((c) => c.height - Math.max(0, c.lead - 40));
  assert.ok(median(high) < 230, high.join());
  // the tick box ends where the card's text does
  const off = await page.locator(`.drives-table ${ROWS}`).evaluateAll((l) => l.map((r) => {
    const tick = r.querySelector('td.col-pick input');
    return tick ? r.getBoundingClientRect().right - parseFloat(getComputedStyle(r).paddingRight) - tick.getBoundingClientRect().right : 0;
  }));
  assert.ok(off.every((x) => Math.abs(x) <= 1), off.join());
}));

test('Drives on a computer: the outside temperature keeps its place, not twice', RUN, () => withPage(DESKTOP, async (page) => {
  await open(page, '/cars/c1/drives?preset=30d', 'drives');
  await page.locator('.drives-table .soc-out').first().waitFor({ state: 'attached' });
  assert.equal(await page.locator('.drives-table .soc-out').filter({ visible: true }).count(), 0);
}));

test('Charges on a phone: the place heads the card with its charger beside it, and every value is there', RUN, () => withPage(PHONE, async (page) => {
  await open(page, '/cars/c1/charges?preset=all', 'charges');
  await page.locator(`.charges-table ${ROWS}`).nth(3).waitFor();
  const all = await cards(page, '.charges-table', '.col-charger, .col-kind, .col-power', 'td.col-place');
  assert.ok(all.length > 3);
  for (const c of all) {
    assert.deepEqual(c.lost, []);
    assert.ok(c.leadFirst, 'the place is above the start');
    assert.ok(c.oneLine < 6, `the end is ${c.oneLine} px off the start's line`);
  }
  assert.ok(median(all.map((c) => c.height)) < 250, all.map((c) => c.height).join());
  const tags = await page.locator('.charges-table td.col-place').evaluateAll((l) => l.filter((td) => td.querySelector('.charger-tag')).map((td) => {
    const name = td.querySelector('.main').getBoundingClientRect(), tag = td.querySelector('.charger-tag').getBoundingClientRect(), box = td.getBoundingClientRect();
    return { beside: tag.left >= name.right - 1 && tag.top < name.bottom && name.top < tag.bottom, right: box.right - tag.right };
  }));
  assert.ok(tags.length > 0 && tags.every((t) => t.beside && Math.abs(t.right) <= 1), JSON.stringify(tags));
  // a chart's name and its button share a line, the readout has the next one
  const head = await page.locator('.habit-block .chart-head').first().evaluate((e) => {
    const box = (s) => e.querySelector(s).getBoundingClientRect(), t = box('.chart-title'), b = box('button, a.btn'), r = box('.chart-read');
    return { beside: b.top < t.bottom && t.top < b.bottom && b.left >= t.right - 1, under: r.top >= Math.max(t.bottom, b.bottom) - 1 };
  });
  assert.deepEqual(head, { beside: true, under: true });
}));

test('Charges of every car on a phone: the car is on top, then the place', RUN, () => withPage(PHONE, async (page) => {
  await open(page, '/charges?preset=all&cars=all', 'charges');
  const row = page.locator(`.charges-table ${ROWS}`).first();
  await row.waitFor();
  const y = await row.evaluate((r) => ['.col-car', '.col-place', '.col-start'].map((s) => r.querySelector(s).getBoundingClientRect().top));
  assert.ok(y[0] < y[1] && y[1] < y[2], y.join());
}));

test('Places on a phone: a short card, the circle beside the price, and the search on the first screen', RUN, () => withPage(PHONE, async (page) => {
  await open(page, '/places', 'places');
  await page.locator(`.pl-saved ${ROWS}`).first().waitFor();
  const search = await page.locator('.places-page .field--search').boundingBox();
  assert.ok(search.y < PHONE.viewport.height / 2, `the search starts at ${search.y} px`);
  const all = await page.locator(`.pl-saved ${ROWS}`).evaluateAll((l) => l.map((r) => {
    const top = (s) => Math.round(r.querySelector(s).getBoundingClientRect().top);
    const last = [...(r.querySelector('.col-last .cell-text')?.children || [])].map((e) => e.getBoundingClientRect());
    return { height: r.getBoundingClientRect().height, beside: top('.col-circle') === top('.col-price'), history: top('.col-hist') < top('.col-circle'),
      last: last.length < 2 || last[1].top < last[0].bottom - 2, cells: [...r.cells].every((c) => c.getClientRects().length) };
  }));
  assert.ok(all.length > 0);
  for (const c of all) assert.deepEqual([c.beside, c.history, c.last, c.cells], [true, true, true, true]);
  assert.ok(median(all.map((c) => c.height)) < 300, all.map((c) => c.height).join());
  const left = await page.locator('.pl-saved td.col-price').evaluateAll((l) => l.map((e) => Math.round(e.getBoundingClientRect().left)));
  assert.equal(new Set(left).size, 1, `the prices of all cards start at one edge: ${left}`);
  // its history is never over the heading or under the next one, with links in it or plain words alone
  const over = await page.locator('.pl-saved td.col-hist').evaluateAll((l) => l.map((td, i) => {
    const box = td.querySelector('.pl-hist');
    if (i === 0) box.replaceChildren(...['No charges', 'No drives', 'No stops'].map((t) => Object.assign(document.createElement('span'), { textContent: t })));
    // (the words: a link's box is a finger high, and reaches into the gap on purpose)
    const texts = [], walk = document.createTreeWalker(box, NodeFilter.SHOW_TEXT);
    while (walk.nextNode()) { if (!walk.currentNode.data.trim()) continue; const r = document.createRange(); r.selectNodeContents(walk.currentNode); texts.push(...r.getClientRects()); }
    const own = td.getBoundingClientRect(), label = parseFloat(getComputedStyle(td, '::before').lineHeight) || 0;
    return [Math.min(...texts.map((t) => t.top)) - own.top - label, own.bottom - Math.max(...texts.map((t) => t.bottom))];
  }));
  for (const [above, under] of over) assert.ok(above >= -1 && under >= -1, JSON.stringify(over));
  // its second line stands close under the first where there is nothing to press in that one
  const apart = await page.locator('.pl-saved .pl-hist:not(:has(> a.link)):has(> .pl-hist-cars)').evaluateAll((l) => l.map((e) => {
    const word = (x) => { const w = document.createTreeWalker(x, NodeFilter.SHOW_TEXT); w.nextNode(); const r = document.createRange(); r.selectNodeContents(w.currentNode); return r.getClientRects()[0]; };
    return word(e.querySelector('.pl-hist-cars')).top - word(e.firstElementChild).bottom;
  }));
  for (const gap of apart) assert.ok(gap >= 0 && gap < 12, apart.join());
  // what places do is folded away, all of it there on a tap
  const help = page.locator('.pl-intro p');
  assert.equal(await help.count(), 3);
  assert.equal(await help.first().isVisible(), false);
  const fold = page.getByText('How places work');
  assert.ok((await page.locator('.pl-how > summary').boundingBox()).height >= 43);
  await fold.tap();
  for (let i = 0; i < 3; i++) assert.equal(await help.nth(i).isVisible(), true);
  assert.equal(await page.locator('.places-page .filter-bar .seg.seg--grid').count(), 1);
}));

test('Places on a phone: the stops stand beside the charges, never on a line of their own under the drives', RUN, () => withPage(PHONE, async (page) => {
  await open(page, '/places', 'places');
  const cell = page.locator('.pl-saved td.col-hist .pl-hist').first();
  await cell.waitFor();
  for (const width of [360, 390]) {
    await page.setViewportSize({ width, height: 844 });
    // (one car's drives: a plain link with its name, too long for the first line)
    const at = await cell.evaluate((box) => {
      const el = (tag, cls, text) => Object.assign(document.createElement(tag), { className: cls, textContent: text });
      box.replaceChildren(el('a', 'link', '100 charges'), el('a', 'link', '3,000 drives (A car with a name)'), el('span', 'sub', '2,000 stops'));
      const mid = (e) => { const b = e.getBoundingClientRect(); return (b.top + b.bottom) / 2; };
      return [...box.children].map(mid);
    });
    assert.ok(Math.abs(at[0] - at[2]) <= 3 && at[1] > at[0] + 10, `${width}: ${at}`);
  }
}));

test('Places on a computer: what places do stands open', RUN, () => withPage(DESKTOP, async (page) => {
  await open(page, '/places', 'places');
  assert.equal(await page.locator('.pl-how').count(), 0);
  assert.equal(await page.locator('.pl-intro p').filter({ visible: true }).count(), 3);
}));

test('Travel on a phone: a city\'s four counts share a row, and its lists are as wide as the search', RUN, () => withPage(PHONE, async (page) => {
  await open(page, '/travel?preset=30d', 'travel');
  await page.locator(`.tv-cities ${ROWS}`).first().waitFor();
  const all = await page.locator(`.tv-cities ${ROWS}`).evaluateAll((l) => l.map((r) => ({
    height: r.getBoundingClientRect().height, tops: new Set([...r.querySelectorAll('td.tv-n')].map((e) => Math.round(e.getBoundingClientRect().top))).size,
    counts: r.querySelectorAll('td.tv-n').length, cells: [...r.cells].every((c) => c.getClientRects().length), twice: [...r.querySelectorAll('.tv-where')].some((e) => e.getClientRects().length),
  })));
  for (const c of all) assert.deepEqual([c.counts, c.tops, c.cells, c.twice], [4, 1, true, false]);
  assert.ok(median(all.map((c) => c.height)) < 260, all.map((c) => c.height).join());
  const search = await page.locator('.tv-filters .field--search').boundingBox();
  for (const s of await page.locator('.tv-filters .filter > .select, .tv-filters .tv-pick-btn').all()) {
    const b = await s.boundingBox();
    assert.ok(Math.abs(b.x - search.x) <= 1 && Math.abs(b.width - search.width) <= 1, `${JSON.stringify(b)} under ${JSON.stringify(search)}`);
  }
}));

/* ------------------------------------------------------------------ summaries */

test('the summaries of Drives and Charges leave no figure alone beside empty room', RUN, async () => {
  for (const view of [PHONE, { viewport: { width: 1180, height: 900 } }]) {
    await withPage(view, async (page) => {
      for (const [id, grids] of [['drives', ['.drives-metrics']], ['charges', ['.charges-metrics', '.habit-figures']]]) {
        await open(page, `/cars/c1/${id}?preset=30d`, id);
        for (const grid of grids) {
          await page.locator(`${grid} .metric-value`).first().waitFor();
          const got = await page.locator(grid).evaluate((g) => {
            const rows = new Map();
            for (const e of g.children) { const b = e.getBoundingClientRect(), y = Math.round(b.top); rows.set(y, [...(rows.get(y) || []), b]); }
            const box = g.getBoundingClientRect();
            return { rows: [...rows.values()].map((r) => r.length), short: [...rows.values()].map((r) => Math.round(box.right - Math.max(...r.map((b) => b.right)))),
              lines: [...g.children].map((e) => parseFloat(getComputedStyle(e).borderLeftWidth) > 0) };
          });
          const where = `${grid} at ${view.viewport.width} px: ${JSON.stringify(got)}`;
          assert.ok(got.short.every((x) => Math.abs(x) <= 1), where);
          if (view !== PHONE && grid !== '.habit-figures' && got.lines.length === 5) {
            assert.deepEqual(got.rows, [3, 2], where);
            assert.deepEqual(got.lines, [false, true, true, false, true], where);
          }
          if (view === PHONE && grid === '.habit-figures') assert.deepEqual(got.rows, [2, 1], where);
        }
      }
    });
  }
});

/* ------------------------------------------------------------------ on a computer */

test('Charges on a computer: a price ends where its rate does, and a place with an address is a row of two lines', RUN, () => withPage(DESKTOP, async (page) => {
  const { id } = (await (await page.request.get(`${server.origin}/api/v1/places?limit=1`)).json()).items[0];
  await edited(page, '/api/v1/cars/c1/charges', (d) => d.items?.forEach((c) => Object.assign(c, { charger_type: 'supercharger', charger_type_set: false,
    place: { id, name: 'Sample stop', kind: 'other' }, address: { ...c.address, short: '1 Example Street, Sampletown' } })));
  await open(page, '/cars/c1/charges?preset=30d', 'charges');
  await page.locator(`.charges-table ${ROWS}`).first().waitFor();
  const costs = await page.locator('.charges-table td.col-cost').evaluateAll((l) => l.filter((td) => td.querySelector('a.cost-link') && td.querySelector('.sub')).map((td) => {
    const end = (node) => { const r = document.createRange(); r.selectNodeContents(node); return r.getBoundingClientRect().right; };
    return end([...td.querySelector('a.cost-link').childNodes].find((n) => n.nodeType === 3)) - end(td.querySelector('.sub'));
  }));
  assert.ok(costs.length > 0 && costs.every((x) => Math.abs(x) <= 1), costs.join());
  // the pen that shows on hover has its room beside the price, not over it
  const pens = await page.locator('.charges-table a.cost-link').evaluateAll((l) => l.map((a) => getComputedStyle(a).flexDirection));
  assert.ok(pens.every((x) => x === 'row'), pens.join());
  const rows = await page.locator(`.charges-table ${ROWS}`).evaluateAll((l) => l.map((r) => {
    const name = r.querySelector('.col-place .main').getBoundingClientRect(), tag = r.querySelector('.place-charger .charger-tag').getBoundingClientRect();
    return { height: r.getBoundingClientRect().height, beside: tag.left >= name.right - 1, address: r.querySelector('.col-place .sub').textContent };
  }));
  for (const r of rows) assert.ok(r.beside && r.height < 60 && r.address === '1 Example Street, Sampletown', JSON.stringify(r));
  // the heat map's note is whole
  const note = page.locator('.chart-read', { hasText: 'stronger colour = more sessions' });
  assert.ok(await note.evaluate((e) => e.scrollWidth <= e.clientWidth));
}));

test('Travel on a computer: no table is wider than its box, and the region stands under the city', RUN, async () => {
  await withPage(DESKTOP, async (page) => {
    await open(page, '/travel?preset=all', 'travel');
    await page.locator(`.tv-places ${ROWS}`).first().waitFor();
    const over = await page.locator('.tv-page .tbl-scroll').evaluateAll((l) => l.map((b) => [b.querySelector('.tbl')?.getAttribute('aria-label'), b.scrollWidth - b.clientWidth]).filter((x) => x[1] > 0));
    assert.deepEqual(over, []);
    const who = await page.locator('.tv-page td.tv-who').filter({ visible: true }).evaluateAll((l) => l.filter((e) => e.textContent.split(', ').length === 2).map((e) => { const r = document.createRange(); r.selectNodeContents(e); return [e.textContent, new Set([...r.getClientRects()].map((x) => Math.round(x.top))).size]; }));
    for (const [names, lines] of who) assert.equal(lines, 1, `${names} on one line`);
    for (const list of ['.tv-cities', '.tv-places']) {
      assert.equal(await page.locator(`${list} .tv-area`).filter({ visible: true }).count(), 0);
      const row = page.locator(`${list} ${ROWS}`).filter({ has: page.locator('.tv-where') }).first();
      assert.equal(await row.locator('.tv-where').innerText(), (await row.locator('td.tv-area').allTextContents()).filter((t) => t !== '\u2014').join(', '));
      // no heading to press for the region: the order is picked in the bar, on the filters' height and inside the bar
      const pick = page.locator(`${list} .tbl-sort-pick`);
      assert.equal(await pick.isVisible(), true, `${list}: the order can be picked`);
      const at = await page.locator(`${list} .tbl-bar`).evaluate((bar) => {
        const b = bar.getBoundingClientRect(), all = [...bar.querySelectorAll('.panel-title, .select, .tbl-count, .csv-btn')].map((e) => e.getBoundingClientRect());
        return { inside: all.every((r) => r.left >= b.left && r.right <= b.right + 1), apart: all.every((r, i) => all.every((q, k) => k <= i || r.right <= q.left + 1 || q.right <= r.left + 1 || r.bottom <= q.top + 1 || q.bottom <= r.top + 1)),
          heights: [...bar.querySelectorAll('.select')].map((e) => Math.round(e.getBoundingClientRect().height)) };
      });
      assert.ok(at.inside && at.apart && new Set(at.heights).size === 1, `${list}: ${JSON.stringify(at)}`);
      await pick.selectOption('region:asc');
      const names = (await page.locator(`${list} ${ROWS} td[data-label="Region"]`).allTextContents()).filter((t) => t !== '\u2014');
      assert.deepEqual(names, [...names].sort((a, b) => a.localeCompare(b, 'en')), `${list}: in the order picked`);
    }
  });
  await withPage({ viewport: { width: 1920, height: 1080 } }, async (page) => {
    await open(page, '/travel?preset=all', 'travel');
    assert.equal(await page.locator('.tv-cities th.tv-area').filter({ visible: true }).count(), 2, 'a wide list has both columns');
    assert.equal(await page.locator('.tv-cities .tv-where').filter({ visible: true }).count(), 0);
    assert.equal(await page.locator('.tv-cities .tbl-sort-pick').isVisible(), false, 'its headings give the order');
  });
});

test('Travel: the bars of one list are measured on tracks of one length', RUN, async () => {
  for (const view of [DESKTOP, PHONE]) {
    await withPage(view, async (page) => {
      await open(page, '/travel?preset=all&rank=dwell_ms', 'travel');
      await page.locator('.tv-bars .tv-bar').first().waitFor();
      const lists = await page.locator('.tv-bars').evaluateAll((l) => l.map((e) => [...e.querySelectorAll('.tv-bar')].map((b) => b.getBoundingClientRect().width)));
      for (const l of lists) assert.ok(Math.min(...l) > 0 && Math.max(...l) - Math.min(...l) <= 1, l.join());
      const ends = await page.locator('.tv-bars').evaluateAll((l) => l.map((e) => [...e.querySelectorAll('.tv-bar-val')].map((b) => { const r = document.createRange(); r.selectNodeContents(b); return r.getBoundingClientRect().right; })));
      for (const l of ends) assert.ok(Math.max(...l) - Math.min(...l) < 1, `the figures end at one edge: ${l}`);
    });
  }
});

test('Travel on a phone: the days in a city have a bar of two rows, and a row of figures starts level', RUN, () => withPage(PHONE, async (page) => {
  await open(page, '/travel?preset=all', 'travel');
  const bar = page.locator('.tv-days-slot .tbl-bar');
  await bar.locator('.csv-btn').waitFor();
  const at = await bar.evaluate((e) => { const box = (s) => e.querySelector(s).getBoundingClientRect(), s = box('.select'), b = box('.csv-btn'); return { level: b.top < s.bottom && s.top < b.bottom, edge: e.getBoundingClientRect().right - parseFloat(getComputedStyle(e).paddingRight) - b.right }; });
  assert.ok(at.level && Math.abs(at.edge) <= 1, JSON.stringify(at));
  const lines = await page.locator('.tv-fig-grid .metric-label').evaluateAll((l) => l.map((e) => { const r = document.createRange(); r.selectNodeContents(e); return new Set([...r.getClientRects()].map((x) => Math.round(x.top))).size; }));
  assert.ok(lines.length > 3 && lines.every((n) => n === 1), `every label is one line: ${lines}`);
}));

/* ------------------------------------------------------------------ filters on a computer */

for (const [what, address, id] of [['Charges', '/charges?cars=all', 'charges'], ['Drives', '/cars/c1/drives', 'drives']]) {
  test(`${what} on a computer: the last row of filters never holds one alone`, RUN, async () => {
    // (at 1440 on a big screen too, where the page is drawn bigger)
    for (const view of [DESKTOP, { ...DESKTOP, screen: { width: 3072, height: 1728 }, deviceScaleFactor: 1.25 }]) {
      await withPage(view, async (page) => {
        await open(page, address, id);
        for (const width of view === DESKTOP ? [800, 1024, 1280, 1440, 1920] : [1440]) {
          await page.setViewportSize({ width, height: 900 });
          const got = await page.locator('.filter-bar').first().evaluate((bar) => {
            const parts = [...bar.children].flatMap((e) => (e.matches('.filter-tail') ? [...e.children] : [e])).filter((e) => !e.matches('.filters-hint') && e.getClientRects().length).map((e) => e.getBoundingClientRect());
            const last = Math.max(...parts.map((b) => b.bottom)), room = bar.getBoundingClientRect();
            return { all: parts.length, last: parts.filter((b) => b.bottom > last - 12).length, over: Math.max(...parts.map((b) => b.right)) - room.right };
          });
          assert.ok(got.all > 5 && got.last >= 2 && got.over <= 1, `${width}: ${JSON.stringify(got)}`);
        }
      });
    }
  });
}

/* ------------------------------------------------------------------ Logbook */

test('Logbook on a phone: the purposes are even buttons, a rule keeps its button on its first line, the held column is narrow', RUN, () => withPage(PHONE, async (page) => {
  await edited(page, '/api/v1/cars/c1/purpose-rules', (d) => { d.items = [{ id: 'r1', purpose: 'commute', from_place: null, to_place: null, days: 'mon-fri' }]; });
  await open(page, '/cars/c1/logbook?preset=30d', 'logbook');
  const seg = await page.locator('.lb-seg .seg-btn').evaluateAll((l) => l.slice(1).map((e) => e.getBoundingClientRect().width));
  assert.ok(seg.length > 1 && Math.max(...seg) - Math.min(...seg) <= 1, seg.join());
  const [pick, all] = [await page.locator('.lb-filters .filter-bar > .btn').first().boundingBox(), await page.locator('.lb-seg').boundingBox()];
  assert.ok(Math.abs(pick.x - all.x) <= 1 && Math.abs(pick.width - all.width) <= 1, `the car has the whole row: ${JSON.stringify([pick, all])}`);
  const unset = await page.locator('.lb-totals .lb-unset, .lb-unset').filter({ visible: true }).evaluateAll((l) => l.map((e) => { const r = document.createRange(); r.setStartAfter(e.querySelector('.ico')); r.setEndAfter(e.lastChild); return { icon: e.querySelector('.ico').getBoundingClientRect().right, lefts: [...r.getClientRects()].filter((x) => x.width > 5).map((x) => x.left) }; }));
  for (const u of unset) assert.ok(Math.min(...u.lefts) >= u.icon - 1, `every line starts after the icon: ${JSON.stringify(u)}`);
  const rule = page.locator('.lb-rule').first();
  await rule.waitFor();
  const at = await rule.evaluate((e) => {
    const box = (s) => e.querySelector(s).getBoundingClientRect(), p = box('.lb-purpose'), b = box('.btn'), t = box('.lb-rule-text');
    return { level: b.top < p.bottom && p.top < b.bottom, right: Math.round(e.getBoundingClientRect().right - parseFloat(getComputedStyle(e).paddingRight) - 1 - b.right), under: t.top >= b.bottom };
  });
  assert.ok(at.level && at.under && Math.abs(at.right) <= 1, JSON.stringify(at));
  const cell = await page.locator('.lb-table tbody tr[data-vl-row]:not(.tbl-skel) td:first-child').first().evaluate((e) => { const s = getComputedStyle(e); return [parseFloat(s.paddingLeft), parseFloat(s.paddingRight)]; });
  assert.deepEqual(cell, [4, 8]);
  // the third figure of the continuity check has its row to itself, over the whole width
  const cont = await page.locator('.lb-cont .figures').first().evaluate((g) => ({ all: g.getBoundingClientRect().width, last: g.lastElementChild.getBoundingClientRect().width, n: g.children.length }));
  assert.ok(cont.n === 3 && Math.abs(cont.all - cont.last) <= 1, JSON.stringify(cont));
}));

test('Logbook on a computer: the three figures of the continuity check share a row in a narrow panel too', RUN, () => withPage(DESKTOP, async (page) => {
  await open(page, '/cars/c1/logbook?preset=30d', 'logbook');
  const tops = await page.locator('.lb-cont .figures').first().evaluate((g) => {
    g.style.width = '31rem';
    return [...g.children].map((e) => Math.round(e.getBoundingClientRect().top));
  });
  assert.equal(tops.length, 3);
  assert.equal(new Set(tops).size, 1, tops.join());
}));

/* ------------------------------------------------------------------ small things */

test('heights on these pages do not follow a phone\'s moving bars, and the car button can be told apart', () => {
  for (const name of ['drives', 'charges', 'places', 'travel', 'logbook']) assert.doesNotMatch(fs.readFileSync(path.join(PAGES_DIR, `${name}.css`), 'utf8'), /\ddvh\b/, name);
  assert.match(fs.readFileSync(path.join(PAGES_DIR, 'drives.js'), 'utf8'), /class: 'btn head-car'[^\n]*'Switch car'/);
});
