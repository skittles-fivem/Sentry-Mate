// How the pages of Data health, Import, Software, Logs, Signals, the Wall Connector and Settings stand on a phone and on
// a computer: what belongs together is on one line, edges run down the page, no table is wider than its box.
// Chromium on the dev API server (made-up data).
// Run: node --test ui/tools/look-rest.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const PAGES = path.join(UI_DIR, 'packs', 'instrument', 'web', 'pages');
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const OPTS = { skip: !playwright && 'Playwright is not installed', timeout: 300000 };
const PHONE = { viewport: { width: 390, height: 844 }, deviceScaleFactor: 3, isMobile: true, hasTouch: true };
const DESK = { viewport: { width: 1440, height: 900 } };

function devServer() {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'), '--port', '0', '--freeze-clock'],
      { cwd: path.dirname(UI_DIR), stdio: ['ignore', 'pipe', 'pipe'] });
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

// in the page: a box's edges, and the lines of text in an element (its own words, not its padding)
const HELPERS = () => {
  window.edges = (el) => { const r = el.getBoundingClientRect(); return { l: r.left, r: r.right, t: r.top, b: r.bottom, w: r.width, h: r.height }; };
  window.lines = (el) => {
    const out = [];
    const walk = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
    for (let n = walk.nextNode(); n; n = walk.nextNode()) {
      if (!n.data.trim()) continue;
      const range = document.createRange();
      range.selectNodeContents(n);
      for (const r of range.getClientRects()) {
        if (r.width < 0.5) continue;
        const on = out.find((x) => Math.min(x.b, r.bottom) - Math.max(x.t, r.top) > 0.5 * Math.min(x.b - x.t, r.height));
        if (on) { on.l = Math.min(on.l, r.left); on.r = Math.max(on.r, r.right); } else out.push({ l: r.left, r: r.right, t: r.top, b: r.bottom });
      }
    }
    return out;
  };
  // whether two boxes share a line: they overlap by more than half of the lower one
  window.beside = (a, b) => Math.min(a.b, b.b) - Math.max(a.t, b.t) > 0.5 * Math.min(a.h, b.h);
};

/** Runs steps [name, address, page id, something to wait for, check(page)] as tests of their own, at one screen size. */
async function each(t, options, steps) {
  const server = await devServer();
  const browser = await playwright.chromium.launch();
  try {
    const context = await browser.newContext({ ...options, serviceWorkers: 'block' });
    await context.addInitScript(HELPERS);
    for (const [name, url, id, wait, check] of steps) {
      await t.test(name, async () => {
        const page = await context.newPage();
        const errors = [];
        page.on('pageerror', (e) => errors.push(e.message));
        await page.goto(server.origin + url);
        await page.waitForFunction((want) => document.documentElement.dataset.ready === want, id, { timeout: 30000 });
        await page.waitForSelector(wait, { state: 'attached', timeout: 20000 });
        await page.evaluate(() => document.fonts.ready.then(() => true));
        await check(page);
        assert.deepEqual(errors, []);
        await page.close();
      });
    }
    await context.close();
  } finally {
    await browser.close();
    await server.stop();
  }
}
// (as in the page's own helpers)
const beside = (a, b) => Math.min(a.b, b.b) - Math.max(a.t, b.t) > 0.5 * Math.min(a.h, b.h);
const near = (a, b, what, by = 1) => assert.ok(Math.abs(a - b) <= by, `${what}: ${a} and ${b}`);

test('a phone', OPTS, (t) => each(t, PHONE, [
  ['Data health of a car', '/cars/c1/health?preset=all', 'health', '.hl-signals tbody td.is-num', async (page) => {
    const got = await page.evaluate(() => {
      const right = (el) => Math.max(...lines(el).map((x) => x.r));
      const signals = [...document.querySelectorAll('.hl-signals tbody tr')].filter((r) => r.getClientRects().length && r.querySelector('td.is-num')).slice(0, 5)
        .map((r) => right(r.querySelector('td.is-num')));
      const card = document.querySelector('.co-card');
      const wide = [...document.querySelectorAll('.hl-gaps tbody td[data-label="Cause"]')].map((c) => {
        const row = c.closest('tr'), s = getComputedStyle(row);
        return [c.getBoundingClientRect().width, row.clientWidth - parseFloat(s.paddingLeft) - parseFloat(s.paddingRight)];
      });
      const day = document.querySelector('.hl-days tbody tr:not(.tbl-empty, .tbl-skel)');
      const names = [...document.querySelectorAll('.hl-key .main:has(> .key-rename)')].map((m) => ({ main: edges(m), name: lines(m)[0], button: edges(m.querySelector('.key-rename')) }));
      return { head: right(document.querySelector('.hl-signals th.is-num')), signals, title: edges(card.querySelector('.co-card-title')), go: edges(card.querySelector('.co-card-go')), wide,
        day: getComputedStyle(day).gridTemplateColumns.replace(/\([^)]*\)/g, '').split(' ').length, names };
    });
    const rows = page.locator('.hl-tesla .kv');
    await rows.waitFor({ timeout: 15000 });
    assert.equal(await rows.evaluate((e) => getComputedStyle(e).marginTop), '0px', 'the Tesla API rows stand as close under their heading as the other blocks');
    assert.ok(got.signals.length, 'signals are listed');
    for (const r of got.signals) near(r, got.head, 'a value ends where its heading ends');
    assert.ok(got.go.t < got.title.b && got.go.l > got.title.l, `Open beside the card's title: ${JSON.stringify([got.title, got.go])}`);
    assert.ok(got.wide.length, 'gaps are listed');
    for (const [w, row] of got.wide) near(w, row, 'a cause takes the whole card', 1.5);
    assert.equal(got.day, 3, 'a day\'s figures stand three across');
    assert.ok(got.names.length, 'a key can be renamed');
    for (const { main, name, button } of got.names) {
      near(button.r, main.r, 'Rename at the right');
      assert.ok(button.t < name.b && name.t < button.b, `Rename beside the name: ${JSON.stringify([name, button])}`);
    }
    assert.equal(await page.locator('.head-car').count(), 1);
    assert.equal(await page.locator('.head-period').count(), 1);
  }],
  ['Server and storage', '/system', 'health', '.hl-mem > .bar', async (page) => {
    const got = await page.locator('.hl-mem').evaluateAll((l) => l.map((m) => {
      const bar = m.querySelector('.bar'), fill = edges(bar.querySelector('i'));
      return { row: edges(m.querySelector('.hl-mem-row')), bar: edges(bar), high: parseFloat(getComputedStyle(bar).height), fill, share: parseFloat(getComputedStyle(bar).getPropertyValue('--w')) };
    }));
    assert.equal(got.length, 2, 'the upload memory and the day cache');
    for (const { row, bar, high, fill, share } of got) {
      near(bar.w, row.w, 'a bar is as wide as the figures over it');
      assert.ok(bar.h > 3 && Math.abs(bar.h - high) < 1, `it is drawn: ${JSON.stringify(bar)}`);
      assert.ok(share > 0 && share < 100);
      near(fill.w, (bar.w * share) / 100, 'filled as far as the share says', 2);
    }
  }],
  ['Software', '/cars/c1/software?preset=all', 'software', '.sw-fw-val', async (page) => {
    const got = await page.evaluate(() => ({
      vals: [...document.querySelectorAll('.sw-fw-val')].filter((x) => x.getClientRects().length).map((v) => [edges(v.firstElementChild), edges(v.querySelector('.sw-fw-seen'))]),
      vers: [...document.querySelectorAll('.sw-fp-ver:has(> .sw-fp-edit)')].map((v) => [edges(v), edges(v.querySelector('.sw-fp-vname')), edges(v.querySelector('.sw-fp-edit'))]),
    }));
    assert.ok(got.vals.length && got.vers.length);
    const head = await page.locator('.sw-head .page-actions > .btn').filter({ visible: true }).evaluateAll((l) => l.map(edges));
    assert.equal(head.length, 2);
    assert.ok(beside(head[0], head[1]), `the head's two buttons share a row: ${JSON.stringify(head)}`);
    for (const [hex, seen] of got.vals) {
      near(hex.l, seen.l, 'since when starts under its fingerprint');
      assert.ok(seen.t >= hex.b - 1, 'since when is under its fingerprint in every row');
    }
    for (const [row, name, button] of got.vers) {
      near(button.r, row.r, 'the button ends the version\'s line');
      assert.ok(button.t < name.b && name.t < button.b, 'the button is on the version\'s own line');
    }
    assert.equal(await page.locator('.head-car').count(), 1);
  }],
  ['Display and units', '/settings/display', 'settings-display', '.settings-stack .device-picker', async (page) => {
    const got = await page.evaluate(() => {
      const seen = (el) => el.getClientRects().length > 0;
      const pairs = [...document.querySelectorAll('.settings-stack .seg:not(.seg--stack)')].filter((s) => seen(s) && s.querySelectorAll('.seg-btn').length === 2)
        .map((s) => ({ at: `${Math.round(edges(s).l)}-${Math.round(edges(s).w)}`, x: edges(s.querySelector('.seg-btn')).r }));
      const picker = (sel) => { const p = document.querySelector(`.settings-stack ${sel}`); return { box: edges(p), opts: [...p.querySelectorAll('.size-opt')].map((o) => edges(o)), spans: [...p.querySelectorAll('.size-opt span')].map((o) => edges(o)) }; };
      return { pairs, device: picker('.device-picker'), account: picker('.size-picker:not(.device-picker)') };
    });
    const at = new Map();
    for (const p of got.pairs) at.set(p.at, [...(at.get(p.at) || []), p.x]);
    assert.ok([...at.values()].some((xs) => xs.length > 1), `two choices one under the other: ${JSON.stringify(got.pairs)}`);
    for (const xs of at.values()) near(Math.min(...xs), Math.max(...xs), 'the line between two choices stands at one place');
    const [auto, ...sizes] = got.device.opts;
    assert.ok(auto.w > got.device.box.w * 0.9, 'Automatic takes the first row');
    assert.equal(new Set(sizes.map((o) => Math.round(o.t))).size, 1, 'this device\'s sizes fill one row');
    assert.equal(new Set(got.account.opts.map((o) => Math.round(o.t))).size, Math.ceil(got.account.opts.length / 4), 'the account\'s sizes stand four across');
    for (const s of [...got.device.spans, ...got.account.spans]) assert.ok(s.h >= 43.5, `a size is as tall as a finger: ${s.h}`);
  }],
  ['Maps and addresses', '/settings/maps', 'settings-maps', '.saving-note', async (page) => {
    const got = await page.evaluate(() => { const s = document.querySelector('.saving-note > span'); return { lines: lines(s), sign: edges(s.querySelector('.ico')) }; });
    assert.ok(got.lines.length > 1, 'the note takes more than a line');
    for (const l of got.lines) near(l.l, got.lines[0].l, 'its lines start at one edge', 1.5);
    assert.ok(got.sign.r <= got.lines[0].l + 0.5, 'the sign stands before them');
  }],
  ['Server and access', '/settings/server', 'settings-server', '.ss-fr-autorow', async (page) => {
    const got = await page.evaluate(() => {
      const row = document.querySelector('.ss-fr-autorow');
      return { jump: [...document.querySelectorAll('.ss-jump > .btn')].filter((b) => b.getClientRects().length).map(edges),
        sw: edges(row.querySelector('.switch-row')), tip: edges(row.querySelector('.tip')), row: edges(row) };
    });
    const rows = new Map();
    for (const b of got.jump) rows.set(Math.round(b.t), Math.max(rows.get(Math.round(b.t)) || 0, b.r));
    assert.ok(rows.size > 1);
    near(Math.min(...rows.values()), Math.max(...rows.values()), 'every row of buttons ends at one edge', 1.5);
    near(got.sw.t, got.row.t, 'the switch is on the first line, beside its name', 24);
    assert.ok(got.tip.t >= got.sw.b - 1, 'what it does is written under both');
  }],
  ['Integrations', '/settings/integrations', 'settings-integrations', '#si-overview .co-row', async (page) => {
    const got = await page.evaluate(() => ({
      rows: [...document.querySelectorAll('#si-overview .co-row')].map((r) => Object.fromEntries(['nameline', 'st', 'contact', 'today', 'ok', 'up'].map((k) => [k, edges(r.querySelector(`.co-${k}`))]))),
      totals: [...document.querySelectorAll('#si-overview .co-totals > .co-total')].map(edges),
      label: document.querySelector('#si-overview .co-up .co-k').textContent,
    }));
    for (const r of got.rows) {
      assert.ok(beside(r.nameline, r.st) && r.st.l > r.nameline.r - 1, `the state is beside the name: ${JSON.stringify(r)}`);
      near(r.contact.t, r.today.t, 'last contact and today on one line');
      near(r.ok.t, r.up.t, 'worked and no problem on one line');
      assert.ok(r.ok.t >= r.contact.b - 1);
    }
    assert.equal(got.totals.length, 5);
    assert.deepEqual([0, 1, 2, 3, 4].map((i) => Math.round(got.totals[i].t) === Math.round(got.totals[i < 3 ? 0 : 3].t)), [true, true, true, true, true], 'three totals, then two');
    assert.ok(got.totals[3].t > got.totals[0].t);
    near(got.totals[4].r, got.totals[2].r, 'both rows end at one edge');
    assert.match(got.label, /^Fine 24 h/);
    const names = await page.locator('#si-overview .co-row :is(.co-ok, .co-up) > .co-k').evaluateAll((l) => l.filter((e) => e.getClientRects().length).map((e) => lines(e).length));
    assert.ok(names.length && names.every((n) => n === 1), `each name on one line: ${names}`);
    // the label, the figure and the line under it read as one, on one line each, in two equal columns
    for (const width of [360, 430, 390]) {
      await page.setViewportSize({ width, height: 844 });
      await page.waitForTimeout(200);
      const ups = await page.locator('#si-overview .co-row').evaluateAll((l) => l.filter((r) => r.querySelector('.co-of').textContent).map((r) => {
        const up = r.querySelector('.co-up'), of = up.querySelector('.co-of');
        return { says: of.innerText, lines: [lines(up.querySelector('.co-k')).length, lines(of).length], past: Math.max(...lines(of).map((x) => x.r)) - edges(up).r, ok: edges(r.querySelector('.co-ok')).w, up: edges(up).w };
      }));
      assert.ok(ups.length);
      for (const u of ups) {
        assert.equal(u.says, 'of the time');
        assert.deepEqual(u.lines, [1, 1], `at ${width} px`);
        assert.ok(u.past <= 0, `at ${width} px: ${JSON.stringify(u)}`);
        near(u.ok, u.up, `equal columns at ${width} px`, 1.5);
      }
    }
  }],
  ['Wall Connector', '/reports/wall-connector', 'wall-connector-report', '.wcr-chart--temp', async (page) => {
    const got = await page.evaluate(() => {
      const head = document.querySelector('.wcr-chart-panel .panel-head'), per = head.querySelector('.wcr-per');
      return { heights: [...document.querySelectorAll('.wcr-chart')].map((c) => edges(c).h), says: [...document.querySelectorAll('.wcr-readout')].map((r) => r.textContent),
        head: edges(head), filter: edges(head.querySelector('.wcr-filter')), words: edges(per.firstElementChild), seg: edges(per.querySelector('.seg')) };
    });
    const [main, ...small] = got.heights;
    assert.equal(small.length, 2);
    for (const h of small) assert.ok(h < main * 0.75, `the small charts are lower than the main one: ${got.heights}`);
    for (const s of got.says) assert.match(s, /^Slide a finger along the chart/);
    near(got.filter.l, got.head.l, 'the choice starts at the left');
    assert.ok(beside(got.words, got.seg), 'its words and its buttons are on one line');
    const tight = await page.evaluate(() => {
      const per = document.querySelector('.wcr-per');
      per.style.width = '200px';
      return { words: edges(per.firstElementChild), seg: edges(per.querySelector('.seg')) };
    });
    near(tight.seg.l, tight.words.l, 'where both do not fit, the buttons go under the words');
    assert.ok(tight.seg.t >= tight.words.b - 1);
  }],
  ['Import', '/settings/import', 'import', '.im-drop', async (page) => {
    const got = await page.evaluate(() => {
      const whys = [...document.querySelectorAll('.im td[data-label="Why skipped"]')].filter((x) => x.getClientRects().length);
      return { words: document.querySelector('.im-drop-main').textContent, sign: edges(document.querySelector('.im-drop-ic')), main: edges(document.querySelector('.im-drop-main')), sub: edges(document.querySelector('.im-drop-sub')),
        whys: whys.map((c) => [edges(c).w, edges(c.closest('tr')).w]), note: lines(document.querySelector('.im-overlap .tbl-note'))[0].l, facts: edges(document.querySelector('.im-overlap .im-facts')).l };
    });
    assert.equal(got.words, 'Choose the file or files', 'nothing is dropped on a phone');
    near(got.sub.l, got.sign.l, 'what it takes is written across');
    assert.ok(got.sub.t >= got.sign.b && got.main.t < got.sign.b, 'under the sign and its words');
    assert.ok(got.whys.length);
    for (const [w, row] of got.whys) assert.ok(w > row * 0.8, `why rows were skipped takes the whole card: ${w} of ${row}`);
    near(got.note, got.facts, 'the table\'s text starts where the panel\'s does', 1.5);
  }],
  ['Signals', '/cars/c1/signals-chart', 'signals-chart', '.sig-row', async (page) => {
    const got = await page.evaluate(() => [edges(document.querySelector('.sig-list')).l, edges(document.querySelector('.sig-row-text')).l]);
    near(got[0], got[1], 'a signal starts at the panel\'s edge');
    for (const width of [360, 390]) {
      await page.setViewportSize({ width, height: 844 });
      const tops = await page.locator('.scrub-chip').evaluateAll((l) => l.map((e) => Math.round(e.getBoundingClientRect().top)));
      assert.ok(tops.length === 4 && tops[0] === tops[1] && tops[2] === tops[3] && tops[2] > tops[0], `the usual four stand two and two at ${width}: ${tops}`);
    }
  }],
]));

test('a computer', OPTS, (t) => each(t, DESK, [
  ['Software', '/cars/c1/software?preset=all', 'software', '.sw-page th', async (page) => {
    const heads = await page.locator('.sw-page th').allTextContents();
    assert.ok(heads.some((x) => x.trim() === 'Changed since'), heads.join(' | '));
    const typed = await page.locator('.sw-page .sw-table tbody tr', { hasText: '2026.2.6' }).first().innerText();
    assert.match(typed, /Named by an admin/, 'who named it, as for the updates named by a source');
  }],
  ['Server and access', '/settings/server', 'settings-server', '.ss-duo .tbl-box tbody tr', async (page) => {
    const got = await page.$$eval('.ss-duo .tbl-box', (bs) => bs.map((b) => [b.clientHeight, b.querySelector('table').offsetHeight]));
    assert.ok(got.length);
    for (const [box, table] of got) assert.ok(box <= table + 2, `a list's box is no higher than its rows: ${box} and ${table}`);
  }],
  ['Integrations', '/settings/integrations', 'settings-integrations', '#si-overview .co-row', async (page) => {
    const texts = await page.locator('#si-overview .co-row .co-up').allInnerTexts();
    for (const x of texts) assert.doesNotMatch(x, /of the time|without a problem/, 'the heading says it, not every row');
  }],
  ['Wall Connector', '/reports/wall-connector', 'wall-connector-report', '.wcr-carpick > .tag', async (page) => {
    const got = await page.$$eval('.wcr-carpick:has(> .tag)', (cs) => cs.map((c) => beside(edges(c.querySelector('.wcr-assign')), edges(c.querySelector('.tag')))));
    assert.ok(got.length && got.every(Boolean), 'how the car was told stands beside the picker');
    assert.match(await page.locator('.wcr-readout').first().textContent(), /^Point at a bar/);
  }],
  ['Import', '/settings/import', 'import', '.im-top tbody td.im-date', async (page) => {
    const got = await page.evaluate(() => {
      const box = document.querySelector('.im-top .tbl-scroll');
      return { wide: box.scrollWidth - box.clientWidth, dates: [...document.querySelectorAll('.im-top td.im-date')].map((d) => lines(d).length),
        note: lines(document.querySelector('.im-overlap .tbl-note'))[0].l, facts: edges(document.querySelector('.im-overlap .im-facts')).l };
    });
    assert.ok(got.wide <= 1, `the list of imports is ${got.wide} px wider than its box`);
    assert.ok(got.dates.every((n) => n === 1), 'a date stays on one line');
    near(got.note, got.facts, 'the table\'s text starts where the panel\'s does', 1.5);
    assert.match(await page.locator('.im-drop-main').textContent(), /drop them here/);
    const zone = /times in (.+)/.exec(await page.locator('main').innerText())?.[1];
    assert.ok(zone && !zone.includes('_'), `the zone as the other pages write it: ${zone}`);
  }],
  ['Logs', '/cars/c1/logs', 'logs', '.lg-log--can .lg-row', async (page) => {
    const got = await page.evaluate(() => ({
      lefts: ['app', 'can', 'usb', 'audit'].map((k) => [...document.querySelectorAll(`.lg-log--${k} .lg-row`)].filter((r) => r.getClientRects().length).map((r) => edges(r.querySelector('.lg-text')).l - edges(r).l)),
      marks: ['app', 'can', 'usb', 'audit'].map((k) => document.querySelectorAll(`.lg-log--${k} .lg-mark`).length),
      times: ['app', 'can', 'usb', 'audit'].map((k) => edges(document.querySelector(`.lg-log--${k} .lg-time`)).w),
      name: document.querySelector('.lg-log--can .lg-main').innerHTML,
    }));
    for (const [i, l] of got.lefts.entries()) {
      assert.ok(l.length);
      near(Math.min(...l), Math.max(...l), 'in a card what happened starts at one edge, with a mark before it or without');
      if (!got.marks[i]) assert.ok(l[0] <= got.times[i] + 13, `no empty column where no line has a mark: ${l[0]} after ${got.times[i]}`);
    }
    assert.match(got.name, /_<wbr>/);
    assert.match(got.name, /[^>]<wbr>\.\w+/, 'a file\'s ending may go to the next line whole');
  }],
]));

test('a small window', OPTS, (t) => each(t, { viewport: { width: 1000, height: 800 } }, [
  ['Logs', '/cars/c1/logs', 'logs', '.lg-log--can .lg-row', async (page) => {
    const got = await page.evaluate(() => {
      const cards = [...document.querySelectorAll('.lg > .lg-log')].map((c) => edges(c).l), rem = parseFloat(getComputedStyle(document.documentElement).fontSize);
      return { cards, time: parseFloat(getComputedStyle(document.querySelector('.lg-log--can .lg-row')).gridTemplateColumns) / rem };
    });
    assert.equal(new Set(got.cards).size, 1, 'one card across');
    near(got.time, 8.5, 'a wide card has room for the whole time (rem)', 0.1);
  }],
]));

test('a wide screen', OPTS, (t) => each(t, { viewport: { width: 2560, height: 1440 } }, [
  ['Wall Connector', '/reports/wall-connector', 'wall-connector-report', '.wcr-carpick > .wcr-assign', async (page) => {
    const got = await page.evaluate(() => {
      const sel = document.querySelector('.wcr-carpick > .wcr-assign'), whole = sel.cloneNode(true);
      Object.assign(whole.style, { position: 'absolute', minWidth: '0', maxWidth: 'none', width: 'max-content' });
      sel.parentElement.append(whole);
      return [edges(sel).w, edges(whole).w];
    });
    assert.ok(got[0] >= got[1] - 1, `a picker shows its longest choice whole: ${got}`);
  }],
]));

test('the sign-in pages leave room for the browser\'s own bars', () => {
  for (const f of ['sign-in.css', 'two-step-setup.css']) {
    const css = fs.readFileSync(path.join(PAGES, f), 'utf8');
    assert.match(css, /min-height: calc\(100svh -/, f);
    assert.doesNotMatch(css, /dvh/, f);
  }
});
