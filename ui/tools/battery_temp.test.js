// The car overview's battery temperature (ui/packs/instrument/web/pages/battery-temp.js and the Temperatures card):
//   - the bar's range: always 0 to 65 °C, with the cold range (below 10 °C), the everyday 15 to 35 °C and the
//     Supercharging 40 to 60 °C shaded; 40 to 60 °C is the normal band while the pack is preconditioned for
//     Supercharging or DC charging; a hotter reading stretches the bar and is never clipped; only above 40 °C (60 °C
//     while warmed) is it marked high;
//   - the cold-battery snowflake: on below 10 °C, off above 11 °C (52 °F, as the owner saw the car do it) (no flicker between); a spell keeps its variant
//     on every refresh; spells starting in buckets of the other parity get the other variant; about 1 % get C;
//   - in Chromium on the dev API server: the card with a warmed pack, a heated cold one, a too-hot one and the three
//     snowflakes; a failing history read is not tried again in the same 15 minutes; a colder live reading shows the
//     snowflake at once, from the history already read; the gauge shows the same snowflake before the range.
// SHOTS=<folder> also saves screenshots of the card there.
// Run: node --test ui/tools/battery_temp.test.js. The page part is skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { pathToFileURL } = require('url');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
const MODULE = pathToFileURL(path.join(UI_DIR, 'packs', 'instrument', 'web', 'pages', 'battery-temp.js')).href;
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const SHOTS = process.env.SHOTS || null;
const Q = 900_000;

test('the battery bar widens while the pack is warmed, and stretches to fit', async () => {
  const { batteryRange, batteryHigh } = await import(MODULE);
  const plain = batteryRange({ batteryC: 30 });
  assert.deepEqual([plain.max, plain.band, plain.high, plain.reason], [65, [15, 35], 40, null]);
  assert.ok(batteryHigh(41, plain) && !batteryHigh(40, plain));
  const pre = batteryRange({ preconditioning: true, batteryC: 58 });
  assert.deepEqual([pre.max, pre.band, pre.reason], [65, [40, 60], 'preconditioning for Supercharging']);
  assert.ok(!batteryHigh(58, pre), 'a warmed pack at 58 °C (137 °F) is normal');
  assert.ok(batteryHigh(61, pre));
  assert.equal(batteryRange({ dc: true }).reason, 'fast charging');
  // the flag is also on while a cold pack is heated (or the cabin preconditioned): Supercharger warming only once
  // the pack is above 40 °C
  const heating = batteryRange({ preconditioning: true, batteryC: 5 });
  assert.deepEqual([heating.max, heating.band, heating.reason], [65, [15, 35], null]);
  assert.equal(batteryRange({ preconditioning: true, batteryC: 40 }).reason, null);
  assert.equal(batteryRange({ preconditioning: true }).reason, null, 'no reading: not taken as warmed');
  const warmed = batteryRange({ preconditioning: true, batteryC: 50 });
  assert.deepEqual([warmed.max, warmed.band, warmed.reason], [65, [40, 60], 'preconditioning for Supercharging']);
  // never clipped: 68 °C stretches the bar to 70, 66 °C to 70; 65 °C fits as it is
  assert.equal(batteryRange({ dc: true, batteryC: 68 }).max, 70);
  assert.equal(batteryRange({ batteryC: 66 }).max, 70);
  assert.equal(batteryRange({ batteryC: 65 }).max, 65);
  assert.equal(batteryRange({ batteryC: 40 }).max, 65);
});

test('a cold spell: on below 10 °C, off above 11 °C, one variant per spell', async () => {
  const { coldSpell, snowVariant, hash32, COLD } = await import(MODULE);
  assert.deepEqual(COLD, { on_c: 10, off_c: 11 });
  const t0 = 1_780_000_000_000 - (1_780_000_000_000 % Q);
  const t = (i) => t0 + i * Q;
  // 20 °C, then 9 °C (on), 10.5 °C (still on: no flicker), 12 °C (off), 10.5 °C (still off), 8 °C (on again), 11 °C (still on)
  const temps = [20, 9, 10.5, 12, 10.5, 8, 11];
  const tMs = temps.map((_, i) => t(i));
  const at = (n) => coldSpell({ tMs: tMs.slice(0, n), mins: temps.slice(0, n) });
  assert.deepEqual(at(1), { cold: false, startMs: null, estimated: true });
  assert.equal(at(2).startMs, t(1));
  assert.equal(at(3).startMs, t(1), '10.5 °C keeps the spell');
  assert.equal(at(4).cold, false);
  assert.equal(at(5).cold, false, '10.5 °C does not start one');
  assert.equal(at(6).startMs, t(5));
  assert.equal(at(7).startMs, t(5), 'the second spell keeps its start as readings come');
  // the reading now counts as the newest bucket's
  assert.equal(coldSpell({ tMs: [t(0)], mins: [20], nowC: 7, nowMs: t(3) + 1234 }).startMs, t(3));
  // the car's own word turns it on, not estimated
  assert.deepEqual(coldSpell({ nowC: 20, nowMs: t(0), reducedRange: true }), { cold: true, startMs: null, estimated: false });

  // the same spell gives the same variant on every refresh; spells starting in buckets of the other parity give
  // the other one of A and D
  const first = snowVariant('c1', t(1));
  assert.equal(snowVariant('c1', at(3).startMs), first);
  assert.equal(snowVariant('c1', at(2).startMs), first);
  const even = [...Array(50).keys()].map((i) => t0 + 2 * i * Q).filter((s) => hash32(`c1:${s}`) % 100 !== 0);
  const vs = even.map((s) => [snowVariant('c1', s), snowVariant('c1', s + Q)]);
  assert.ok(vs.every(([a, b]) => a !== b && ['a', 'd'].includes(a) && ['a', 'd'].includes(b)), JSON.stringify(vs));
  // C: an episode whose hash hits gives it, and about one spell in a hundred does
  let hit = t0;
  while (hash32(`c1:${hit}`) % 100 !== 0) hit += Q;
  assert.equal(snowVariant('c1', hit), 'c');
  assert.equal(snowVariant('c1', hit), 'c', 'the same on every refresh');
  let cs = 0;
  const N = 100_000;
  for (let i = 0; i < N; i++) if (snowVariant(`car${i % 7}`, t0 + i * Q) === 'c') cs++;
  assert.ok(cs > N * 0.008 && cs < N * 0.012, `C ${cs} of ${N}`);
  assert.equal(snowVariant('c1', null), 'a', 'no start known');
});

function devServer() {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', 'instrument'),
      '--port', '0', '--freeze-clock'], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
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

// for a route's catch: an error from a page or context that is closed is let go, any other one is thrown again
function ignoreClosed(page) {
  return (e) => {
    // (Playwright's own words for a closed page, nothing looser: a real failure of a read still fails the test)
    if (page.isClosed() || String(e?.message).includes('Target page, context or browser has been closed')) return;
    throw e;
  };
}

// the Overview of c1 with its Now's battery temperature, preconditioning and charge kind set, and (for the cold
// cases) the battery's lowest temperatures: 20 °C until `coldFrom` (a bucket start), 5 °C from then on
// `live`: { values: [°C], gate: a promise } sends those battery readings as live updates once the gate opens (else no
// live updates at all); `seriesFails`: the history read answers 500. `seriesReads` counts the history reads.
async function overview(browser, server, { batteryC, pre = false, dc = false, coldFrom = null, phone = false, live = null, seriesFails = false }) {
  const context = await browser.newContext(phone ? { ...playwright.devices['iPhone 13'] } : { viewport: { width: 1440, height: 900 }, deviceScaleFactor: SHOTS ? 2 : 1 });
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  // no live updates but the test's: the dev server's would bring the made-up car's own battery reading back
  await page.route('**/api/v1/events*', async (route) => {
    if (!live) return route.abort();
    await live.gate;
    const body = live.values.map((v) => `event: now\ndata: ${JSON.stringify({ car: 'c1', now: { battery_c: { value: v, at_ms: Date.now() } } })}\n\n`).join('');
    // (the page may be closed by now)
    await route.fulfill({ status: 200, headers: { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' }, body }).catch(ignoreClosed(page));
  });
  const reads = { series: 0 };
  await page.route('**/api/v1/cars/c1/now*', async (route) => {
    // the page reads /now again each time its stream opens (and this one ends after its body, so it opens again and
    // again), with the If-None-Match of the answer it has: the dev server's 304 has no body, so it goes through as it
    // is and the page keeps the answer it has, this test's. Only a page closed meanwhile is let go.
    let r, n;
    try {
      r = await route.fetch();
      if (r.status() === 304) return await route.fulfill({ response: r });
      n = await r.json();
    } catch (e) { return ignoreClosed(page)(e); }
    const w = (v) => ({ ...(n.battery_c || {}), value: v });
    n.battery_c = w(batteryC);
    n.flags = { ...(n.flags || {}), battery_preconditioning: { ...(n.flags?.battery_preconditioning || {}), value: pre }, reduced_range: { ...(n.flags?.reduced_range || {}), value: false } };
    if (dc) n.charge = { ...(n.charge || {}), kind: { ...(n.charge?.kind || {}), value: 'dc' } };
    await route.fulfill({ response: r, json: n }).catch(ignoreClosed(page));
  });
  await page.route('**/api/v1/cars/c1/series?*', async (route) => {
    const u = new URL(route.request().url());
    if (u.searchParams.get('fields') !== 'battery_c') return route.continue();
    reads.series++;
    if (seriesFails) return route.fulfill({ status: 500, json: { error: { code: 'server', message: 'made up' } } });
    const to = Number(u.searchParams.get('to_ms')), from = Number(u.searchParams.get('from_ms'));
    const tMs = [];
    for (let x = Math.floor(from / Q) * Q; x < to; x += Q) tMs.push(x);
    const mins = tMs.map((x) => (coldFrom != null && x >= coldFrom ? 5 : 20));
    await route.fulfill({ json: { t_ms: tMs, values: { battery_c: mins, 'battery_c.min': mins }, bucket_ms: Q, coverage_pct: tMs.map(() => 100), state: tMs.map(() => 'parked'), sources: [], source_label: '', value_sources: {} } });
  });
  await page.goto(`${server.origin}/cars/c1`);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 });
  const card = page.locator('.panel', { has: page.locator('.temp-rows') });
  await card.waitFor();
  return { page, context, errors, card, reads };
}

const battery = (card) => card.locator('.temp-row', { has: card.page().locator('.temp-label', { hasText: /^Battery$/ }) });

test('the Temperatures card: a motor\'s row keeps its height as its power turns to regen, on desktop and phone', { skip: !playwright && 'Playwright is not installed', timeout: 120000 }, async () => {
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  try {
    for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }, { width: 360, height: 780 }]) {
      const heights = [];
      for (const kw of [9, -1.5, 32, -64, 188]) {
        const context = await browser.newContext({ viewport, isMobile: viewport.width < 600, hasTouch: viewport.width < 600, serviceWorkers: 'block' });
        const page = await context.newPage();
        await page.route(/\/api\/v1\/events/, (route) => route.abort());
        await page.route(/\/api\/v1\/cars\/c1\/now(\?|$)/, async (route) => {
          const res = await route.fetch();
          const n = await res.json();
          for (const [side, c] of [['front', 48], ['rear', 60]]) {
            const pair = (value) => ({ ...n.speed_kph, value });
            Object.assign(n, { [`${side}_motor_c`]: pair(c), [`${side}_magnet_c`]: pair(c - 8), [`${side}_inverter_c`]: pair(c - 25), [`${side}_motor_kw`]: pair(kw) });
          }
          await route.fulfill({ response: res, json: n });
        });
        await page.goto(`${server.origin}/cars/c1`);
        await page.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 });
        const rows = page.locator('.temp-parts .kv-row', { hasText: /motor/ });
        assert.equal(await rows.count(), 2);
        // (the text, not what is drawn: the dot before the power is hidden, the power stands at the edge)
        assert.match(await rows.first().textContent(), new RegExp(`${kw < 0 ? '[-−]' : '· *'}\\s*${Math.abs(kw)}(\\.0)?\\s*kW`), 'its power is shown while driving');
        heights.push(await rows.evaluateAll((els) => els.map((e) => Math.round(e.getBoundingClientRect().height)).join('+')));
        await context.close();
      }
      assert.equal(new Set(heights).size, 1, `${viewport.width} px wide, power in and out: ${heights.join(', ')}`);
    }
  } finally { await browser.close(); await server.stop(); }
});

test('the Temperatures card: a warmed pack, a too-hot one and the three snowflakes', { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
  const { hash32 } = await import(MODULE);
  const browser = await playwright.chromium.launch();
  const server = await devServer();
  try {
    for (const phone of [false, true]) {
      const size = phone ? 'phone' : 'desktop';
      // preconditioned at 58 °C: the bar runs to 65 °C (149 °F) with its three bands, not marked high
      let o = await overview(browser, server, { batteryC: 58, pre: true, phone });
      await o.card.scrollIntoViewIfNeeded();
      const axis = await o.card.locator('.temp-axis').textContent();
      assert.match(axis, /(65|149)\D*$/, axis);
      assert.match(axis, /cold.*normal.*Supercharging/, axis);
      assert.match(await o.card.locator('.temp-note').textContent(), /^While preconditioning for Supercharging, (40|104)\D+ to (60|140)\D+ is normal for the battery\.$/);
      assert.equal(await battery(o.card).evaluate((e) => e.classList.contains('is-high')), false);
      const bands = await battery(o.card).locator('.temp-band').evaluateAll((es) => es.map((e) => [e.className, e.style.getPropertyValue('--x'), e.style.getPropertyValue('--w')]));
      const at = (lo, hi) => [`${(lo / 65 * 100).toFixed(1)}%`, `${((hi - lo) / 65 * 100).toFixed(1)}%`];
      assert.deepEqual(bands, [['temp-band temp-band--cold', ...at(0, 10)], ['temp-band', ...at(15, 35)], ['temp-band temp-band--super', ...at(40, 60)]]);
      assert.equal(await battery(o.card).locator('.temp-snow').count(), 0, 'warm: no snowflake');
      assert.equal(await o.page.locator('.gauge-snow').count(), 0, 'warm: none on the gauge');
      assert.equal(o.reads.series, 0, 'warm: no history read');
      if (SHOTS) await o.card.screenshot({ path: path.join(SHOTS, `temps-preconditioning-${size}.png`), animations: 'disabled' });
      assert.deepEqual(o.errors, []);
      await o.context.close();

      // a cold pack heated (the same flag): the same 0 to 65 °C bar, no Supercharging note
      o = await overview(browser, server, { batteryC: 5, pre: true, coldFrom: 0, phone });
      assert.match(await o.card.locator('.temp-axis').textContent(), /(65|149)\D*$/);
      assert.equal(await o.card.locator('.temp-note').count(), 0);
      await o.context.close();

      // DC charging at 68 °C: the bar stretches to 70 °C (never clipped) and the reading is marked high
      o = await overview(browser, server, { batteryC: 68, dc: true, phone });
      assert.match(await o.card.locator('.temp-axis').textContent(), /(70|158)\D*$/);
      assert.match(await o.card.locator('.temp-note').textContent(), /^While fast charging, /);
      assert.equal(await battery(o.card).evaluate((e) => e.classList.contains('is-high')), true);
      if (SHOTS) await o.card.screenshot({ path: path.join(SHOTS, `temps-fast-charging-hot-${size}.png`), animations: 'disabled' });
      await o.context.close();

      // cold: spells starting in an even and an odd bucket, and one whose hash gives C
      const base = Math.floor(Date.now() / Q) * Q - 40 * Q;
      const even = base - (Math.floor(base / Q) % 2) * Q;
      let c = even;
      while (hash32(`c1:${c}`) % 100 !== 0) c -= Q;
      const spells = [['a', even], ['d', even + Q], ['c', c]];
      for (const [want, start] of spells) {
        if (want !== 'c' && hash32(`c1:${start}`) % 100 === 0) continue;
        if (Date.now() - start > 9 * 86_400_000) continue;   // the C spell must lie in the 10 days read
        o = await overview(browser, server, { batteryC: 5, coldFrom: start, phone });
        const snow = battery(o.card).locator('.temp-snow');
        await snow.waitFor({ timeout: 15000 });
        assert.equal(await snow.getAttribute('class'), `temp-snow temp-snow--${want}`, `the spell from ${start}`);
        assert.match(await snow.getAttribute('title'), /^Battery cold \(estimated from its temperature\)/);
        // the gauge shows the same one, before the range
        const gsnow = o.page.locator('.gauge-range .gauge-snow');
        await gsnow.waitFor({ timeout: 15000 });
        assert.equal(await gsnow.getAttribute('class'), `gauge-snow temp-snow--${want}`);
        assert.match(await o.page.locator('.gauge-wrap').getAttribute('aria-label'), /, battery cold\. Bands:/);
        if (SHOTS) await o.card.screenshot({ path: path.join(SHOTS, `temps-cold-${want}-${size}.png`), animations: 'disabled' });
        // the same spell, read again: the same variant
        await o.page.reload();
        await o.page.waitForFunction(() => document.documentElement.dataset.ready === 'car', null, { timeout: 30000 });
        await battery(o.card).locator('.temp-snow').waitFor({ timeout: 15000 });
        assert.equal(await battery(o.card).locator('.temp-snow').getAttribute('class'), `temp-snow temp-snow--${want}`);
        assert.deepEqual(o.errors, []);
        await o.context.close();
      }
    }
    // a failing history read: tried once in its 15 minutes, though live readings keep coming
    // (not over the end of a quarter hour: the next one is read again, rightly)
    const left = 900000 - (Date.now() % 900000);
    if (left < 20000) await new Promise((r) => setTimeout(r, left + 500));
    let open;
    let o = await overview(browser, server, { batteryC: 5, seriesFails: true, live: { values: [5, 4.5, 4], gate: new Promise((r) => { open = r; }) } });
    await battery(o.card).locator('.temp-snow').waitFor({ timeout: 15000 });
    open();
    await o.page.waitForTimeout(7000);
    assert.equal(o.reads.series, 1, 'one read per bucket');
    assert.deepEqual(o.errors, []);
    await o.context.close();
    // 11 °C (not cold), then 9 °C in the same bucket: the snowflake at once, from the history already read
    o = await overview(browser, server, { batteryC: 11, coldFrom: null, live: { values: [9], gate: new Promise((r) => { open = r; }) } });
    await o.page.waitForFunction(() => document.querySelector('.temp-rows'), null, { timeout: 15000 });
    await o.page.waitForTimeout(1500);
    assert.equal(await battery(o.card).locator('.temp-snow').count(), 0, '11 °C is not cold');
    const before = o.reads.series;
    assert.equal(before, 1);
    open();
    await battery(o.card).locator('.temp-snow').waitFor({ timeout: 5000 });
    await o.page.locator('.gauge-snow').waitFor({ timeout: 5000 });
    assert.equal(o.reads.series, before, 'no new read in the same bucket');
    await o.context.close();
  } finally {
    await browser.close();
    await server.stop();
  }
});
