// Settings: Integrations, a connection's own view (?conn=<id>): the "Clear counters" button, in Chromium on the dev API
// server (Instrument; the others are archived). An admin who sees every car has it on any connection; Cancel sends
// nothing; Clear counters (after the dialog) starts that connection's tries, errors and hourly counts again from now
// (nothing else changes: other rows, the problems), says so, and is in the audit log against the connection and its car.
// An admin of some cars has it on their own CAN Bridge only: not on another car's bridge (the page shows no such row),
// and the server answers 404 to another car's and to a row they are not told of.
// Run: node --test ui/tools/connections-clear.test.js. `PACKS=a,b` runs only those. Skipped when Playwright is not
// installed.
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

const overview = async (ctx, base) => (await ctx.request.get(`${base}/integrations/overview`, { headers: H })).json();
const conn = (o, id) => o.connections.find((c) => c.id === id);

for (const pack of PACKS) {
  test(`${pack}: Clear counters on a connection's own view starts its counters again, with a dialog, audited`, { skip: !playwright && 'Playwright is not installed', timeout: 240000 }, async () => {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack);
    try {
      const every = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const base = `${server.origin}/api/v1`;
      const before = await overview(every, base);
      assert.ok(conn(before, 'smo:c1').week.count > 0, `${pack}: the bridge of c1 has counters to clear`);
      assert.ok(conn(before, 'mqtt').week.count > 0);

      const { page, errors } = await open(every, `${server.origin}/settings/integrations?conn=smo:c1`);
      await page.waitForSelector('#cd-clear:not([hidden])', { timeout: 20000 });

      // Cancel: nothing is sent
      await page.click('#cd-clear');
      await page.waitForSelector('dialog[open]');
      assert.match(await page.$eval('dialog[open]', (n) => n.textContent || ''), /start again from now/);
      assert.match(await page.$eval('dialog[open]', (n) => n.textContent || ''), /Logs.*problems listed stay/);
      await page.click('dialog[open] button:has-text("Cancel")');
      await page.waitForFunction(() => !document.querySelector('dialog[open]'));
      assert.equal(conn(await overview(every, base), 'smo:c1').week.count, conn(before, 'smo:c1').week.count, `${pack}: cancelled: counters as they were`);

      // Clear counters: the dialog's own button
      await page.click('#cd-clear');
      await page.waitForSelector('dialog[open]');
      await page.click('dialog[open] button:has-text("Clear counters")');
      await page.waitForFunction(() => !document.querySelector('dialog[open]'));
      await page.waitForSelector('text=start again from now');
      const after = await overview(every, base);
      const c1 = conn(after, 'smo:c1');
      assert.deepEqual([c1.day.count, c1.week.count, c1.today.count, c1.hourly.reduce((n, h) => n + h.count + h.errors, 0)], [0, 0, 0, 0], `${pack}: cleared`);
      for (const c of before.connections) if (c.id !== 'smo:c1') assert.deepEqual(conn(after, c.id), c, `${pack}: ${c.id} as it was`);
      assert.deepEqual(after.problems, before.problems, `${pack}: the problems stay`);
      assert.equal(await page.$eval('#cd-clear', (b) => b.getAttribute('aria-disabled')), null, `${pack}: the button works again`);
      assert.deepEqual(errors, []);

      // the audit log has it, against the connection and its car
      const log = await (await every.request.get(`${base}/audit?limit=20&group=integrations`, { headers: H })).json();
      const row = log.items.find((i) => i.action === 'connection-counters-cleared' && i.target === 'connection:smo:c1');
      assert.ok(row, `${pack}: ${JSON.stringify(log.items.slice(0, 3))}`);
      assert.equal(row.car, 'c1');
      await page.close();

      // a connection of no car: the same button, in its Activity (its settings are on its page: the counts it clears
      // are folded away with what came in)
      const { page: p2, errors: e2 } = await open(every, `${server.origin}/settings/integrations?conn=mqtt`);
      assert.equal(await p2.$('#si-conn .cd-head #cd-clear'), null, `${pack}: not in the head of a page with its settings`);
      await p2.click('#si-conn .cd-activity > summary');
      await p2.waitForSelector('.cd-activity #cd-clear:not([hidden])', { timeout: 20000 });
      await p2.click('#cd-clear');
      await p2.waitForSelector('dialog[open]');
      await p2.click('dialog[open] button:has-text("Clear counters")');
      await p2.waitForSelector('text=start again from now');
      assert.equal(conn(await overview(every, base), 'mqtt').week.count, 0);
      assert.deepEqual(e2, []);
      await p2.close();

      // an admin of some cars: their own bridge only
      const made = await every.request.post(`${base}/accounts`, { headers: H,
        data: { name: 'fleet', password: 'made-up-pass-9', role: 'admin', cars: ['c2'], confirm_password: 'sentry-mate-dev' } });
      assert.equal(made.status(), 201, await made.text());
      const some = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const signed = await some.request.post(`${base}/session`, { headers: H, data: { name: 'fleet', password: 'made-up-pass-9' } });
      assert.equal(signed.status(), 200, await signed.text());
      {
        const { page: mine, errors: e3 } = await open(some, `${server.origin}/settings/integrations?conn=smo:c2`);
        await mine.waitForSelector('#cd-clear:not([hidden])', { timeout: 20000 });
        await mine.click('#cd-clear');
        await mine.waitForSelector('dialog[open]');
        await mine.click('dialog[open] button:has-text("Clear counters")');
        await mine.waitForSelector('text=start again from now');
        assert.equal(conn(await overview(every, base), 'smo:c2').week.count, 0);
        assert.deepEqual(e3, []);
        await mine.close();
        // another car's bridge: no row for them, so no button
        const { page: other } = await open(some, `${server.origin}/settings/integrations?conn=smo:c1`);
        await other.waitForTimeout(1500);
        assert.equal(await other.$('#cd-clear:not([hidden])'), null, `${pack}: no button on a bridge they do not see`);
        await other.close();
        // and the server refuses it as a row that does not exist (the release check, which they see: 403)
        const refuse = async (id) => some.request.post(`${base}/integrations/overview/${id}/clear`, { headers: H });
        for (const id of ['smo:c1', 'tesla:ta1', 'mqtt']) {
          const r = await refuse(id);
          assert.equal(r.status(), 404, `${pack}: ${id}: ${await r.text()}`);
          assert.equal((await r.json()).error.code, 'no_such_connection');
        }
        const rel = await refuse('release_check');
        assert.equal(rel.status(), 403);
        // nothing changed for the rows they were refused
        assert.equal(conn(await overview(every, base), 'smo:c3').week.count, conn(before, 'smo:c3').week.count);
      }
    } finally {
      await browser.close();
      await server.stop();
    }
  });
}
