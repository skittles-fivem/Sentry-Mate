// The shared look of the pages (app.css and core/), in Chromium on the dev server with made-up data, on an upright phone
// (390 x 844, a finger) and a computer (1440 x 900). What pages put together from shared classes is measured on a small
// made-up part added to a page, so it holds whichever page uses it:
//   - a head's facts run on as text; its buttons stand at its right on every wide screen;
//     its car and period buttons are not repeated on a phone; buttons in even rows, the arrows beside the link back;
//     the first line of every head at one height;
//   - a table's bar in two rows; a panel's button at one of two places; choices in even columns; figures two across;
//   - a value keeps its column and its line; chart keys and bar values keep their edge; notes stand apart;
//   - a switch takes a whole finger; the menu and the car switcher leave the keyboard down; a tap shows at once;
//   - sheets, scrolling, and no hover left behind by a tap.
// Run: node --test ui/tools/look-shared.test.js. Skipped when Playwright is not installed.
'use strict';

const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const RUN = { skip: !playwright && 'Playwright is not installed', timeout: 180000 };

function devServer(extra = []) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'),
      '--port', '0', '--freeze-clock', ...extra], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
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
  server = await devServer();
});
after(async () => {
  await browser?.close();
  await server?.stop();
});

const PHONE = { viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true };
const SMALL = { viewport: { width: 360, height: 740 }, isMobile: true, hasTouch: true };
const DESKTOP = { viewport: { width: 1440, height: 900 } };

/** Runs `body({ page, context })` in a new window of `size`; no error of the page is let through. */
async function withPage(size, body) {
  const context = await browser.newContext({ ...size, locale: 'en-US', timezoneId: 'America/Los_Angeles', serviceWorkers: 'block' });
  try {
    await context.route(/^https?:\/\/(?!127\.0\.0\.1)/, (r) => r.abort());
    const page = await context.newPage();
    const errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    await body({ page, context });
    assert.deepEqual(errors, []);
  } finally { for (const p of context.pages()) await p.unrouteAll({ behavior: 'ignoreErrors' }); await context.close(); }
}
const ready = (page, id) => page.waitForFunction((x) => document.documentElement.dataset.ready === x, id, { timeout: 30000 });
async function open(page, at, id) {
  await page.goto(`${server.origin}${at}`);
  await ready(page, id);
}
const near = (a, b, d, what) => assert.ok(Math.abs(a - b) <= d, `${what}: ${a} and ${b}`);

/** Puts `html` at the start of the page and returns the boxes of its elements with a data-t, by that name (a list each). */
async function part(page, html) {
  await page.evaluate((x) => {
    document.getElementById('part')?.remove();
    const el = document.createElement('div');
    el.id = 'part';
    el.innerHTML = x;
    document.getElementById('view').prepend(el);
    window.scrollTo(0, 0);
  }, html);
  await page.waitForTimeout(150); // (the whole-pixel run after a change)
  return page.evaluate(() => {
    const box = (e) => { const r = e.getBoundingClientRect(); return { left: r.left, right: r.right, top: r.top, bottom: r.bottom, width: r.width, height: r.height, seen: r.width > 0 && r.height > 0 && getComputedStyle(e).visibility === 'visible' }; };
    const out = { part: box(document.getElementById('part')) };
    for (const e of document.querySelectorAll('#part [data-t]')) (out[e.dataset.t] ??= []).push(box(e));
    return out;
  });
}
/** The boxes in rows, by what stands beside each other. */
function rows(boxes) {
  const out = [];
  for (const b of boxes.filter((x) => x.seen).sort((a, c) => a.top - c.top || a.left - c.left)) {
    const row = out.find((r) => b.top < r[0].bottom - 1 && b.bottom > r[0].top + 1);
    if (row) row.push(b); else out.push([b]);
  }
  return out;
}

/* ------------------------------------------------------------------ page heads */

test('A page head\'s facts run on as text on a phone, with no dot at a line\'s start or end', RUN, () => withPage(PHONE, async ({ page }) => {
  await open(page, '/cars/c1/drives', 'drives');
  const facts = await page.locator('.page-head .page-sub > :not(.sep)').evaluateAll((l) => l.map((e) => { const r = e.getBoundingClientRect(); return { top: r.top, bottom: r.bottom }; }));
  assert.ok(facts.length >= 2);
  const dot = '<span class="sep" aria-hidden="true"></span>';
  const got = await part(page, `<div class="page-head"><div class="page-head-text"><p class="page-sub" data-t="sub"><span data-t="fact">12 drives</span>${dot}<span data-t="fact">34 mi</span>${dot}<span data-t="fact">a longer fact that has to take the next line of the screen</span></p></div></div>`);
  const [a, b, c] = got.fact;
  near(a.top, b.top, 1, 'two short facts share a line');
  assert.ok(b.left - a.right >= 20, 'with room for the dot');
  assert.ok(c.top >= a.bottom - 1, 'the long one wraps');
  const dots = await page.evaluate(() => {
    const sub = document.querySelector('#part .page-sub'), at = sub.getBoundingClientRect().left;
    const cut = /inset\(.*?(-[\d.]+)px\)$/.exec(getComputedStyle(sub).clipPath);
    return { marks: [...sub.querySelectorAll('.sep')].filter((e) => e.getClientRects().length).length, cut: at + Number(cut?.[1] ?? NaN),
      drawn: [...sub.querySelectorAll('.sep + *')].map((e) => e.getBoundingClientRect().left + parseFloat(getComputedStyle(e, '::before').left)) };
  });
  assert.equal(dots.marks, 0);
  assert.ok(dots.drawn[0] > dots.cut + 5, 'the dot between two facts of one line is seen');
  assert.ok(dots.drawn[1] + 4 <= dots.cut + 0.5, `the one before a line's first fact is cut: ${JSON.stringify(dots)}`);
}));

const HEAD_BUTTONS = '<button class="btn head-car" data-t="car">Switch car</button><button class="btn head-period" data-t="period">Period</button>';
test('A phone does not repeat the car and the period in a page\'s head; a computer has both there', RUN, async () => {
  for (const [size, phone] of [[PHONE, true], [DESKTOP, false]]) {
    await withPage(size, async ({ page }) => {
      await open(page, '/cars/c1/drives', 'drives');
      const only = await part(page, `<div class="page-head"><div class="page-head-text"><h1 class="page-title">A page</h1></div><div class="page-actions" data-t="actions">${HEAD_BUTTONS}</div></div>`);
      const more = await part(page, `<div class="page-head"><div class="page-head-text"><h1 class="page-title">A page</h1></div><div class="page-actions" data-t="actions">${HEAD_BUTTONS}<button class="btn" data-t="other">Reload</button></div></div>`);
      for (const k of ['car', 'period', 'actions']) assert.equal(only[k][0].seen, !phone, `${k}, ${phone ? 'phone' : 'computer'}`);
      assert.deepEqual([more.car[0].seen, more.period[0].seen, more.other[0].seen], [!phone, !phone, true]);
    });
  }
  // a page with no period bar keeps the button that opens it
  await withPage(PHONE, async ({ page }) => {
    await open(page, '/places', 'places');
    const got = await part(page, `<div class="page-actions" data-t="actions">${HEAD_BUTTONS}</div>`);
    assert.deepEqual([got.car[0].seen, got.period[0].seen], [false, true]);
  });
});

test('A head\'s buttons stand in even rows on a phone, its arrows beside the link back', RUN, async () => {
  const head = (steps, words) => `<div class="page-head" data-t="head"><div class="page-head-text"><a class="back" href="#" data-t="back">Drives</a><span class="eyebrow" data-t="eyebrow">Drive</span><h1 class="page-title">Oak Street → Maple Avenue, by the long way round</h1></div>
    <div class="page-actions" data-t="actions">${steps ? '<span class="page-steps"><a class="btn btn--icon" href="#" data-t="step">‹</a><a class="btn btn--icon" href="#" data-t="step">›</a></span>' : ''}${words.map((w) => `<a class="btn" href="#" data-t="btn">${w}</a>`).join('')}</div></div>`;
  for (const size of [SMALL, PHONE]) {
    await withPage(size, async ({ page }) => {
      await open(page, '/cars/c1/drives', 'drives');
      const got = await part(page, head(true, ['Charge before', 'Charge after', 'That day', 'As a trip']));
      const lines = rows(got.btn);
      assert.deepEqual(lines.map((r) => r.length), [2, 2]);
      for (const r of lines) { near(r[1].right, got.actions[0].right, 1, 'a row ends at the edge'); near(r[0].width, r[1].width, 1.5, 'its buttons are as wide as each other'); }
      const [a, b] = got.step, back = got.back[0];
      near(a.top, back.top, 1, 'the arrows are level with the link back');
      assert.ok(back.right <= a.left && a.right <= b.left, 'and clear of it');
      near(b.right, got.head[0].right, 1, 'at the right edge');
      assert.ok(got.eyebrow[0].top >= b.bottom - 5, 'the next line starts under them');
      assert.ok(a.width >= 44 && a.height >= 44);
      const one = await part(page, head(false, ['That day']));
      assert.ok(one.btn[0].width < one.actions[0].width * 0.6, 'a button alone keeps its own width');
    });
  }
  await withPage(DESKTOP, async ({ page }) => {
    await open(page, '/cars/c1/drives', 'drives');
    const got = await part(page, head(true, ['Charge before', 'That day']));
    assert.equal(rows([...got.step, ...got.btn]).length, 1, 'a computer keeps them all in one row');
  });
});

test('A head\'s buttons stand at its right on every wide screen, however long its text; the text wraps beside them', RUN, async () => {
  const fact = '<span>Made-up fact number one</span><span class="sep"></span>';
  const head = (long, words) => `<div class="page-head" data-t="head"><div class="page-head-text" data-t="text"><h1 class="page-title" data-t="title">A page</h1>${long ? `<p class="page-sub">${fact.repeat(8)}<span>The last one</span></p><p class="page-purpose">${'What this page is for, at some length. '.repeat(6)}</p>` : ''}</div>
    <div class="page-actions" data-t="actions">${words.map((w) => `<a class="btn" href="#" data-t="btn">${w}</a>`).join('')}</div></div>`;
  // (the last one: 3840 x 2160 at 125 %, where the page is drawn bigger and the menu is a rail of icons)
  for (const size of [{ viewport: { width: 1024, height: 768 } }, DESKTOP, { viewport: { width: 1920, height: 1080 } },
    { viewport: { width: 1440, height: 900 }, screen: { width: 3072, height: 1728 }, deviceScaleFactor: 1.25 }]) {
    await withPage(size, async ({ page }) => {
      await open(page, '/cars/c1/drives', 'drives');
      const at = JSON.stringify(size);
      for (const words of [['Reload'], ['Switch car', 'Compare cars'], ['A car', 'A period of time', 'Reload', 'Server and storage', 'One more button', 'And another one']]) {
        for (const long of [false, true]) {
          const got = await part(page, head(long, words)), h1 = got.head[0], text = got.text[0], acts = got.actions[0];
          assert.ok(acts.left >= text.right && acts.top < text.bottom, `${at}: ${words.length} buttons beside the text, ${long ? 'long' : 'short'}`);
          near(Math.max(...got.btn.map((b) => b.right)), h1.right, 1.5, `${at}: they end at the right edge`);
          for (const b of got.btn) assert.ok(b.left >= text.right && b.right <= h1.right + 1.5, `${at}: none over the text or past the edge`);
          assert.ok(text.width >= 380, `${at}: the text keeps its room (${text.width})`);
        }
      }
    });
  }
  // a narrow window: under the text, from its left edge, where both do not fit in one row
  await withPage({ viewport: { width: 768, height: 1024 } }, async ({ page }) => {
    await open(page, '/cars/c1/drives', 'drives');
    const got = await part(page, head(true, ['Switch car', 'Compare cars']));
    assert.ok(got.actions[0].top >= got.text[0].bottom);
    near(got.btn[0].left, got.text[0].left, 1, 'they begin where the text does');
  });
});

test('The first line of a head stands at one height, link or not', RUN, () => withPage(PHONE, async ({ page }) => {
  await open(page, '/cars/c1/drives', 'drives');
  const mid = (b) => (b.top + b.bottom) / 2;
  const first = async (line) => {
    const got = await part(page, `<div class="page-head" data-t="head"><div class="page-head-text">${line}<h1 class="page-title" data-t="title">A page</h1></div></div>`);
    return { line: mid(got.line[0]) - got.head[0].top, title: got.title[0].top - got.head[0].top };
  };
  const words = await first('<span class="eyebrow" data-t="line">Your cars</span>');
  const back = await first('<a class="back" href="#" data-t="line">Drives</a>');
  near(back.line, words.line, 4, 'the first line');
  near(back.title, words.title, 9, 'the title');
  await open(page, '/settings/import', 'import');
  const trail = await page.evaluate(() => { const h = document.querySelector('.page-head').getBoundingClientRect(), a = document.querySelector('.page-head .eyebrow a').getBoundingClientRect(); return (a.top + a.bottom) / 2 - h.top; });
  near(trail, words.line, 4, 'a trail of links');
}));

/* ------------------------------------------------------------------ table bars, panel heads, choices */

test('"Download CSV" shows as "CSV" on a phone, with its words whole for a screen reader', RUN, async () => {
  const wide = {};
  for (const [name, size] of [['phone', PHONE], ['computer', DESKTOP]]) {
    await withPage(size, async ({ page }) => {
      await open(page, '/cars/c1/drives', 'drives');
      const btn = page.locator('.drives-table .csv-btn').first();
      await btn.waitFor({ timeout: 15000 });
      assert.equal(await btn.textContent(), 'Download CSV');
      wide[name] = await btn.evaluate((e) => ({ all: e.getBoundingClientRect().width, word: e.querySelector('.csv-word').getBoundingClientRect().width }));
    });
  }
  assert.ok(wide.phone.all < 100 && wide.phone.word <= 1, JSON.stringify(wide));
  assert.ok(wide.computer.word > 40, 'a computer shows both words');
  // a button that names its table says no more there, and all of it on a computer
  await withPage(PHONE, async ({ page }) => {
    await open(page, '/reports/wall-connector', 'wall-connector-report');
    const btn = page.locator('.wcr-csv .csv-btn');
    await btn.waitFor({ timeout: 15000 });
    assert.equal(await btn.textContent(), 'Download sessions (CSV)');
    assert.ok((await btn.boundingBox()).width < 100);
  });
});

test('A table\'s bar takes two rows at most on a phone, its count at the right edge', RUN, () => withPage(PHONE, async ({ page }) => {
  for (const [at, id, table] of [['/cars/c1/drives', 'drives', '.drives-table'], ['/cars/c1/charges', 'charges', '.charges-table']]) {
    await open(page, at, id);
    await page.waitForFunction((s) => document.querySelector(`${s} .tbl-count`)?.textContent.trim(), table, { timeout: 15000 });
    const got = await page.locator(`${table} .tbl-bar`).first().evaluate((bar) => {
      const r = bar.getBoundingClientRect(), pad = parseFloat(getComputedStyle(bar).paddingRight);
      return { edge: r.right - pad, count: bar.querySelector('.tbl-count').getBoundingClientRect().right,
        items: [...bar.children].map((e) => { const b = e.getBoundingClientRect(); return { left: b.left, right: b.right, top: b.top, bottom: b.bottom, seen: b.width > 0 && b.height > 0 }; }) };
    });
    assert.ok(rows(got.items).length <= 2, `${id}: ${JSON.stringify(got.items)}`);
    near(got.count, got.edge, 1, `${id}: the count`);
  }
  // with no order to pick, the title, the count and the button share one row
  const bar = await part(page, `<section class="panel tbl-panel"><div class="tbl-bar"><h2 class="panel-title" data-t="item">By energy</h2><span class="tbl-count" data-t="item">2 rows</span><span class="tbl-csv" data-t="item"><button class="btn btn--sm csv-btn" type="button">CSV</button></span></div></section>`);
  assert.equal(rows(bar.item).length, 1, JSON.stringify(bar));
  // a long title takes two lines before the button stands alone; a search has the row under them
  for (const width of [360, 390]) {
    await page.setViewportSize({ width, height: 844 });
    const long = await part(page, `<section class="panel tbl-panel"><div class="tbl-bar"><h2 class="panel-title" data-t="item">Module firmware history</h2><label class="field field--search" data-t="search" style="width: 100%"><input class="input"></label><span class="tbl-count" data-t="item">13 rows</span><span class="tbl-csv" data-t="item"><button class="btn btn--sm csv-btn" type="button">CSV</button></span></div></section>`);
    assert.equal(rows(long.item).length, 1, `${width}: ${JSON.stringify(long)}`);
    assert.ok(long.search[0].top >= Math.max(...long.item.map((x) => x.bottom)) - 1, `${width}: ${JSON.stringify(long)}`);
  }
  await page.setViewportSize(PHONE.viewport);
  // All cars picks the order in the list above it
  await open(page, '/', 'fleet');
  await page.locator('.fleet-table .csv-btn').first().waitFor({ timeout: 15000 });
  const fleet = await page.locator('.fleet-table .tbl-bar').first().evaluate((e) => ['.panel-title', '.csv-btn'].map((s) => { const b = e.querySelector(s).getBoundingClientRect(); return [b.top, b.bottom]; }));
  assert.ok(fleet[0][0] < fleet[1][1] && fleet[1][0] < fleet[0][1], `All cars: ${JSON.stringify(fleet)}`);
}));

test('A panel\'s button stands on its title\'s line at the right, or at the left under it', RUN, () => withPage(PHONE, async ({ page }) => {
  await open(page, '/cars/c1/drives', 'drives');
  const head = (title) => part(page, `<section class="panel panel-pad"><div class="panel-head" data-t="head"><h2 class="panel-title" data-t="title">${title}</h2><span class="row" data-t="row"><button class="btn btn--sm" data-t="btn">Whole drive</button></span></div></section>`);
  const short = await head('Charts');
  assert.equal(rows([short.title[0], short.btn[0]]).length, 1, 'a short title has the button beside it');
  near(short.btn[0].right, short.head[0].right, 1, 'at the right edge');
  const long = await head('Power and speed over the whole of the drive');
  assert.equal(rows([long.title[0], long.btn[0]]).length, 2);
  near(long.btn[0].left, long.head[0].left, 1, 'at the left edge');
}));

test('Choices that take several rows on a phone stand in even columns', RUN, () => withPage(PHONE, async ({ page }) => {
  await open(page, '/cars/c1/drives', 'drives');
  const seg = (words) => part(page, `<div class="seg seg--grid" role="group" data-t="seg">${words.map((w) => `<button class="seg-btn" type="button" data-t="btn">${w}</button>`).join('')}</div>`);
  const nine = rows((await seg(['All', 'Drives', 'Charges', 'Parked', 'Asleep', 'Updates', 'No data at all', 'Away', 'Other'])).btn);
  assert.deepEqual(nine.map((r) => r.length), [3, 3, 3]);
  for (const r of nine) r.forEach((b, i) => { near(b.left, nine[0][i].left, 1, `column ${i + 1}`); near(b.right, nine[0][i].right, 1, `column ${i + 1}`); assert.ok(b.height >= 44); });
  const five = rows((await seg(['All', 'Home', 'Work', 'Charging', 'Other'])).btn);
  assert.deepEqual(five.map((r) => r.length), [3, 2]);
  near(five[1][0].left, five[0][0].left, 1, 'the second row starts at the edge');
  near(five[1][1].right, five[0][2].right, 1, 'and ends at it');
}));

/* ------------------------------------------------------------------ figures, rows, cards */

test('Figures stand two across on a phone', RUN, () => withPage(PHONE, async ({ page }) => {
  await open(page, '/cars/c1/statistics', 'statistics');
  await page.locator('.st-totals .metric').nth(3).waitFor({ timeout: 15000 });
  const tops = await page.locator('.st-totals .metric').evaluateAll((l) => l.map((e) => Math.round(e.getBoundingClientRect().top)));
  assert.ok(tops.length - new Set(tops).size >= 2, `the totals: ${tops}`);
  const metric = (n) => `<div class="metric" data-t="m"><span class="metric-label">Figure ${n}</span><span class="metric-value">${n} kWh</span></div>`;
  const got = await part(page, `<section class="panel panel-pad"><div class="figures">${[1, 2, 3, 4].map(metric).join('')}</div></section>`);
  assert.deepEqual(rows(got.m).map((r) => r.length), [2, 2]);
}));

test('A name-and-value row keeps its shape on a phone, whatever its value', RUN, () => withPage(PHONE, async ({ page }) => {
  await open(page, '/cars/c1/drives', 'drives');
  const row = (name, value) => part(page, `<section class="panel panel-pad"><dl class="kv"><div class="kv-row" data-t="row"><dt data-t="name">${name}</dt><dd data-t="value">${value}</dd></div></dl></section>`);
  const [a, b] = [await row('Newest value from the car', '5 min ago'), await row('Newest value from the car', '12 min ago')];
  assert.equal(b.row[0].height, a.row[0].height);
  const long = await row('Energy from the grid', '1,234 kWh over 12 months and 3 days, taxes left out');
  assert.ok(long.value[0].top < long.name[0].bottom && long.value[0].left >= long.name[0].right, 'a long value wraps beside its name, not under it');
  near(long.value[0].right, long.row[0].right, 1, 'at the right edge');
  // a name takes the room its value leaves: no second line beside empty space
  const one = (await row('Speed', '94')).name[0].height;
  for (const [name, value] of [['Infotainment computer Infotainment', '23.0 °C'], ['Energy still to the charge limit', '8.1 kWh'], ['Driven since logging began', '11,887 km']]) assert.ok((await row(name, value)).name[0].height < one * 1.5, `${name}: one line`);
}));

test('A name with an icon and its value stand on one line of text', RUN, async () => {
  for (const size of [PHONE, DESKTOP]) {
    await withPage(size, async ({ page }) => {
      await open(page, '/cars/c1', 'car');
      const off = await page.evaluate(() => {
        const top = (e) => { const w = document.createTreeWalker(e, NodeFilter.SHOW_TEXT, (n) => (n.data.trim() && n.parentElement.getClientRects().length ? 1 : 2)); if (!w.nextNode()) return null; const r = document.createRange(); r.selectNodeContents(w.currentNode); const b = r.getClientRects()[0]; return (b.top + b.bottom) / 2; };
        return [...document.querySelectorAll('.now-row--live .kv-row:has(> dt > .ico)')].filter((r) => r.getClientRects().length && !r.querySelector('dd :is(.btn, .select, .pill, .src)'))
          .map((r) => { const a = r.children[0].getBoundingClientRect(), b = r.children[1].getBoundingClientRect(); return b.top < a.bottom && a.top < b.bottom ? [r.textContent, top(r.children[0]) - top(r.children[1])] : null; }).filter(Boolean);
      });
      assert.ok(off.length > 3);
      assert.deepEqual(off.filter(([, d]) => !(Math.abs(d) < 1.5)), []);
    });
  }
});

test('A page\'s own columns for its rows hold on a phone, and a row whose name is buttons keeps their width', RUN, () => withPage(PHONE, async ({ page }) => {
  await open(page, '/help', 'help');
  const own = await part(page, '<section class="panel panel-pad help-about"><dl class="kv"><div class="kv-row"><dt data-t="name">Source code</dt><dd data-t="value">Not published yet</dd></div></dl></section>');
  near(own.value[0].left, own.name[0].left, 1, 'Help has the value under its name');
  assert.ok(own.value[0].top >= own.name[0].bottom - 1, JSON.stringify(own));
  const acts = await part(page, '<section class="panel panel-pad"><dl class="kv"><div class="kv-row" data-t="row"><dt data-t="name"><div class="row"><button class="btn" type="button">Cancel full rebuild</button><button class="btn" type="button">Start now</button></div></dt><dd>Paused</dd></div></dl></section>');
  assert.ok(acts.name[0].width > acts.row[0].width * 0.65, JSON.stringify(acts));
}));

test('The values side by side in a table\'s card stand on one line', RUN, () => withPage(PHONE, async ({ page }) => {
  await open(page, '/cars/c1/drives', 'drives');
  await part(page, '<section class="panel tbl-panel"><div class="tbl-scroll"><table class="tbl"><tbody><tr><td>Sunday</td><td data-label="Distance">12 mi</td><td data-label="Energy"><span class="cell-text"><span>3 kWh</span></span></td></tr></tbody></table></div></section>');
  const tops = await page.evaluate(() => ['12 mi', '3 kWh'].map((t) => {
    const w = document.createTreeWalker(document.querySelector('#part .tbl'), NodeFilter.SHOW_TEXT);
    while (w.nextNode()) if (w.currentNode.data === t) { const r = document.createRange(); r.selectNodeContents(w.currentNode); return r.getBoundingClientRect().top; }
    return NaN;
  }));
  assert.ok(Math.abs(tops[0] - tops[1]) < 0.5, tops.join(' '));
}));

test('A chart key\'s value stands under its name on a phone, a bar\'s value at the right edge, and two notes apart', RUN, () => withPage(PHONE, async ({ page }) => {
  await open(page, '/cars/c1/drives', 'drives');
  const chip = (name, v) => `<button class="legend-chip" type="button"><i class="legend-swatch"></i><span data-t="name">${name}</span><span class="steady" data-t="val"><span>${v}</span></span></button>`;
  const got = await part(page, `<div class="legend">${chip('Battery', '82 %')}${chip('Outside temperature', '61 °F')}</div>
    <ul class="hbars"><li><span class="hbar-label">0–10</span><span class="hbar"></span><span class="hbar-val">1 h 20 min</span></li></ul>
    <p class="note" data-t="note">One.</p><p class="note" data-t="note">Two.</p>`);
  got.name.forEach((n, i) => { near(got.val[i].left, n.left, 1, 'the value starts where the name does'); assert.ok(got.val[i].top >= n.bottom - 1, 'under it'); });
  near(got.name[0].top, got.name[1].top, 1, 'the names on one line');
  assert.equal(await page.locator('#part .hbar-val').evaluate((e) => getComputedStyle(e).textAlign), 'right');
  assert.ok(got.note[1].top - got.note[0].bottom >= 5, 'the notes');
}));

/* ------------------------------------------------------------------ a finger */

test('A switch takes a whole finger on a phone and is drawn as before', RUN, async () => {
  for (const [size, w, hgt] of [[PHONE, 44, 44], [DESKTOP, 40, 24]]) {
    await withPage(size, async ({ page }) => {
      await open(page, '/cars/c1/drives', 'drives');
      const got = await part(page, '<div class="panel-pad"><span class="switch" data-t="switch"><input type="checkbox" aria-label="On" data-t="input"><i aria-hidden="true" data-t="track"></i></span></div>');
      assert.deepEqual([got.input[0].width, got.input[0].height], [w, hgt]);
      assert.deepEqual([got.track[0].width, got.track[0].height], [40, 24]);
      near((got.input[0].left + got.input[0].right) / 2, (got.track[0].left + got.track[0].right) / 2, 0.5, 'its middle');
      near((got.input[0].top + got.input[0].bottom) / 2, (got.track[0].top + got.track[0].bottom) / 2, 0.5, 'its middle');
    });
  }
});

const focusAt = (page) => page.evaluate(() => { const a = document.activeElement; return a.tagName === 'INPUT' ? 'INPUT' : a.className; });
test('The menu and the car switcher opened with a finger leave the keyboard down; a key or a mouse goes to the box', RUN, async () => {
  await withPage(PHONE, async ({ page }) => {
    await open(page, '/cars/c1/drives', 'drives');
    await page.locator('.tab--menu').tap();
    await page.locator('.menu-panel[open]').waitFor({ timeout: 5000 });
    assert.equal(await focusAt(page), 'menu-groups');
    await page.locator('.menu-panel input').tap();
    assert.equal(await focusAt(page), 'INPUT', 'a tap on the box');
    await page.getByRole('button', { name: 'Close the menu' }).tap();
    await page.locator('.top-car').tap();
    await page.locator('.switcher[open] .sw-opt').first().waitFor({ timeout: 5000 });
    assert.equal(await focusAt(page), 'sw-list');
    await page.getByRole('button', { name: 'Close the list of cars' }).tap();
    assert.equal(await page.locator('dialog[open]').count(), 0, 'the button closes it');
    await page.evaluate(() => document.activeElement?.blur());
    await page.keyboard.press('/');
    await page.locator('.menu-panel[open]').waitFor({ timeout: 5000 });
    assert.equal(await focusAt(page), 'INPUT', 'a key');
    await page.keyboard.press('Escape');
    await page.keyboard.press('Control+k');
    await page.locator('.switcher[open]').waitFor({ timeout: 5000 });
    assert.equal(await focusAt(page), 'INPUT', 'a key');
    // the buttons themselves, pressed on a real keyboard
    await page.getByRole('button', { name: 'Close the list of cars' }).tap();
    for (const [button, sheet] of [['.tab--menu', '.menu-panel'], ['.top-car', '.switcher']]) {
      await page.locator(button).focus();
      await page.keyboard.press('Enter');
      await page.locator(`${sheet}[open]`).waitFor({ timeout: 5000 });
      assert.equal(await focusAt(page), 'INPUT', `${button} pressed by a key`);
      await page.locator(`${sheet}[open] .sw-search button`).tap();
    }
  });
  await withPage(DESKTOP, async ({ page }) => {
    await open(page, '/cars/c1/drives', 'drives');
    await page.locator('.finder-btn').click();
    assert.equal(await focusAt(page), 'INPUT');
    assert.equal(await page.locator('#menu-list').getAttribute('tabindex'), null);
  });
});

test('The close button of the menu and of the car switcher is whole on the narrowest phone with big text', RUN, () => withPage({ ...SMALL, viewport: { width: 320, height: 640 } }, async ({ page, context }) => {
  await context.addInitScript(() => { try { localStorage.setItem('sentrymate.device-size', '125'); } catch { /* a frame without storage */ } });
  await open(page, '/cars/c1/drives', 'drives');
  assert.equal(await page.evaluate(() => getComputedStyle(document.documentElement).fontSize), '20px');
  for (const [button, name] of [['.tab--menu', 'Close the menu'], ['.top-car', 'Close the list of cars']]) {
    await page.locator(button).tap();
    const close = page.getByRole('button', { name });
    await close.waitFor({ timeout: 5000 });
    const b = await close.boundingBox();
    assert.ok(b.x >= 0 && b.x + b.width <= 320 && b.width >= 44, `${name}: ${JSON.stringify(b)}`);
    await close.tap();
  }
}));

test('A page\'s tab and its period are there before the server has answered', RUN, () => withPage(PHONE, async ({ page }) => {
  let go = null;
  const held = new Promise((r) => { go = r; });
  await page.route('**/api/v1/setup*', async (r) => { await held; await r.continue(); });
  await page.goto(`${server.origin}/cars/c1/drives`);
  try {
    await page.locator('.tab[data-page="drives"][aria-current="page"]').waitFor({ timeout: 15000 });
    const bar = await page.evaluate(() => ({ text: document.querySelector('.dock .period-label').textContent, off: [...document.querySelectorAll('.dock .period button')].filter((b) => !b.closest('[popover]')).map((b) => b.disabled) }));
    assert.match(bar.text, /\S/, 'the bar says which period');
    assert.deepEqual(bar.off, [true, true, true], 'its buttons wait for the car\'s time zone');
  } finally { go(); }
  await ready(page, 'drives');
  assert.equal(await page.locator('.dock .period-btn').isDisabled(), false);
  await page.locator('.dock .period-btn').tap();
  await page.locator('.period-pop:popover-open').waitFor({ timeout: 5000 });
}));

test('The phone\'s dock has its full height before its bars are built', RUN, () => withPage(PHONE, async ({ page }) => {
  for (const [at, id] of [['/cars/c1', 'car'], ['/cars/c1/drives', 'drives'], ['/settings/display', 'settings-display']]) {
    await open(page, at, id);
    const got = await page.evaluate(() => {
      const dock = document.getElementById('dock'), high = () => dock.getBoundingClientRect().height, full = high(), bars = [...dock.childNodes];
      dock.replaceChildren();
      const bare = high();
      dock.replaceChildren(...bars);
      return { full, bare };
    });
    assert.ok(got.full > 40);
    near(got.bare, got.full, 0.5, at);
  }
}));

test('A phone\'s sheets come up from the bottom, end above the keyboard and blur nothing', RUN, () => withPage(PHONE, async ({ page }) => {
  await open(page, '/cars/c1/drives', 'drives');
  await page.evaluate(() => document.documentElement.style.setProperty('--kb', '300px'));
  const look = (sel) => page.locator(sel).evaluate((e) => {
    const name = getComputedStyle(e).animationName;
    // (at its first frame, played again: the sheet is where it stays, so nothing in it is off the screen meanwhile)
    e.style.animation = 'none';
    e.getBoundingClientRect();
    e.style.animation = '';
    const [run] = e.getAnimations();
    run.pause();
    run.currentTime = 0;
    const start = innerHeight - e.getBoundingClientRect().bottom;
    run.finish();
    const r = e.getBoundingClientRect();
    return { name, start, top: r.top, bottom: innerHeight - r.bottom, blur: getComputedStyle(e).backdropFilter, behind: getComputedStyle(e, '::backdrop').backdropFilter };
  });
  await page.locator('.tab--menu').tap();
  const menu = await look('.menu-panel[open]');
  await page.keyboard.press('Escape');
  await page.locator('.dock .period-btn').tap();
  const period = await look('.period-pop:popover-open');
  for (const s of [menu, period]) {
    assert.equal(s.name, 'sheet-up');
    near(s.bottom, 300, 1, 'the room of the keyboard');
    near(s.start, s.bottom, 1, 'as it comes up');
    assert.ok(s.top >= 0, `the sheet stays on the screen: ${s.top}`);
    assert.deepEqual([s.blur, s.behind], ['none', 'none']);
  }
}));

test('On a phone a swipe goes on past a box of rows, and the dock leaves the room to the keyboard', RUN, () => withPage(PHONE, async ({ page }) => {
  await open(page, '/places', 'places');
  const dock = () => page.locator('#dock').evaluate((e) => getComputedStyle(e).visibility);
  const box = page.locator('main input[type="search"]:visible').first();
  await box.tap();
  assert.equal(await dock(), 'hidden');
  await box.press('Enter');
  assert.equal(await dock(), 'visible');
  await part(page, '<div class="scroll-box"></div><div class="vl-box"></div>');
  const got = await page.evaluate(() => ({ on: [...document.querySelectorAll('#part > *')].map((e) => getComputedStyle(e).overscrollBehaviorY), tap: getComputedStyle(document.querySelector('.tab--menu')).touchAction }));
  assert.deepEqual(got, { on: ['auto', 'auto'], tap: 'manipulation' });
}));

test('A phone\'s keyboard put away leaves the field that brought it, and no other', RUN, () => withPage(PHONE, async ({ page }) => {
  await open(page, '/cars/c1/drives', 'drives');
  await part(page, ['checkbox', 'date', 'search', 'text'].map((t) => `<input type="${t}" id="kb-${t}" aria-label="${t}">`).join('') + '<textarea id="kb-area" aria-label="area"></textarea>');
  const height = async (h) => {
    await page.setViewportSize({ width: 390, height: h });
    await page.waitForFunction((x) => window.innerHeight === x, h, { timeout: 5000 });
    await page.waitForTimeout(150); // (the page has heard of it)
  };
  for (const [id, stays] of [['checkbox', true], ['date', true], ['search', false], ['text', false], ['area', false]]) {
    await height(500);
    await page.locator(`#kb-${id}`).focus();
    await height(844);
    assert.equal(await page.evaluate((x) => document.activeElement?.id === x, `kb-${id}`), stays, id);
  }
}));

test('A phone\'s browser bar sliding away does not measure the page again; a new width does', RUN, () => withPage(PHONE, async ({ page }) => {
  await open(page, '/cars/c1/drives', 'drives');
  await page.waitForTimeout(1500); // (what still comes in after the page is there)
  // a run puts back the sizes the last one gave and sets them again
  await page.evaluate(() => { window.__runs = 0; new MutationObserver((l) => { window.__runs += l.length; }).observe(document.getElementById('view'), { subtree: true, attributes: true, attributeFilter: ['style'] }); });
  const after = async (f) => { await page.evaluate(() => { window.__runs = 0; }); await page.evaluate(f); await page.waitForTimeout(400); return page.evaluate(() => window.__runs); };
  assert.equal(await after(() => window.dispatchEvent(new Event('resize'))), 0, 'the same width');
  assert.ok(await after(() => window.dispatchEvent(new Event('phonelayout'))) > 0, 'a run is seen by this test');
  await page.setViewportSize({ width: 400, height: 844 });
  await page.waitForFunction(() => window.__runs > 0, null, { timeout: 5000 });
}));

test('A hover shows only where a pointer can hover, a press shows on a phone, and a quick check does not dim the page', RUN, () => withPage(PHONE, async ({ page }) => {
  await open(page, '/cars/c1/drives', 'drives');
  const got = await page.evaluate(() => {
    const WANT = ['.btn:hover', '.btn--ghost:hover', '.btn--primary:hover', '.seg-btn:hover', '.period-btn:not(:disabled):hover', '.menu-item:hover', '.tl-item--link:hover'];
    const found = {};
    let press = '';
    const walk = (list, hover) => { for (const r of list) {
      if (r.selectorText) {
        for (const s of WANT) if (r.selectorText.split(',').some((x) => x.trim() === s)) (found[s] ??= []).push(hover);
        if (r.selectorText.endsWith(':active') && r.style.opacity) press = r.style.opacity;
      } else if (r.cssRules) walk(r.cssRules, hover || /hover:\s*hover/.test(r.media?.mediaText || ''));
    } };
    walk([...document.styleSheets].find((s) => /\/app\.css/.test(s.href || '')).cssRules, false);
    document.documentElement.setAttribute('data-stale', '');
    const wait = getComputedStyle(document.getElementById('view')).transitionDelay;
    document.documentElement.removeAttribute('data-stale');
    return { missing: WANT.filter((s) => !found[s]), stays: WANT.filter((s) => found[s]?.includes(false)), press, wait };
  });
  assert.deepEqual(got, { missing: [], stays: [], press: '0.6', wait: '1.5s' });
}));
