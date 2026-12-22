// Small daily helps on the Overview, Controls, Signals over time, Software, Trip and Logbook, in Chromium on the dev
// server with made-up values: the charge schedule beats the guess, where the car is going and when it arrives, this
// drive's energy, what was left open, the last charge, the way to a saved place, chart lines and signals kept on this
// device, a grey button that says why, a name for a trip, a rule from a drive, and the release notes.
// Run: node --test ui/tools/qol-overview.test.js. Skipped when Playwright is not installed.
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
const plain = (s) => s.replace(/\s+/g, ' ').trim();

function devServer(...extra) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'),
      '--port', '0', '--freeze-clock', ...extra], { cwd: path.dirname(UI_DIR), stdio: ['ignore', 'pipe', 'pipe'] });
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

// Before the page's own scripts: a stream that opens and sends nothing, so the Now is the one the test serves.
function quietStream() {
  window.EventSource = class extends EventTarget {
    constructor(url) {
      super();
      this.url = String(url);
      this.readyState = 0;
      setTimeout(() => {
        if (this.readyState === 2) return;
        this.readyState = 1;
        this.dispatchEvent(new Event('open'));
        this.dispatchEvent(new MessageEvent('nows', { data: '{}' }));
      }, 0);
    }
    close() { this.readyState = 2; }
  };
}

/** A page of its own on the dev server (`origin`), closed after `f`; no script of it may fail. */
async function withPage(f, { origin = server.origin } = {}) {
  const context = await browser.newContext({ viewport: { width: 1440, height: 800 }, locale: 'en-US', timezoneId: 'America/Los_Angeles', serviceWorkers: 'block' });
  try {
    await atServerTime(context, origin);
    await context.addInitScript(quietStream);
    const page = await context.newPage(), errors = [];
    page.on('pageerror', (e) => errors.push(e.message));
    const open = async (address, id) => {
      await page.goto(`${origin}${address}`);
      await page.waitForFunction((x) => document.documentElement.dataset.ready === x, id, { timeout: 30000 });
    };
    /** Answers a path of the API with `make(what the dev server says, the address asked)`. */
    const answer = (pathname, make) => page.route((u) => u.pathname === pathname, async (route) => {
      if (route.request().method() !== 'GET') { await route.fallback(); return; }
      // (the whole answer, never "not changed"; the page may have left it)
      const { 'if-none-match': _, ...headers } = route.request().headers();
      const res = await route.fetch({ headers }).catch(() => null);
      if (!res) return;
      await route.fulfill({ response: res, json: make(await res.json(), new URL(route.request().url())) }).catch(() => {});
    });
    const get = async (address) => (await page.request.get(`${origin}/api/v1/${address}`)).json();
    await f({ page, context, open, answer, get });
    assert.deepEqual(errors, []);
  } finally { for (const p of context.pages()) await p.unrouteAll({ behavior: 'ignoreErrors' }); await context.close(); }
}

const pair = (value, { age = 0, stale = false } = {}) => ({ value, at_ms: now - age, sources: [{ kind: 'smo', label: 'SMO' }], ...(stale ? { stale: true } : {}) });
const HOME = { id: 'p1', name: 'Home', kind: 'home' };

/** c1 standing at home with nobody in it, everything shut; `over(d)` changes it. */
const standing = (over = () => ({})) => (d) => {
  const n = { ...d, state: 'parked', stale: false, driving: false, drive: null, live: null, wall_connector: null,
    location: { ...(d.location || {}), place: HOME }, charge: { ...d.charge, status: null, plugged: pair(false) },
    off_can: { ...d.off_can, locked: null, windows_open: null, scheduled_charge_start_ms: null },
    flags: { ...d.flags, user_present: pair(false), trunk: pair(false), frunk: pair(false), doors: { fl: pair(false), fr: pair(false), rl: pair(false), rr: pair(false) } },
    tyres_kpa: [290, 290, 290, 290].map((v) => pair(v)), tyres_slots_mapped: true, tyre_recommended_kpa: pair(290), tyre_recommended_rear_kpa: pair(290), tyre_low: pair(false) };
  return { ...n, ...over(n) };
};
const NOW = '/api/v1/cars/c1/now', CHARGES = '/api/v1/cars/c1/charges';
const placeRows = (page) => page.locator('.place-card-rows').evaluate((dl) => Object.fromEntries([...dl.querySelectorAll('dt')].map((x) => [x.textContent, x.nextElementSibling.textContent.replace(/\s+/g, ' ')])));

test('plugged in and waiting: the car\'s schedule beats the guess, a stale one does not', OPTS, async () => {
  const evenings = (d, url) => (url.searchParams.get('places')
    ? { ...d, items: [10, 11, 12, 13, 14].map((day) => ({ ...d.items[0], id: `e${day}`, start_ms: Date.UTC(2026, 10, day, 7, 30), end_ms: Date.UTC(2026, 10, day, 9) })), next: null } : d);
  const waiting = (stale) => standing((n) => ({ charge: { ...n.charge, plugged: pair(true) }, off_can: { ...n.off_can, scheduled_charge_start_ms: pair(now + 8 * HOUR, { stale }) } }));
  await withPage(async ({ page, open, answer }) => {
    await answer(CHARGES, evenings);
    await answer(NOW, waiting(false));
    await open('/cars/c1', 'car');
    await page.locator('.charge-word', { hasText: 'the car\'s schedule' }).waitFor({ timeout: 15000 });
    const word = plain(await page.locator('.charge-word').innerText());
    assert.match(word, /· starts .+ \(the car's schedule\)$/);
    assert.doesNotMatch(word, /usually/);
    assert.ok((await placeRows(page))['Charging starts'], 'the place card has it too');
  });
  await withPage(async ({ page, open, answer }) => {
    await answer(CHARGES, evenings);
    await answer(NOW, waiting(true));
    await open('/cars/c1', 'car');
    await page.locator('.charge-word', { hasText: 'usually starts at' }).waitFor({ timeout: 15000 });
    assert.doesNotMatch(await page.locator('.charge-word').innerText(), /schedule/);
    assert.equal((await placeRows(page))['Charging starts'], undefined);
  });
});

test('while driving: where to, when it arrives, and what this drive took', OPTS, async () => {
  await withPage(async ({ page, open, answer, get }) => {
    const id = (await get('cars/c1/drives?limit=1')).items[0].id;
    const driving = ({ stale = false, km = 13, provisional = false } = {}) => (d) => ({ ...d, state: 'driving', stale: false, driving: true, live: null,
      drive: { ...d.drive, drive_id: id, provisional, start_ms: now - 20 * MIN, distance_km: km, energy_kwh: 2.288 },
      off_can: { ...d.off_can, route: { destination: pair('Work', { stale }), km: pair(19.7, { stale }), minutes: pair(20, { stale }), traffic_min: null } } });
    let make = driving();
    await answer(NOW, (d) => make(d));
    await open('/cars/c1', 'car');
    let rows = await placeRows(page);
    assert.equal(rows['Going to'], 'Work');
    assert.match(rows.Arrives, /^about .+ · 19\.7 ?km left$/);
    assert.match(rows['This drive'], /^13(\.0)? ?km · .+ · 2\.3 ?kWh · 176 ?Wh\/km$/);
    const link = page.locator('.place-card-rows a[title="Open this drive"]');
    assert.equal(await link.getAttribute('href'), `/cars/c1/drives/${id}`);

    make = driving({ stale: true, km: 1.5, provisional: true });
    await open('/cars/c1', 'car');
    rows = await placeRows(page);
    assert.deepEqual([rows['Going to'], rows.Arrives], [undefined, undefined], 'an old route is no news');
    assert.doesNotMatch(rows['This drive'], /Wh\/km/, 'no consumption before 2 km');
    assert.equal(await link.count(), 0, 'no page for the drive yet');
  });
});

test('what was left open, low or unlocked: a button each, to its panel', OPTS, async () => {
  await withPage(async ({ page, open, answer }) => {
    let make = null;
    await answer(NOW, (d) => make(d));
    const pills = async (over) => {
      make = standing(over);
      await open('/cars/c1', 'car');
      return (await page.locator('.pill--go').allInnerTexts()).map(plain);
    };
    // (`age`: how old the word of the windows and the lock is; `at`: the newest value of the car)
    const all = (state, { stale = false, present = false, age = 0, at = now } = {}) => (n) => ({ state, at_ms: at,
      flags: { ...n.flags, user_present: pair(present), trunk: pair(true), doors: { ...n.flags.doors, rl: pair(true, { age: 2 * HOUR }) } },
      off_can: { ...n.off_can, windows_open: pair(true, { stale, age }), locked: pair(false, { stale, age }) },
      tyres_kpa: [pair(200), ...n.tyres_kpa.slice(1)], tyre_low: pair(true) });
    assert.deepEqual(await pills(), [], 'nothing to say of a car that is shut');
    const one = await pills((n) => ({ state: 'asleep', flags: { ...n.flags, doors: { ...n.flags.doors, rl: pair(true, { age: 2 * HOUR }) } } }));
    assert.equal(one.length, 1);
    assert.match(one[0], /^Rear left door open ?· ?2 ?h/, 'an old value says how old it is');
    const three = await pills((n) => ({ flags: { ...n.flags, frunk: pair(true), doors: { ...n.flags.doors, fl: pair(true), rl: pair(true) } } }));
    assert.deepEqual(three, ['3 open: doors, frunk']);
    const asleep = await pills(all('asleep'));
    assert.match(asleep[0], /^2 open: door, (liftgate|trunk) ?· ?2 ?h/, 'one for all, as old as the oldest');
    assert.deepEqual(asleep.slice(1), ['Window open', 'Front left tyre low', 'Unlocked']);
    for (const [text, id] of [['2 open: door', 'doors'], ['Unlocked', 'locks'], ['Front left tyre low', 'tyres']]) {
      await page.locator('.pill--go', { hasText: text }).click();
      await page.waitForFunction((x) => { const r = document.getElementById(x).getBoundingClientRect(); return r.top >= 0 && r.top < innerHeight - 40; }, id, { timeout: 10000 });
      await page.evaluate(() => window.scrollTo({ top: 0, behavior: 'instant' }));
    }
    assert.ok(!(await pills(all('parked'))).includes('Unlocked'), 'awake: it may just have been left');
    const charging = await pills(all('charging'));
    assert.ok(charging.includes('Window open') && charging.some((x) => x.startsWith('2 open: door')), `while it charges too: ${charging.join('; ')}`);
    assert.ok(!charging.includes('Unlocked'), 'the lock only while it sleeps');
    const says = (list, word) => list.some((x) => x.startsWith(word));
    const last = await pills(all('asleep', { stale: true, age: 6 * HOUR, at: now - 6 * HOUR }));
    assert.ok(last.some((x) => /^Window open ?· ?6 ?h ago$/.test(x)) && last.some((x) => /^Unlocked ?· ?6 ?h ago$/.test(x)), `the last word as it fell asleep: ${last.join('; ')}`);
    const old = await pills(all('asleep', { stale: true, age: 8 * HOUR, at: now - 6 * HOUR }));
    assert.ok(!says(old, 'Unlocked') && !says(old, 'Window open'), 'older than the sleep: no news');
    const awake = await pills(all('parked', { stale: true, age: 2 * HOUR }));
    assert.ok(!says(awake, 'Window open'), 'a stale window of a car that is awake is no news');
    assert.deepEqual(await pills(all('parked', { present: true })), [], 'nobody is told while somebody is in it');
  });
});

test('not charging: the last charge in one line that opens it, none for a car without one', OPTS, async () => {
  for (const some of [true, false]) {
    await withPage(async ({ page, open, answer }) => {
      await answer(NOW, standing());
      let read = 0;
      await answer(CHARGES, (d, url) => {
        if (url.searchParams.get('limit') === '1') read += 1;
        return { ...d, items: some ? [{ ...d.items[0], id: 'last1', start_ms: now - 9 * HOUR, end_ms: now - 5 * HOUR, energy_added_kwh: 32.4, start_soc_pct: 48, end_soc_pct: 80 }] : [], next: null };
      });
      await open('/cars/c1', 'car');
      const line = page.locator('.last-charge');
      if (some) {
        await line.waitFor({ timeout: 15000 });
        assert.match(plain(await line.innerText()), /^Last charge: \+32\.4 ?kWh, 48 ?% → 80 ?%, ended /);
        assert.equal(await line.locator('a').getAttribute('href'), '/cars/c1/charges/last1');
      } else {
        for (let i = 0; i < 60 && !read; i++) await page.waitForTimeout(250);
        assert.ok(read, 'it is asked for');
        await page.waitForTimeout(500);
        assert.equal(await line.count(), 0);
      }
    });
  }
});

test('the place: its page, a new one for an admin, and the way to the outside links', OPTS, async () => {
  const at = (place) => standing((n) => ({ location: { ...n.location, lat: pair(37.68), lon: pair(-122.47), place } }));
  const add = 'a:has-text("Save as a place")';
  await withPage(async ({ page, open, answer }) => {
    let make = at(HOME);
    await answer(NOW, (d) => make(d));
    await open('/cars/c1', 'car');
    assert.equal(await page.locator('.place-name a').getAttribute('href'), '/places?place=p1');
    assert.equal(await page.locator(add).count(), 0);
    const chip = page.locator('.map-chip');
    assert.equal(plain(await chip.innerText()), 'Outside map links are off · Change');
    assert.match(await chip.getAttribute('href'), /^\/settings\/maps.*#outside-links$/);
    make = at(null);
    await open('/cars/c1', 'car');
    assert.equal(await page.locator('.place-name a').count(), 0);
    const to = new URL(await page.locator(add).getAttribute('href'), server.origin);
    assert.deepEqual([to.pathname, to.searchParams.get('lat'), to.searchParams.get('lon'), to.searchParams.get('new')], ['/places', '37.68000', '-122.47000', '1']);
  });
  const watch = await devServer('--role', 'watch');
  try {
    await withPage(async ({ page, open, answer }) => {
      await answer(NOW, at(null));
      await open('/cars/c1', 'car');
      assert.equal(await page.locator(add).count(), 0);
      assert.equal(await page.locator('a.map-chip').count(), 0);
      assert.equal(plain(await page.locator('.map-chip').innerText()), 'Outside map links off');
    }, { origin: watch.origin });
  } finally { await watch.stop(); }
});

test('no "Full screen" where the browser has none, and plain words for a car that sleeps', OPTS, async () => {
  await withPage(async ({ page, open, answer }) => {
    await page.addInitScript(() => Object.defineProperty(Document.prototype, 'fullscreenEnabled', { get: () => false }));
    let make = standing(() => ({ state: 'asleep' }));
    await answer(NOW, (d) => make(d));
    await open('/cars/c1', 'car');
    await page.locator('.map-chip').waitFor({ timeout: 15000 });
    assert.equal(await page.getByRole('button', { name: 'Full screen' }).count(), 0);
    const why = page.locator('.why-state');
    assert.equal(await why.innerText(), 'Asleep: the car has gone quiet.');
    assert.match(await why.getAttribute('title'), /buses are quiet/);
    make = standing(() => ({ buses: [{ bus: 'vehicle', awake: true }, { bus: 'chassis', awake: false }] }));
    await open('/cars/c1', 'car');
    assert.equal(await why.innerText(), 'Parked, partly awake: some of the car’s computers are still on.');
  });
});

test('a chart line that was turned off stays off when the page is opened again', OPTS, async () => {
  await withPage(async ({ page, open }) => {
    await open('/cars/c1', 'car');
    const chip = page.locator('.legend-chip').first();
    await chip.waitFor({ timeout: 20000 });
    const key = await chip.getAttribute('data-series');
    assert.equal(await chip.getAttribute('aria-pressed'), 'true');
    await chip.click();
    await open('/cars/c1/drives', 'drives');
    await open('/cars/c1', 'car');
    const again = page.locator(`.legend-chip[data-series="${key}"]`).first();
    await again.waitFor({ timeout: 20000 });
    assert.equal(await again.getAttribute('aria-pressed'), 'false');
    await again.click();
    assert.equal(await page.evaluate(() => localStorage.getItem('sentry-mate:overview-lines:c1')), null, 'nothing is kept once all lines are on');
  });
});

test('a grey button of Controls says why when it is pressed, and sends nothing', OPTS, async () => {
  const control = await devServer('--control', 'ok');
  try {
    await withPage(async ({ page, open, answer }) => {
      const sent = [];
      page.on('request', (r) => { if (r.method() === 'POST' && r.url().endsWith('/commands')) sent.push(r.url()); });
      // (nobody says the temperature: not the Sentry USB, the Overview or a log)
      await answer(NOW, (d) => ({ ...d, setpoint_left_c: null, setpoint_right_c: null }));
      await answer('/api/v1/cars/c1/control', (d) => { delete d.car_state.set_dc; return d; });
      await answer('/api/v1/cars/c1/control/last-known', (d) => { delete d.state.set_dc; return d; });
      await open('/cars/c1/controls', 'controls');
      const set = page.locator('[data-row="temp"] button').filter({ hasText: /^Set$/ });
      assert.equal(await set.getAttribute('aria-disabled'), 'true');
      // (a real press: Playwright's own waits until a button is not off)
      await set.evaluate((b) => { b.click(); b.click(); });
      const note = page.locator('.flash-note', { hasText: 'Choose a value first.' });
      await note.first().waitFor({ timeout: 10000 });
      assert.equal(await note.count(), 1, 'said once');
      assert.deepEqual(sent, []);
    }, { origin: control.origin });
  } finally { await control.stop(); }
});

test('Signals over time: the chosen signals are kept, an address that names some wins, and the list grows by a press', OPTS, async () => {
  await withPage(async ({ page, open, answer }) => {
    await answer('/api/v1/cars/c1/signals/latest', (d) => ({ ...d, next: null,
      items: [...d.items, ...Array.from({ length: 70 }, (_, i) => ({ ...d.items[0], series: `zz_made_up_${i}`, comment: `Made-up signal ${i}` }))] }));
    const chosen = () => new URL(page.url()).searchParams.get('series');
    await open('/cars/c1/signals-chart', 'signals-chart');
    assert.equal(chosen(), null);
    assert.equal(await page.locator('.sig-row').count(), 60);
    await page.locator('.sig-list button', { hasText: /^Show more \(\d+ left\)$/ }).click();
    await page.locator('.sig-row').nth(60).waitFor({ timeout: 10000 });
    assert.equal(await page.locator('.sig-row').nth(60).locator('button').evaluate((b) => b === document.activeElement), true, 'the focus goes on to the first new row');
    await page.locator('.sig-row[data-signal="soc_display"] button').click();
    assert.equal(chosen(), 'soc_display');
    await open('/cars/c1/signals-chart', 'signals-chart');
    assert.equal(chosen(), 'soc_display', 'kept on this device');
    await open('/cars/c1/signals-chart?series=pack_power', 'signals-chart');
    assert.equal(chosen(), 'pack_power', 'the address wins');
    await open('/cars/c1/signals-chart', 'signals-chart');
    assert.equal(chosen(), 'soc_display', 'a link that was opened is not a choice');
    await open('/cars/c1/signals-chart?series=pack_power', 'signals-chart');
    await page.locator('.nav-group a[data-page="signals-chart"], .nav-group a[href$="/cars/c1/signals-chart"]').first().click();
    await page.waitForFunction(() => new URL(location.href).searchParams.get('series') === 'soc_display' && !!document.querySelector('.sig-row[data-signal="soc_display"].is-on'), null, { timeout: 15000 });
    await page.locator('.sig-reset').click();
    await open('/cars/c1/signals-chart', 'signals-chart');
    assert.equal(chosen(), null, 'the usual four again');
  });
});

test('"Save as a trip" has a name ready to be typed over', OPTS, async () => {
  await withPage(async ({ page, open, answer }) => {
    let cut = false, end = 'Daly City';
    // (every drive read by its id goes from Home to a made-up address)
    await page.route((u) => /^\/api\/v1\/cars\/c1\/drives\/[^/]+$/.test(u.pathname), async (route) => {
      const res = await route.fetch(), d = await res.json();
      await route.fulfill({ response: res, json: d.start ? { ...d, start: { ...d.start, place: { id: 'p1', name: 'Home', kind: 'home' } }, end: { ...(d.end || {}), place: null, address: { short: null }, label: end } } : d });
    });
    await answer('/api/v1/cars/c1/trip', (d) => ({ ...d, truncated: cut || d.truncated }));
    await open('/cars/c1/trip?preset=7d', 'trip');
    await page.getByRole('button', { name: 'Save as a trip' }).click();
    await page.waitForFunction(() => /^Home to Daly City, \S/.test(document.querySelector('#trip-name')?.value || ''), null, { timeout: 15000 });
    const box = await page.locator('#trip-name').evaluate((e) => ({ value: e.value, focus: document.activeElement === e, all: e.selectionStart === 0 && e.selectionEnd === e.value.length }));
    assert.deepEqual([box.focus, box.all, box.value.length <= 80], [true, true, true], box.value);
    // (a drive under way has no end to name)
    for (const how of ['under way', 'truncated']) {
      if (how === 'truncated') { cut = true; end = 'Daly City'; } else end = 'Driving now';
      await open('/cars/c1/trip?preset=7d', 'trip');
      await page.getByRole('button', { name: 'Save as a trip' }).click();
      await page.waitForTimeout(500);
      const dates = await page.locator('#trip-name').inputValue();
      assert.ok(dates && !/ to /.test(dates), `the dates alone: ${dates}`);
    }
  });
});

test('a rule from a drive between two saved places: the form is filled, nothing is saved', OPTS, async () => {
  await withPage(async ({ page, open, answer, get }) => {
    const [a, b] = (await get('places')).items;
    const sent = [];
    page.on('request', (r) => { if (r.method() !== 'GET' && /\/(purpose-rules|purpose)$/.test(new URL(r.url()).pathname)) sent.push(r.url()); });
    await answer('/api/v1/cars/c1/logbook', (d) => ({ ...d, items: d.items.map((r, i) => (i === 0
      ? { ...r, start_place: a.name, start_place_id: a.id, end_place: b.name, end_place_id: b.id } : { ...r, end_place: null, end_place_id: null })) }));
    await open('/cars/c1/logbook', 'logbook');
    const edit = page.locator('main tbody .lb-edit'), make = page.getByRole('button', { name: 'Make a rule for this route' });
    await edit.nth(1).click();
    await page.locator('dialog[open] select[name="purpose"]').waitFor();
    assert.equal(await make.count(), 0, 'one end is no saved place');
    await page.keyboard.press('Escape');
    await page.locator('dialog[open]').waitFor({ state: 'detached' });
    await edit.first().click();
    await page.locator('dialog[open] select[name="purpose"]').selectOption('business');
    await make.click();
    const field = (name) => page.locator(`dialog[open] select[name="${name}"]`);
    await field('from_place').waitFor({ timeout: 10000 });
    assert.deepEqual([await field('from_place').inputValue(), await field('to_place').inputValue(), await field('days').inputValue(), await field('purpose').inputValue()],
      [String(a.id), String(b.id), 'all', 'business']);
    assert.deepEqual(sent, []);
  });
});

test('"Release notes" beside the version now and a waiting one, only while an admin allows the links', OPTS, async () => {
  for (const on of [false, true]) {
    await withPage(async ({ page, open, answer }) => {
      await answer('/api/v1/settings', (d) => ({ ...d, outside_links: { ...d.outside_links, release_notes: on } }));
      await answer('/api/v1/cars/c1/updates', (d) => ({ ...d, summary: { ...d.summary, current_version: '2026.32.6', build_changed_since: null } }));
      await open('/cars/c1/software', 'software');
      const links = page.locator('.sw-version .sw-notes-link, #updates-offered li[data-state="waiting"] .sw-notes-link');
      await page.locator('#updates-offered li[data-state="waiting"]').first().waitFor({ timeout: 15000 });
      assert.equal(await links.count(), on ? 2 : 0);
      if (!on) return;
      for (const a of await links.all()) {
        assert.match(await a.getAttribute('href'), /^https:\/\/www\.notateslaapp\.com\/software-updates\/version\/\d{4}\.[\d.]+\/release-notes$/);
        assert.equal(await a.getAttribute('rel'), 'noopener noreferrer external');
      }
    });
  }
});
