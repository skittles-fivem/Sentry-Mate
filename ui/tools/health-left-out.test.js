// Data health of every built-in pack in Chromium on the dev API server: the readings the server left out because they
// could not be right (`left_out`, docs/ui-api.md) are a quiet line per input in "Is data arriving?", with the time of
// the newest one in the car's own zone; there is no line when there were none, a `health` event changes it in place,
// and it stays inside the page on a phone and on a wide screen.
// Run: node --test ui/tools/health-left-out.test.js. Skipped when Playwright is not installed.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const { BUILTIN_PACKS } = require('./builtin-packs');
const UI_DIR = path.dirname(__dirname);
const REPO_DIR = path.dirname(UI_DIR);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }

// the zone of the dev server's car c1; the browser is in another one
const CAR_ZONE = 'America/Los_Angeles';
const BROWSER_ZONE = 'Asia/Tokyo';
const HOUR = 3600000;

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

const plain = (s) => s.replace(/\s+/g, ' ').trim();
const dayAndTime = (ms, timeZone) => plain(new Intl.DateTimeFormat('en-US', { timeZone, month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' }).format(ms));

for (const pack of BUILTIN_PACKS) {
  test(`${pack}: Data health says how many readings were left out because they could not be right`, { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: 'en-US', timezoneId: BROWSER_ZONE, serviceWorkers: 'block' });
      const page = await context.newPage();
      const errors = [];
      page.on('pageerror', (e) => errors.push(e.message));
      // the page's live stream, so that an event can be given to it at a chosen moment. The dev server's own word on the
      // car's health is not let through: it has its own readings left out, not those given below, and may come at any time
      await page.addInitScript(() => {
        window.EventSource = class extends window.EventSource {
          constructor(...a) { super(...a); window.testStream = this; }
          addEventListener(type, f, o) { super.addEventListener(type, type === 'health' ? (e) => { if (!e.isTrusted) f(e); } : f, o); }
        };
      });
      // what the server answers, with the readings left out given here (null: the dev server's own)
      let given = null;
      await page.route((u) => u.pathname === '/api/v1/cars/c1/health', async (route) => {
        // (a read cut off by the next page: nothing to answer)
        const res = await route.fetch().catch(() => null);
        const hl = await res?.json().catch(() => null);
        if (!hl) { await route.abort().catch(() => {}); return; }
        if (given) hl.left_out = given;
        await route.fulfill({ response: res, json: hl }).catch(() => {});
      });
      const lines = async () => (await page.locator('.hl-left-out p').allTextContents()).map(plain);
      const open = async () => {
        await page.goto(`${server.origin}/cars/c1/health`);
        await page.waitForFunction(() => document.documentElement.dataset.ready === 'health', null, { timeout: 30000 });
        return lines();
      };
      const month = await (await context.request.get(`${server.origin}/api/v1/cars/c1/health`)).json();
      const own = month.left_out[0];
      assert.equal(own.readings, 14, 'the dev server has some');

      // the dev server's own: the car's zone, not the browser's
      const at = dayAndTime(own.last_ms, CAR_ZONE);
      assert.notEqual(at, dayAndTime(own.last_ms, BROWSER_ZONE));
      const said = `14 readings from the Tesla API were left out because they could not be right, last ${at}`;
      assert.deepEqual(await open(), [said]);
      assert.equal(await page.locator('.hl-health .hl-left-out').count(), 1, 'in Is data arriving?');

      // one reading, a great many, and every input by its name
      const last_ms = own.last_ms - 5 * HOUR;
      const some = (input, readings) => ({ input, readings, since_ms: last_ms - 24 * HOUR, last_ms });
      given = [some('smo', 1), some('teslafi_api', 12345), some('teslamate_local', 2)];
      const when = dayAndTime(last_ms, CAR_ZONE);
      assert.deepEqual(await open(), [
        `1 reading from SMO was left out because it could not be right, last ${when}`,
        `12,345 readings from TeslaFi were left out because they could not be right, last ${when}`,
        `2 readings from local TeslaMate were left out because they could not be right, last ${when}`,
      ]);

      // inside the page, whole, on a phone and on a wide screen
      for (const width of [375, 1440]) {
        await page.setViewportSize({ width, height: 900 });
        assert.equal((await open()).length, 3, `${width} px`);
        const wide = await page.evaluate(() => {
          const box = document.querySelector('.hl-health').getBoundingClientRect();
          const out = [...document.querySelectorAll('.hl-left-out p')].filter((p) => {
            const r = p.getBoundingClientRect();
            return !(r.width > 0 && r.height > 0 && r.left >= box.left && r.right <= box.right + 0.5 && p.scrollWidth <= p.clientWidth + 1);
          });
          return { out: out.length, page: document.documentElement.scrollWidth - document.documentElement.clientWidth };
        });
        assert.equal(wide.out, 0, `${width} px: each line inside its panel`);
        assert.ok(wide.page <= 0, `${width} px: the page does not scroll sideways (${wide.page})`);
      }

      // none left out: no line at all, by an event in place and on a page opened anew
      given = [];
      await page.evaluate((data) => { window.testStream.dispatchEvent(new MessageEvent('health', { data: JSON.stringify(data) })); }, { car: 'c1', health: { ...month, left_out: [] } });
      await page.waitForFunction(() => !document.querySelector('.hl-left-out'), null, { timeout: 20000 });
      assert.deepEqual(await open(), []);
      assert.equal(await page.locator('.hl-left-out').count(), 0);
      assert.deepEqual(errors, []);
      await context.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });
}
