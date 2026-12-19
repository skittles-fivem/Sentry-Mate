// Settings: Integrations, "Cars published", in Chromium on the dev API server (Instrument; the others are archived):
// an admin who sees every car chooses every car (new ones included) or the cars ticked, the list saves with its
// button and comes back as saved, the note says a car added later is not published until ticked, and "All cars"
// saves null again, once the password is typed (more cars are published; closing the question leaves the list). An
// admin of some cars gets no such panel (the setting chooses for cars they do not see).
// Run: node --test ui/tools/integrations-cars-published.test.js. `PACKS=a,b` runs only those. Skipped when Playwright
// is not installed.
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

const PACKS = (process.env.PACKS || BUILTIN_PACKS.join(',')).split(',').filter(Boolean);
const H = { 'X-Sentry-Mate': '1' };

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

async function open(context, url) {
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.goto(url);
  await page.waitForFunction(() => document.documentElement.dataset.ready === 'settings-integrations', null, { timeout: 30000 });
  return { page, errors };
}

/** The ids of the cars ticked in the list. */
const ticked = (page) => page.$$eval('#si-cars .si-cars-list input[type="checkbox"]', (bs) => bs.filter((b) => b.checked).map((b) => b.value));

for (const pack of PACKS) {
  test(`${pack}: Cars published: every car, or the cars ticked`, { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const every = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const base = `${server.origin}/api/v1`;
      const get = async (u) => (await every.request.get(`${base}/${u}`, { headers: H })).json();
      const url = `${server.origin}/settings/integrations?conn=mqtt&car=c1`; // the broker's own page holds the panel
      const waitCars = async (want) => {
        for (let i = 0; i < 100; i++) {
          if (JSON.stringify((await get('settings/mqtt')).cars) === JSON.stringify(want)) return;
          await new Promise((r) => setTimeout(r, 100));
        }
        assert.fail(`${pack}: cars never became ${JSON.stringify(want)}`);
      };

      // the dev data: every car publishes
      {
        const { page, errors } = await open(every, url);
        assert.ok(await page.$('#si-cars'), `${pack}: the panel for an admin who sees every car`);
        assert.ok(await page.$('#si-conn .cd-config #si-cars'), `${pack}: in the settings of the broker's page`);
        assert.equal(await page.$eval('#si-cars-all', (el) => el.checked), true, `${pack}: all cars`);
        assert.equal(await page.$('#si-cars .si-cars-list'), null, `${pack}: no list while every car publishes`);
        assert.ok((await page.$eval('#si-cars', (el) => el.textContent || '')).includes('a car added later too'), `${pack}: says new cars publish`);
        // "Only the cars ticked": the list, every car ticked to start with; untick all but c1 and save
        await page.click('#si-cars-some');
        await page.waitForSelector('#si-cars .si-cars-list');
        const all = await ticked(page);
        assert.ok(all.includes('c1') && all.length > 1, `${pack}: every listed car ticked to start with: ${all}`);
        assert.ok((await page.$eval('#si-cars', (el) => el.textContent || '')).includes('not published until it is ticked'), `${pack}: says new cars wait`);
        for (const id of all.filter((c) => c !== 'c1')) await page.click(`#si-car-pub-${id}`);
        assert.deepEqual(await ticked(page), ['c1']);
        assert.equal(await page.$eval('[data-cars-count]', (el) => el.textContent), '1 car ticked.');
        await page.click('#si-cars-save');
        await waitCars(['c1']);
        await page.waitForSelector('#si-cars-save[disabled]');
        assert.deepEqual(errors, []);
        await page.close();
      }
      // read again: the list as saved
      {
        const { page, errors } = await open(every, url);
        assert.equal(await page.$eval('#si-cars-some', (el) => el.checked), true, `${pack}: the list comes back`);
        assert.deepEqual(await ticked(page), ['c1'], `${pack}: c1 alone`);
        // a change can be undone before it is saved
        await page.click('#si-car-pub-c2');
        assert.deepEqual((await ticked(page)).sort(), ['c1', 'c2']);
        await page.click('#si-cars-cancel');
        assert.deepEqual(await ticked(page), ['c1'], `${pack}: Cancel goes back to the saved list`);
        // every car again publishes more: the password is asked. Cancel saves nothing and the list stays
        await page.click('#si-cars-all');
        await page.locator('dialog[open] input[type="password"]').waitFor({ timeout: 5000 });
        await page.locator('dialog[open] button:has-text("Cancel")').click();
        await page.waitForFunction(() => !document.querySelector('dialog[open]') && document.querySelector('#si-cars-some')?.checked);
        assert.deepEqual(await ticked(page), ['c1'], `${pack}: the list stays`);
        assert.deepEqual((await get('settings/mqtt')).cars, ['c1'], `${pack}: nothing saved`);
        // a wrong password is said in the question; with the right one it is saved, and the list goes
        await page.click('#si-cars-all');
        await page.locator('dialog[open] input[type="password"]').fill('not-the-password');
        await page.locator('dialog[open] button[type="submit"]').click();
        await page.locator('dialog[open] .form-error', { hasText: 'not your password' }).waitFor({ timeout: 5000 });
        await page.locator('dialog[open] input[type="password"]').fill('sentry-mate-dev');
        await page.locator('dialog[open] button[type="submit"]').click();
        await waitCars(null);
        await page.waitForFunction(() => !document.querySelector('#si-cars .si-cars-list'));
        assert.deepEqual(errors, []);
        await page.close();
      }

      // an admin of some cars: no panel
      const made = await every.request.post(`${base}/accounts`, { headers: H,
        data: { name: 'fleet', password: 'made-up-pass-9', role: 'admin', cars: ['c1'], confirm_password: 'sentry-mate-dev' } });
      assert.equal(made.status(), 201, await made.text());
      const some = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const signed = await some.request.post(`${base}/session`, { headers: H, data: { name: 'fleet', password: 'made-up-pass-9' } });
      assert.equal(signed.status(), 200, await signed.text());
      {
        const { page, errors } = await open(some, `${server.origin}/settings/integrations?tab=details`);
        assert.equal(await page.$('#si-cars'), null, `${pack}: some cars: no panel`);
        assert.deepEqual(errors, []);
        await page.close();
      }
      await some.close();
      await every.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  });
}
