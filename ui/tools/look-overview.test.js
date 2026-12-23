// How the Overview, All cars and Thermal keep their shape, on a computer (1440x900) and a phone (390x844), in Chromium
// on the dev server with made-up values: a value that comes, goes or grows never moves what is beside or under it, a
// figure stands at one edge, and nothing lies over another.
// Run: node --test ui/tools/look-overview.test.js. Skipped when Playwright is not installed.
'use strict';

const { test, before, after } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');
const { atServerTime, serverTime } = require('./page-clock');

const UI_DIR = path.dirname(__dirname);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const OPTS = { skip: !playwright && 'Playwright is not installed', timeout: 180000 };
const HOUR = 3600e3, MIN = 60e3;
const NOW = '/api/v1/cars/c1/now', CHARGES = '/api/v1/cars/c1/charges';

function devServer() {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'),
      '--port', '0', '--freeze-clock'], { cwd: path.dirname(UI_DIR), stdio: ['ignore', 'pipe', 'pipe'] });
    let out = '', err = '';
    const timer = setTimeout(() => { child.kill('SIGKILL'); reject(new Error(`no dev server in 60 s: ${err}`)); }, 60000);
    child.stderr.on('data', (d) => { err = (err + d).slice(-5000); });
    child.stdout.on('data', (d) => {
      out += d;
      const m = /listening on (http:\/\/\S+?)\/?\s/.exec(out);
      if (m) { clearTimeout(timer); resolve({ origin: m[1], stop: () => new Promise((r) => { child.once('exit', r); child.kill('SIGTERM'); }) }); }
    });
    child.once('exit', (code) => { clearTimeout(timer); reject(new Error(`the dev server stopped (${code}): ${err}`)); });
  });
}

let browser = null, server = null, now = 0;
before(async () => {
  if (!playwright) return;
  browser = await playwright.chromium.launch();
  server = await devServer();
  now = await serverTime(server.origin);
});
after(async () => {
  await browser?.close();
  await server?.stop();
});

// Before the page's own scripts: a stream that opens and sends only what window.__send is given.
function fakeStream() {
  const open = new Set();
  window.EventSource = class extends EventTarget {
    constructor(url) {
      super();
      this.url = String(url);
      this.readyState = 0;
      setTimeout(() => {
        if (this.readyState === 2) return;
        this.readyState = 1;
        open.add(this);
        this.dispatchEvent(new Event('open'));
        this.dispatchEvent(new MessageEvent('nows', { data: '{}' }));
      }, 0);
    }
    close() { this.readyState = 2; open.delete(this); }
  };
  window.__send = (type, data) => { for (const es of open) es.dispatchEvent(new MessageEvent(type, { data: JSON.stringify(data) })); };
}

const COMPUTER = { viewport: { width: 1440, height: 900 } };
const PHONE = { viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true };
const SIZES = [['computer', COMPUTER], ['phone', PHONE]];

/** A page of its own of one size, closed after `f`; no script of it may fail. */
async function withPage(size, f) {
  const context = await browser.newContext({ ...size, locale: 'en-US', timezoneId: 'America/Los_Angeles', serviceWorkers: 'block' });
  try {
    await atServerTime(context, server.origin);
    await context.addInitScript(fakeStream);
    const page = await context.newPage(), errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    const open = async (address, id) => {
      await page.goto(`${server.origin}${address}`);
      await page.waitForFunction((x) => document.documentElement.dataset.ready === x, id, { timeout: 30000 });
    };
    /** Answers a path of the API with `make(what the dev server says, the address asked)`. */
    const answer = (pathname, make) => page.route((u) => u.pathname === pathname, async (route) => {
      if (route.request().method() !== 'GET') { await route.fallback(); return; }
      const { 'if-none-match': _, ...headers } = route.request().headers(); // (the whole answer, never "not changed")
      const res = await route.fetch({ headers }).catch(() => null);
      if (!res) return;
      await route.fulfill({ response: res, json: await make(await res.json(), new URL(route.request().url())) }).catch(() => {});
    });
    /** The car sends these values; resolves once `selector` reads as `words` says. */
    const says = async (values, selector, words, car = 'c1') => {
      await page.evaluate(([c, v]) => window.__send('now', { car: c, now: v }), [car, values]);
      await page.waitForFunction(([s, re]) => new RegExp(re).test((document.querySelector(s)?.textContent || '').replace(/\s+/g, ' ')), [selector, words.source], { timeout: 15000 });
    };
    await f({ page, open, answer, says });
    assert.deepEqual(errors, []);
  } finally { for (const p of context.pages()) await p.unrouteAll({ behavior: 'ignoreErrors' }); await context.close(); }
}

const pair = (value, { age = 0, stale = false, kind = 'smo', label = 'SMO' } = {}) => ({ value, at_ms: now - age, sources: [{ kind, label }], ...(stale ? { stale: true } : {}) });
const all = (values) => values.map((v) => pair(v));
const height = (page, selector) => page.locator(selector).first().evaluate((e) => Math.round(e.getBoundingClientRect().height * 10) / 10);
const same = (list, words) => assert.equal(new Set(list).size, 1, `${words}: ${list.join(', ')}`);

/** c1 on a drive, with every figure of the cards that move. */
const driving = (over = {}) => (d) => ({ ...d, state: 'driving', stale: false, driving: true, live: null, at_ms: now,
  drive: { ...d.drive, start_ms: now - 20 * MIN, distance_km: 13, energy_kwh: 2.3 },
  location: { ...d.location, lat: pair(37.5), lon: pair(-122.2), accuracy_m: pair(4), place: null },
  speed_kph: pair(108), set_speed_kph: pair(105), speed_limit_kph: pair(100), power_kw: pair(-4.4),
  front_motor_c: pair(48), front_magnet_c: pair(41), front_inverter_c: pair(34), front_motor_kw: pair(-1.5),
  rear_motor_c: pair(60), rear_magnet_c: pair(52), rear_inverter_c: pair(36), rear_motor_kw: pair(31),
  tyres_kpa: all([290, 290, 290, 290]), tyres_c: all([22, 23, 24, 25]), tyres_battery_v: all([2.98, 2.96, 3.01, 2.93]), tyres_slots_mapped: true,
  pack_v: pair(397.4), pack_a: pair(-12.3), lv_v: pair(15.7), lv_battery_a: pair(3.4), lv_dcdc_a: pair(13.4),
  off_can: { ...d.off_can, route: { destination: pair('Work'), km: pair(19.7), minutes: pair(20), traffic_min: null } }, ...over });

for (const [name, size] of SIZES) {
  test(`${name}: the place card keeps its height as the accuracy comes and goes and the route gets old`, OPTS, () => withPage(size, async ({ page, open, answer, says }) => {
    await answer(NOW, driving());
    await open('/cars/c1', 'car');
    const rows = '.place-card-rows', heights = [];
    const look = async () => heights.push(`${await height(page, '.place-card')}/${await height(page, '.panel.map-panel')}`);
    await page.waitForFunction(() => /within 4 m/.test(document.querySelector('.place-card-rows').textContent.replace(/\s+/g, ' ')));
    await look();
    const names = await page.locator(`${rows} dt`).allTextContents();
    assert.ok(!names.includes('Accuracy') && names.includes('Going to') && names.includes('Arrives'), names.join());
    await says({ location: { accuracy_m: null } }, rows, /Position(?!.*within)/);
    await look();
    const old = { age: 12 * MIN, stale: true };
    await says({ off_can: { route: { destination: pair('Work', old), km: pair(19.7, old), minutes: pair(20, old) } } }, rows, /Going to ?Work · 12 min ago/);
    assert.deepEqual(await page.locator(`${rows} dt`).allTextContents(), names, 'the route stays, with its age');
    await look();
    same(heights, 'the card and the map panel');
    // the car sends no route any more: gone
    await says({ off_can: { route: { destination: null, km: null, minutes: null } } }, rows, /^(?!.*Going to)/);
  }));

  test(`${name}: the speed's and the motors' rows keep their height, their figures one edge`, OPTS, () => withPage(size, async ({ page, open, answer, says }) => {
    await answer(NOW, driving());
    await open('/cars/c1', 'car');
    const look = () => page.evaluate(() => [...document.querySelectorAll('.now-row .kv-row')].filter((r) => /^(Speed|Front motor|Rear motor)$/.test(r.querySelector('dt').textContent.trim())).map((r) => {
      const b = r.getBoundingClientRect(), f = r.querySelector('.kv-first').getBoundingClientRect(), m = r.querySelector('.kv-more').getBoundingClientRect(), n = r.querySelector('dt').getBoundingClientRect();
      return { height: Math.round(b.height * 10) / 10, gap: Math.round(b.right - f.right), beside: f.top < n.bottom && f.left >= n.right, under: m.top >= f.bottom - 1 };
    }));
    const seen = [await look()], card = '.kv-row:has(.kv-more--speed)';
    assert.equal(seen[0].length, 3);
    for (const r of seen[0]) assert.ok(Math.abs(r.gap) <= 1 && r.beside && r.under, JSON.stringify(r));
    await says({ set_speed_kph: null }, card, /km\/h · limit 100 km\/h$/);
    seen.push(await look());
    await says({ speed_limit_kph: null, front_motor_kw: pair(-188) }, card, /^Speed ?108 km\/h$/);
    seen.push(await look());
    same(seen.map((s) => s.map((r) => r.height).join('+')), 'the rows');
    // which way the power goes stands before its figure
    const power = await page.locator('.now-row .kv-row').filter({ has: page.locator('dt', { hasText: /^Power$/ }) }).locator('dd').textContent();
    assert.match(power, /^regen 4\.4\s?kW$/);
  }));

  test(`${name}: the pack's three figures keep one height whatever the 12 V battery does, or how old one is`, OPTS, () => withPage(size, async ({ page, open, answer, says }) => {
    await answer(NOW, driving());
    await open('/cars/c1', 'car');
    const box = '.gauge-stats--pack', heights = [];
    for (const [a, dc, word] of [[3.4, 13.4, 'charging'], [-3.4, 0, 'discharging'], [0.1, 0, 'resting'], [0.07, 13.4, 'kept charged']]) {
      await says({ lv_battery_a: pair(a), lv_dcdc_a: pair(dc) }, box, new RegExp(`12 V battery ?15\\.7 V ?${word}$`));
      heights.push(await height(page, box));
    }
    await says({ pack_a: pair(0) }, box, /0\.0 A ?no current/);
    heights.push(await height(page, box));
    same(heights, 'charging, discharging, resting, kept charged, no current');
    // no empty line under the words: the last one ends at the foot of the box
    const under = await page.locator(box).evaluate((e) => {
      const bottoms = [...e.querySelectorAll('.explain')].map((x) => { const r = document.createRange(); r.selectNodeContents(x); return r.getBoundingClientRect().bottom; });
      return e.getBoundingClientRect().bottom - Math.max(...bottoms);
    });
    assert.ok(under <= 6, `${under} px of nothing under the words`);
    await says({ pack_v: pair(397.4, { age: 2 * HOUR }) }, box, /397\.4 V ?high-voltage battery · 2 h ago/);
    const at = await page.locator(`${box} .metric`).evaluateAll((l) => l.map((e) => Math.round(e.getBoundingClientRect().width)));
    assert.ok(Math.max(...at) - Math.min(...at) <= 1, `three like columns: ${at.join(', ')}`);
  }));

  test(`${name}: the charge limit's number is clear of the ring`, OPTS, () => withPage(size, async ({ page, open, answer, says }) => {
    await answer(NOW, driving());
    await open('/cars/c1', 'car');
    for (const limit of [50, 80, 100]) {
      await says({ charge: { limit_pct: pair(limit) } }, '.gauge-limit-label', new RegExp(`^${limit} ?%$`));
      const clear = await page.evaluate(() => {
        const g = document.querySelector('.gauge').getBoundingClientRect(), l = document.querySelector('.gauge-limit-label').getBoundingClientRect();
        const x = g.left + g.width / 2, y = g.top + g.height / 2;
        const dx = Math.max(l.left - x, 0, x - l.right), dy = Math.max(l.top - y, 0, y - l.bottom);
        return Math.hypot(dx, dy) - (125 / 300) * g.width; // (the ring: 118 of 300 to the middle of its line, 14 wide)
      });
      assert.ok(clear >= 3, `${limit} %: ${clear.toFixed(1)} px`);
    }
  }));

  test(`${name}: the live inputs box keeps its height as the status gets longer`, OPTS, () => withPage(size, async ({ page, open, answer }) => {
    const inputs = [{ kind: 'smo', label: 'SMO', last_ms: now - 4 * MIN, received_ms: now - 3 * MIN }, { kind: 'tesla_api', label: 'Tesla API', last_ms: now - 5 * MIN, received_ms: now - 5 * MIN }];
    await answer(NOW, driving({ at_ms: now - 4 * MIN, inputs }));
    await open('/cars/c1', 'car');
    await page.waitForSelector('.now-link:not(.now-link-wait)');
    const got = await page.evaluate(() => {
      const box = document.querySelector('.now-inputs'), pill = box.querySelector('.now-live .pill > span:last-child'), out = [];
      for (const t of ['Live', 'Not live · newest value from SMO, 1 min ago', 'Not live · newest value from Tesla API, 59 min ago']) {
        pill.textContent = t;
        out.push(Math.round(box.getBoundingClientRect().height * 10) / 10);
      }
      return { out, over: document.documentElement.scrollWidth - innerWidth };
    });
    same(got.out, 'the box');
    assert.ok(got.over <= 0);
    if (name === 'phone') {
      assert.ok(got.out[0] < 180, `${got.out[0]} px high`);
      // the word on the app has the whole width, also while it is waited for; the link to the order is on the label's line
      const beside = await page.evaluate(() => {
        const box = document.querySelector('.now-inputs'), word = box.querySelector(':scope > .now-link'), order = box.querySelector('.now-inputs-order').getBoundingClientRect(), label = box.querySelector('.src-inputs-label').getBoundingClientRect();
        const at = () => { const a = word.getBoundingClientRect(); return [Math.round(a.left), Math.round(a.width)]; };
        const s = getComputedStyle(box), right = box.getBoundingClientRect().right - parseFloat(s.paddingRight) - parseFloat(s.borderRightWidth);
        const shown = at(), level = (order.top + order.bottom - label.top - label.bottom) / 2, edge = right - order.right;
        const room = box.clientWidth - parseFloat(s.paddingLeft) - parseFloat(s.paddingRight);
        word.className = 'faint now-link-wait';
        return { shown, waits: at(), level, edge, room };
      });
      assert.ok(beside.shown[1] >= beside.room - 1 && Math.abs(beside.level) <= 2 && Math.abs(beside.edge) <= 1, JSON.stringify(beside));
      assert.deepEqual(beside.waits, beside.shown);
    }
  }));

  test(`${name}: a tyre sensor that went quiet is dimmed and named under the card`, OPTS, () => withPage(size, async ({ page, open, answer }) => {
    await answer(NOW, driving({ tyres_battery_v: [pair(2.98, { age: 9 * HOUR }), ...all([2.96, 3.01, 2.93])], tyres_kpa: [pair(290, { age: 9 * HOUR }), ...all([290, 290, 290])] }));
    await open('/cars/c1', 'car');
    assert.match((await page.locator('.tire-batt-note').textContent()).replace(/\s+/g, ' '), /about 3 V when good\. Front left read 9 h ago\.$/);
    assert.deepEqual(await page.locator('.tire-batt').evaluateAll((l) => l.map((e) => e.classList.contains('is-old'))), [true, false, false, false]);
    assert.equal(await page.locator('.tire-batt .aged-note').count(), 0);
    // the pressure's own age: on the line under it
    const age = await page.locator('.tire-val .aged-note').first().evaluate((e) => { const v = e.parentElement.querySelector('.q-v') || e.parentElement; const r = document.createRange(); r.selectNodeContents(v); return e.getBoundingClientRect().top - r.getClientRects()[0].bottom; });
    assert.ok(age >= -6, `the age is under the figure: ${age}`);
  }));
}

test('a computer: the cards beside each other are filled, Tyres over Why between the two tall ones', OPTS, async () => {
  const look = (page) => page.evaluate(() => {
    const box = (e) => e.getBoundingClientRect();
    const cards = [...document.querySelectorAll('.now-row--live > .panel, .now-row--3 > .panel')].map((p) => {
      const r = box(p), low = Math.max(...[...p.children].map((c) => box(c).bottom));
      return { title: p.querySelector('.panel-title').textContent.trim(), empty: (r.bottom - low) / r.height };
    });
    const [temps, tyres, status, why] = [...document.querySelectorAll('.now-row--live > .panel')].map((e) => { const r = box(e); return { left: Math.round(r.left), right: Math.round(r.right), top: Math.round(r.top), bottom: Math.round(r.bottom) }; });
    return { cards, temps, tyres, status, why };
  });
  await withPage(COMPUTER, async ({ page, open }) => {
    await open('/cars/c1', 'car');
    const r = await look(page);
    assert.ok(r.tyres.left === r.why.left && r.why.top >= r.tyres.bottom && r.temps.right <= r.tyres.left && r.tyres.right <= r.status.left, JSON.stringify(r));
    assert.ok(r.temps.bottom === r.status.bottom && r.why.bottom === r.temps.bottom, JSON.stringify(r));
    for (const c of r.cards) assert.ok(c.empty <= 0.4, `${c.title}: ${Math.round(c.empty * 100)} % empty`);
  });
  await withPage(COMPUTER, async ({ page, open }) => {
    await open('/cars/c2', 'car');
    for (const c of (await look(page)).cards) assert.ok(c.empty <= 0.4, `${c.title}: ${Math.round(c.empty * 100)} % empty`);
  });
});

test('charging: a figure once shown keeps its cell with why it is not known, one never sent is only named', OPTS, () => withPage(COMPUTER, async ({ page, open, answer, says }) => {
  let volts = true;
  await answer('/api/v1/cars/c2/now', (d) => (volts ? d : { ...d, charge: { ...d.charge, volts_v: null } }));
  await open('/cars/c2', 'car');
  const names = () => page.locator('.is-charging .charge-grid:not(.wc-live-grid) .metric-label').allTextContents();
  const was = await names();
  assert.ok(was.includes('Volts'), was.join());
  volts = false;
  await says({ charge: { volts_v: null } }, '.is-charging .charge-grid:not(.wc-live-grid)', /Volts ?— ?No reading/, 'c2');
  assert.deepEqual(await names(), was, 'no figure moves up');
  // a page opened without it never showed it: no cell, only its name
  await open('/cars/c2', 'car');
  assert.ok(!(await names()).includes('Volts'));
  assert.match(await page.locator('.charge-absent').textContent(), /volts/);
}));

test('not charging: the last charge has its place before it is known, and none is kept for a car without one', OPTS, () => withPage(COMPUTER, async ({ page, open, answer }) => {
  let settle;
  const held = new Promise((r) => { settle = r; });
  await answer(NOW, (d) => ({ ...driving()(d), charge: { ...d.charge, status: null, plugged: pair(false) }, wall_connector: null }));
  await answer(CHARGES, async (d, url) => { if (url.searchParams.get('limit') === '1') await held; return { ...d, items: [], next: null }; });
  const opened = open('/cars/c1', 'car');
  const place = page.locator('.last-charge-wait');
  await place.waitFor({ state: 'attached', timeout: 30000 });
  assert.deepEqual(await place.evaluate((e) => [getComputedStyle(e).visibility, e.getAttribute('aria-hidden'), e.getBoundingClientRect().height > 10]), ['hidden', 'true', true]);
  settle();
  await opened;
  await place.waitFor({ state: 'detached', timeout: 15000 });
  assert.equal(await page.locator('.last-charge').count(), 0);
}));

test('a phone: one input for all of Locks, windows and software is named once, a stale value says all of it', OPTS, () => withPage(PHONE, async ({ page, open, answer }) => {
  const api = { kind: 'tesla_api', label: 'Tesla API' };
  await answer(NOW, driving({ off_can: { locked: pair(true, { ...api, age: 2 * HOUR, stale: true }), windows_open: pair(false, api), scheduled_departure_ms: pair(now + 9 * HOUR, api) } }));
  await open('/cars/c1', 'car');
  const rows = await page.locator('#locks .off-src').evaluateAll((l) => l.map((e) => ({ stale: e.classList.contains('is-stale'), mark: e.querySelector('.src-m').getBoundingClientRect().width > 0, wide: e.querySelector('.off-src-word').getBoundingClientRect().width > 2, text: e.querySelector('.off-src-word').textContent })));
  assert.equal(rows.length, 3);
  for (const r of rows) assert.ok(r.text && r.mark && r.wide === r.stale, JSON.stringify(rows));
  // a long value wraps beside its mark: every mark at one edge, on the first line
  const marks = await page.locator('#locks .off-pair').evaluateAll((l) => l.filter((e) => !e.querySelector('.off-stale')).map((e) => {
    const dd = e.querySelector('dd'), value = dd.firstElementChild, mark = e.querySelector('.src-m').getBoundingClientRect(), one = value.getBoundingClientRect();
    value.textContent = '2026.38.4 waiting for its turn, with 64% of it downloaded so far';
    const long = value.getBoundingClientRect(), after = e.querySelector('.src-m').getBoundingClientRect();
    return { right: Math.round(mark.right), stays: Math.abs(after.right - mark.right) < 1 && after.top < long.top + one.height && after.bottom > long.top, wraps: long.height > one.height };
  }));
  assert.ok(marks.length === 2 && marks.every((m) => m.stays && m.wraps && m.right === marks[0].right), JSON.stringify(marks));
  // the info button last, beside both lines of its row
  const info = await page.locator('.vi-row').first().evaluate((r) => {
    const box = (s) => r.querySelector(s).getBoundingClientRect(), acts = r.querySelector('.vi-acts');
    return { last: acts.lastElementChild.classList.contains('vi-info'), beside: box('.vi-acts').top < box('.vi-value').top && box('.vi-acts').left >= box('.vi-label').right };
  });
  assert.deepEqual(info, { last: true, beside: true });
}));

test('All cars: on a phone the pin stands beside the name; on a computer every arrow of Need a look at one edge', OPTS, async () => {
  const items = [{ car: 'c1', name: 'Made-up one', code: 'tyre_low', since_ms: now - HOUR, detail: { tyre: 'rr', pressure_kpa: 241, recommended_kpa: 290, source: 'can' } },
    { car: 'c2', name: 'Made-up two', code: 'upload_silence', since_ms: now - 50 * HOUR, detail: { last_upload_ms: now - 50 * HOUR } }];
  for (const [name, size] of SIZES) {
    await withPage(size, async ({ page, open, answer }) => {
      await answer('/api/v1/fleet/attention', () => ({ items, next: null }));
      await open('/', 'fleet');
      await page.waitForFunction(() => document.querySelectorAll('.attn-row').length >= 2 && document.querySelector('.fleet-table .pin-btn'));
      const r = await page.evaluate(() => {
        const box = (e) => e.getBoundingClientRect();
        return {
          pins: [...document.querySelectorAll('.fleet-table tbody tr:has(.pin-btn)')].filter((tr) => tr.getClientRects().length).map((tr) => {
            const n = box(tr.querySelector('.car-name')), p = box(tr.querySelector('.pin-cell'));
            return { beside: p.left >= n.right && p.top < n.bottom && p.bottom > n.top, label: getComputedStyle(tr.querySelector('.col-pin'), '::before').content };
          }),
          arrows: [...document.querySelectorAll('.attn-row > .panel-link .ico')].map((e) => Math.round(box(e).right)),
          text: [...document.querySelectorAll('.attn-row')].map((e) => box(e.querySelector('.attn-text')).top - box(e.querySelector('.attn-car')).bottom),
          broken: [...document.querySelectorAll('.cell-since > span > span')].filter((e) => e.getClientRects().length > 1).map((e) => e.textContent),
          ends: ['.sold-toggle', '.toolbar .select'].map((s) => document.querySelector(s)).filter((e) => e?.getClientRects().length).map((e) => box(e).right),
          over: document.documentElement.scrollWidth - innerWidth,
        };
      });
      if (name === 'phone' && r.ends.length === 2) assert.ok(Math.abs(r.ends[0] - r.ends[1]) <= 1, `the button ends where the lists do: ${r.ends}`);
      assert.ok(r.pins.length >= 3 && r.over <= 0, JSON.stringify(r));
      assert.deepEqual(r.broken, [], 'a day or a time in two parts');
      if (name === 'phone') {
        for (const p of r.pins) assert.ok(p.beside && p.label === 'none', JSON.stringify(r.pins));
        for (const gap of r.text) assert.ok(gap <= 0, `the text close under the name's 44 px: ${r.text.join(', ')}`);
      } else same(r.arrows, 'the arrows');
    });
  }
});

test('All cars in your own order, on a narrow phone: the moves of a pinned car leave its name room', OPTS, () => withPage({ ...PHONE, viewport: { width: 320, height: 700 } }, async ({ page, open }) => {
  await open('/?sort=custom', 'fleet');
  const moves = page.locator('.fleet-table tr:has(.pin-cell > .btn + .btn)');
  if (!await moves.count()) await page.locator('.fleet-table .pin-btn[aria-pressed="false"]').first().click();
  await moves.first().waitFor({ timeout: 15000 });
  const r = await moves.first().evaluate((tr) => {
    const box = (s) => tr.querySelector(s).getBoundingClientRect(), pin = box('.pin-cell');
    return { room: pin.left - box('td').left, clear: ['.car-name', '.car-meta'].every((s) => box(s).right <= pin.left + 1), over: document.documentElement.scrollWidth - innerWidth };
  });
  assert.ok(r.room >= 120 && r.clear && r.over <= 0, JSON.stringify(r));
}));

test('a phone: where the history came from runs on under its label, as wide as the box', OPTS, () => withPage(PHONE, async ({ page, open }) => {
  await open('/cars/c1', 'car');
  await page.locator('.now-inputs-hist .src-text').waitFor({ timeout: 15000 });
  for (const width of [360, 390]) {
    await page.setViewportSize({ width, height: 844 });
    const got = await page.evaluate(() => {
      const box = document.querySelector('.now-inputs-hist'), text = box.querySelector('.src-text');
      text.textContent = 'Data from SMO, the Tesla API, TeslaFi, TeslaMate and an import of older drives and charges';
      const r = document.createRange(); r.selectNodeContents(text);
      const lines = [...r.getClientRects()], b = box.getBoundingClientRect(), label = box.firstElementChild.getBoundingClientRect();
      return { lines: lines.length, second: lines[1]?.left - b.left, first: Math.abs((lines[0].top + lines[0].bottom - label.top - label.bottom) / 2), over: Math.max(...lines.map((l) => l.right)) - b.right };
    });
    assert.ok(got.lines >= 2 && Math.abs(got.second) <= 1 && got.first <= 2 && got.over <= 1, `${width}: ${JSON.stringify(got)}`);
  }
}));

test('a phone: the status is as high in every state, its age whole', OPTS, () => withPage(PHONE, async ({ page, open, answer }) => {
  const smo = (ago, came) => ({ kind: 'smo', label: 'SMO', last_ms: now - ago, received_ms: now - came }), old = [smo(30 * MIN, 29 * MIN), { kind: 'tesla_api', label: 'Tesla API', last_ms: now - 59 * MIN, received_ms: now - 59 * MIN }];
  const stream = (state, age) => ({ state, arrived_ms: now - age, every_ms: 250 });
  let over = null;
  await answer(NOW, (d) => driving(over)(d));
  const high = [];
  for (const [state, values] of [
    ['live', { inputs: old, live: stream('live', 0) }], ['stopped', { inputs: old, live: stream('stopped', 59 * MIN) }],
    ['near', { inputs: [smo(20000, 5000)] }], ['not', { at_ms: now - 59 * MIN, inputs: [old[1]] }],
    ['asleep', { state: 'asleep', driving: false, at_ms: now - 59 * MIN, inputs: [old[1]] }], ['offline', { stale: true, at_ms: now - 59 * MIN, inputs: [old[1]] }]]) {
    over = values;
    await open('/cars/c1', 'car');
    await page.locator(`.now-live[data-state="${state}"]`).waitFor({ timeout: 15000 });
    for (const width of [360, 375, 390]) {
      await page.setViewportSize({ width, height: 844 });
      const r = await page.evaluate(() => {
        const box = document.querySelector('.now-live'), pill = box.querySelector('.pill'), b = box.getBoundingClientRect(), p = pill.getBoundingClientRect(), age = pill.querySelector('.now-live-age:not(.steady-size)')?.getBoundingClientRect();
        return { box: Math.round(b.height * 10) / 10, fills: b.height - p.height <= 1, age: !age || (age.right <= p.right && age.bottom <= p.bottom) };
      });
      assert.ok(r.fills && r.age, `${state} at ${width}: ${JSON.stringify(r)}`);
      high.push(r.box);
    }
  }
  same(high, 'the status');
}));

for (const [name, size] of SIZES) {
  test(`${name}: why a figure is missing stands level with the words beside it`, OPTS, () => withPage(size, async ({ page, open, answer }) => {
    await answer(NOW, (d) => ({ ...driving()(d), charge: { ...d.charge, limit_pct: null, plugged: pair(false) } }));
    await open('/cars/c1', 'car');
    const off = await page.locator('.gauge-panel .metric:has(.q-why)').evaluateAll((l) => l.flatMap((m) => {
      const top = (e) => e.getBoundingClientRect().top, why = m.querySelector('.q-why');
      return [...m.parentElement.children].filter((x) => x !== m && x.querySelector(':scope > .explain') && Math.abs(top(x) - top(m)) < 1).map((x) => top(x.querySelector('.explain')) - top(why));
    }));
    assert.ok(off.length, 'a missing figure has one with words beside it');
    for (const d of off) assert.ok(Math.abs(d) <= 1, off.join());
  }));
}

test('Thermal on a phone: the status is one line in every state, and the drawing stays put', OPTS, () => withPage(PHONE, async ({ page, open }) => {
  await open('/cars/c1/thermal', 'thermal');
  for (const width of [320, 390]) {
    await page.setViewportSize({ width, height: 844 });
    await page.waitForTimeout(300);
    const got = await page.evaluate(() => {
      const status = document.querySelector('.th-status'), svg = document.querySelector('.th-panel:not([hidden]) .th-svg');
      return [['live', 'Live'], ['still', 'Not live'], ['asleep', 'Asleep'], ['hidden', 'Live stream not shown here']].map(([state, words]) => {
        status.dataset.state = state;
        status.innerHTML = `<span class="pill pill--plain"><span class="dot"></span>${words}</span>${state === 'live' ? '' : '<span class="faint"><span class="th-last">Last readings </span><span>5 h 59 min ago</span></span>'}`;
        const words2 = status.querySelector('.faint');
        return { top: Math.round(svg.getBoundingClientRect().top * 10) / 10, cut: words2 ? words2.scrollWidth - words2.clientWidth : 0 };
      });
    });
    same(got.map((g) => g.top), `the top of the drawing at ${width}`);
    if (width === 390) for (const g of got) assert.ok(g.cut <= 1, `the age is whole: ${JSON.stringify(got)}`);
  }
}));

test('Thermal on a phone: what the car does never moves the drawing', OPTS, () => withPage(PHONE, async ({ page, open }) => {
  await open('/cars/c1/thermal', 'thermal');
  const tops = await page.evaluate(() => {
    const doing = document.querySelector('.th-doing'), svg = document.querySelector('.th-panel:not([hidden]) .th-svg');
    return ['', 'Cooling the battery', 'Last known: warming the cabin and the battery with heat from the coolant'].map((t) => { doing.textContent = t; return Math.round(svg.getBoundingClientRect().top * 10) / 10; });
  });
  same(tops, 'the top of the drawing');
  // the cards beside each other keep apart alike
  const gaps = await page.evaluate(() => {
    const row = [...document.querySelectorAll('.th-panel:not([hidden]) .th-card > rect')].map((e) => ({ x: +e.getAttribute('x'), y: +e.getAttribute('y'), w: +e.getAttribute('width'), h: +e.getAttribute('height') }))
      .filter((b) => b.y < 160 && b.y + b.h > 160).sort((a, b) => a.x - b.x);
    return row.slice(1).map((b, i) => b.x - row[i].x - row[i].w);
  });
  assert.equal(gaps.length, 2);
  assert.ok(Math.min(...gaps) >= 12 && Math.max(...gaps) - Math.min(...gaps) <= 2, gaps.join());
}));
