// The battery % in Chromium on the dev API server: the Overview's gauge, the Battery page's Now card, the car switcher
// and All cars show one whole %, what can be used now (`usable_soc_pct`, below the stored % while the battery is cold, as
// the car's screen and the Tesla app show it), else the stored one (`soc_pct`), "—" without either. It is rounded once,
// to the nearest, from the figure as sent (78.46 is 78, 78.6 is 79; how the Tesla app rounds is not known). All cars'
// "Battery low" line says the same figure as its row. The stored % is in the gauge's hover title and the Battery page's line, only
// while the two differ; there is no second "usable" line. The range at 100 % goes on using the stored %. (That the
// gauge follows the live stream's: live-now.test.js.)
// Run: node --test ui/tools/battery-percent.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

function devServer(pack) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', pack),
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

/** A page of `car` (`where`: '' for the Overview, 'battery') with /now and /battery changed by `change(body, kind)`
 * and no live stream (so nothing paints over the answers). */
async function open(context, origin, car, where, change) {
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.route((u) => u.pathname === '/api/v1/events', (route) => route.abort());
  for (const kind of ['now', 'battery']) {
    await page.route((u) => u.pathname === `/api/v1/cars/${car}/${kind}`, async (route) => {
      const res = await route.fetch();
      if (res.status() === 304) return route.fulfill({ response: res }); // (an unchanged answer, 304, has no body: the page keeps the one it has, this test's)
      const body = await res.json();
      change(body, kind);
      await route.fulfill({ response: res, json: body });
    });
  }
  await page.goto(`${origin}/cars/${encodeURIComponent(car)}${where ? `/${where}` : ''}`);
  await page.waitForFunction((w) => document.documentElement.dataset.ready === (w || 'car'), where, { timeout: 30000 });
  return { page, errors };
}

const wrap = (v, at) => (v == null ? null : { value: v, at_ms: at, sources: [{ kind: 'smo', label: 'SMO' }] });

for (const pack of ['instrument']) {
  test(`${pack}: the battery % is what can be used now, else the stored one, "—" without either, and the stored one stays to see`, { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const cars = await (await context.request.get(`${server.origin}/api/v1/cars`)).json();
      const car = (cars.items || cars)[1].id;
      const set = (soc, usable) => (b, kind) => {
        if (kind === 'now') {
          b.soc_pct = wrap(soc, b.at_ms);
          b.usable_soc_pct = wrap(usable, b.at_ms);
        } else {
          b.soc_pct = soc;
          b.usable_soc_pct = usable;
        }
      };
      const gauge = async (soc, usable) => {
        const { page, errors } = await open(context, server.origin, car, '', set(soc, usable));
        await page.waitForSelector('.gauge-soc', { timeout: 20000 });
        const out = await page.evaluate(() => ({
          soc: document.querySelector('.gauge-soc')?.innerText.replace(/\s+/g, ''),
          usable: document.querySelector('.gauge-usable')?.innerText || null,
          title: document.querySelector('.gauge-soc')?.title || '',
          label: document.querySelector('.gauge-wrap')?.getAttribute('aria-label') || '',
          full: [...document.querySelectorAll('.gauge-stats .metric')].map((m) => m.innerText).find((t) => /Full charge/i.test(t)) || '',
        }));
        assert.deepEqual(errors, []);
        await page.close();
        return out;
      };
      const card = async (soc, usable) => {
        const { page, errors } = await open(context, server.origin, car, 'battery', set(soc, usable));
        await page.waitForSelector('.bat-soc-val', { timeout: 20000 });
        const out = await page.evaluate(() => ({
          soc: document.querySelector('.bat-soc-val')?.innerText.replace(/\s+/g, ''),
          side: document.querySelector('.bat-now-side')?.innerText || '',
          line: document.querySelector('.bat-soc .explain')?.innerText || '',
        }));
        assert.deepEqual(errors, []);
        await page.close();
        return out;
      };

      // the car shows 99 and its usable % is 99: the one figure, no usable line, on both pages
      const warm = await gauge(99, 99);
      assert.deepEqual([warm.soc, warm.usable, warm.title], ['99%', null, '']);
      assert.match(warm.label, /^Battery 99\s?%, /);
      const same = await card(99, 99);
      assert.equal(same.soc, '99%');
      assert.doesNotMatch(same.side, /^Usable/im);
      assert.doesNotMatch(same.line, /Stored/);
      // a cold pack: what can be used now, the stored one in the title and the spoken label
      const cold = await gauge(79.8, 78.46);
      assert.deepEqual([cold.soc, cold.usable], ['78%', null]);
      assert.match(cold.title, /used now: 78\.5\s?%.*Stored in the battery: 79\.8\s?%/);
      assert.match(cold.label, /^Battery 78\s?% \(79\.8\s?% stored\), /);
      // the range at 100 % is worked out with the stored %, as before
      const before = await gauge(79.8, null);
      assert.deepEqual([before.soc, before.title], ['80%', ''], 'no usable %: the stored one');
      assert.ok(before.full && before.full === cold.full, `${before.full} / ${cold.full}`);
      const coldCard = await card(79.8, 78.46);
      assert.equal(coldCard.soc, '78%');
      assert.match(coldCard.line, /Stored in the battery: 79\.8\s?%/);
      assert.doesNotMatch(coldCard.side, /^Usable/im);
      assert.equal((await card(79.8, null)).soc, '80%');
      assert.equal((await card(79.8, 78.6)).soc, '79%');
      // neither: "—"
      assert.equal((await gauge(null, null)).soc, '—%');
      assert.equal((await card(null, null)).soc, '—%');

      // All cars and the car switcher: the same %, from the list of cars
      const page = await context.newPage();
      await page.route((u) => u.pathname === '/api/v1/cars', async (route) => {
        const res = await route.fetch().catch(() => null);
        if (!res) return; // (the page closed meanwhile)
        if (res.status() === 304) return route.fulfill({ response: res }).catch(() => {});
        const body = await res.json();
        for (const c of body.items || []) { c.now.soc_pct = 79.8; c.now.usable_soc_pct = c.id === car ? 78.46 : null; }
        await route.fulfill({ response: res, json: body }).catch(() => {});
      });
      await page.route((u) => u.pathname === '/api/v1/fleet/attention', (route) => route.fulfill({ json: { items: [
        { car, code: 'low_battery', since_ms: null, detail: { soc_pct: 9.6, usable_soc_pct: 7.8 } },
      ], next: null } }).catch(() => {}));
      await page.goto(`${server.origin}/`);
      const cells = page.locator('.fleet-table .cell-batt b');
      await cells.first().waitFor({ timeout: 20000 });
      const sorted = (l) => [...new Set(l.map((t) => t.replace(/\s+/g, '')))].sort();
      assert.deepEqual(sorted(await cells.allInnerTexts()), ['78%', '80%']);
      await page.getByText(/Battery low: 8\s?%\./).first().waitFor({ timeout: 20000 });
      await page.keyboard.press('Control+k');
      const opt = page.locator(`.sw-opt[data-car="${car}"] .sw-opt-side > span`).first();
      await opt.waitFor({ timeout: 20000 });
      assert.match(await opt.innerText(), /· 78\s?%$/);
      await page.close();
      await context.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });
}
