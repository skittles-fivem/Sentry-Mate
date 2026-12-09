// The battery % in Chromium on the dev API server: the Overview's gauge and the Battery page's Now card show the car's
// own figure (`soc_pct` of /now and /battery; the gauge to a tenth), "—" when there is none (the server never stands in a worked-out %), and
// no "usable" line under it at all (the owner found a second, lower % misleading; the usable % stays in the CSVs).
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
  test(`${pack}: the battery % is the car's figure, "—" without one, and no usable line under the same figure`, { skip: !playwright && 'Playwright is not installed', timeout: 180000 }, async () => {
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
        }));
        assert.deepEqual(errors, []);
        await page.close();
        return out;
      };

      // the car shows 99 and its usable % is 99: the one figure, no usable line, on both pages
      assert.deepEqual(await gauge(99, 99), { soc: '99.0%', usable: null });
      const same = await card(99, 99);
      assert.equal(same.soc, '99%');
      assert.doesNotMatch(same.side, /^Usable/im);
      // a cold pack's usable 90 under the screen's 99: still only the car's figure
      assert.deepEqual(await gauge(99, 90), { soc: '99.0%', usable: null });
      // the Overview's gauge gives the car's fine figure to a tenth
      assert.deepEqual(await gauge(89.4, 89.4), { soc: '89.4%', usable: null });
      assert.doesNotMatch((await card(99, 90)).side, /^Usable/im);
      // no figure of the car's: "—" (never a worked-out %)
      assert.deepEqual(await gauge(null, null), { soc: '—%', usable: null });
      assert.equal((await card(null, null)).soc, '—%');
      await context.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });
}
