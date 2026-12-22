// The first paint on a slow line, on the dev API server: index.html draws the phone's top bar and dock itself, with first.css
// alone, while app.css and the scripts are held back.
//   - a phone upright and on its side, light and dark, at several interface sizes, in Chromium, WebKit and Firefox: the bars
//     are painted without app.css (not asked of Firefox, which may wait for every style sheet it has met); they stay where
//     and as they are once app.css is in, and once core/frame.js has built the real ones, which hold the same parts;
//   - a computer, a browser not known to be signed in, and the sign-in page show none of it, and the frame's boxes stay;
//   - every page's own style sheet stands behind app.css, whether boot.js or the router asked for it, and the chart
//     library's stands before it.
// Run: node --test ui/tools/first-paint.test.js. Skipped when Playwright is not installed; so is a browser that is not.
'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { spawn } = require('child_process');

const UI_DIR = path.dirname(__dirname);
let playwright = null;
try { playwright = require('playwright'); } catch { /* not installed: skip */ }
const OPTS = { skip: !playwright && 'Playwright is not installed', timeout: 420000 };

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

const hold = async (page, pathname) => {
  let letGo;
  const gate = new Promise((r) => { letGo = r; });
  await page.route((u) => u.pathname === pathname, async (route) => { await gate; await route.continue(); });
  return letGo;
};
const readyAs = (page, id) => page.waitForFunction((want) => document.documentElement.dataset.ready === want, id, { timeout: 30000 });
const appIn = (page) => page.waitForFunction(() => !!document.querySelector('link[href$="/app.css"]')?.sheet, null, { timeout: 15000 });

/** Puts window.__bars() in the page: what the two bars hold, and where and how each part is drawn. */
function install() {
  // what a phone hides, what comes with the page (the period picker), and the filler of index.html's period bar
  const left = (e) => e.hidden || e.matches('.menu-btn, .crumbs, .clock, .period') || (!e.getAttribute('class') && !e.childNodes.length);
  const classes = (e) => (e.getAttribute('class') || '').split(/\s+/).filter((c) => c && c !== 'frame-first').sort().join(' ');
  const parts = (e) => (e.localName === 'svg' ? [classes(e), e.innerHTML]
    : [classes(e), ...[...e.childNodes].map((n) => (n.nodeType === 3 ? n.data.trim() : n.nodeType === 1 && !left(n) ? parts(n) : null)).filter((x) => x)]);
  const DRAWN = ['#topbar', '#view', '#dock', '.top-car', '.top-car .car-switch-dot', '.car-switch-name', '.car-switch-sub', '.top-car-chev',
    '.freshness', '.freshness-late', '.top-acct', '.top-acct .avatar', '.dock-period', '.tabbar', '.tab', '.tab .ico', '.tab-label'];
  const STYLE = ['display', 'color', 'backgroundColor', 'backgroundImage', 'borderTopWidth', 'borderTopColor', 'borderBottomWidth', 'borderRadius', 'boxShadow', 'fontFamily', 'fontSize', 'fontWeight', 'lineHeight', 'letterSpacing', 'strokeWidth'];
  window.__bars = () => ({
    parts: [parts(document.getElementById('topbar')), parts(document.getElementById('dock'))],
    drawn: DRAWN.map((s) => [s, [...document.querySelectorAll(s)].filter((e) => !e.closest('#sidebar, [hidden]')).map((e) => {
      const r = e.getBoundingClientRect(), cs = getComputedStyle(e);
      return { box: [r.left, r.top, r.width, r.height], style: STYLE.map((k) => `${k}: ${cs[k]}`) };
    })]),
  });
}

function same(was, now, when) {
  assert.deepEqual(now.parts, was.parts, `${when}: the same parts`);
  for (const [i, [sel, list]] of was.drawn.entries()) {
    const other = now.drawn[i][1];
    assert.equal(other.length, list.length, `${when}: ${sel}`);
    list.forEach((e, n) => {
      e.box.forEach((v, k) => assert.ok(Math.abs(v - other[n].box[k]) <= 0.5, `${when}: ${sel} ${n + 1} was at ${e.box.join(' ')} and is at ${other[n].box.join(' ')}`));
      assert.deepEqual(other[n].style, e.style, `${when}: ${sel} ${n + 1}`);
    });
  }
}

const PHONES = [
  // [width, height, interface size on this device, theme, address, its page, the layout]
  [390, 844, null, 'dark', '/cars/c1/drives', 'drives', 'tall'],
  [390, 844, 125, 'light', '/cars/c1/drives', 'drives', 'tall'],
  [360, 740, 110, 'dark', '/', 'fleet', 'tall'], // (no period; under 400 px the tabs are as wide as their names)
  [844, 390, null, 'light', '/cars/c1/drives', 'drives', 'short'],
  [844, 390, 90, 'dark', '/cars/c1/drives', 'drives', 'short'],
];

test('a phone\'s bars are painted before app.css and the scripts, and stay as they are', OPTS, async (t) => {
  const server = await devServer();
  try {
    for (const engine of ['chromium', 'webkit', 'firefox']) {
      let browser;
      try { browser = await playwright[engine].launch(); } catch (e) {
        if (engine === 'chromium' || !/Executable doesn't exist|missing dependencies/.test(e.message)) throw e;
        await t.test(engine, { skip: `${engine} is not installed` }, () => {});
        continue;
      }
      try {
        for (const [width, height, size, theme, address, id, layout] of PHONES) {
          await t.test(`${engine}, ${width}x${height}, ${size ?? 100} %, ${theme}`, async () => {
            const context = await browser.newContext({ viewport: { width, height }, screen: { width, height }, serviceWorkers: 'block', deviceScaleFactor: 2,
              ...(engine === 'firefox' ? {} : { isMobile: true, hasTouch: true }) });
            await context.addInitScript(([n, look]) => {
              try {
                localStorage.setItem('sentrymate.signed-in', '1');
                localStorage.setItem('sentrymate.theme', JSON.stringify(look));
                if (n) localStorage.setItem('sentrymate.device-size', JSON.stringify(n));
              } catch { /* a frame without storage */ }
            }, [size, theme]);
            const page = await context.newPage();
            const errors = [];
            page.on('pageerror', (e) => errors.push(e.message));
            const letSheet = await hold(page, '/app.css'), letScript = await hold(page, '/core/app.js');
            await page.goto(server.origin + address, { waitUntil: 'commit' });
            await page.waitForFunction(() => !!document.querySelector('link[href$="/first.css"]')?.sheet && !!document.querySelector('#dock .tab--menu'), null, { timeout: 15000, polling: 50 });
            assert.equal(await page.evaluate(() => document.documentElement.dataset.phone), layout);
            await page.evaluate(install);
            const faces = () => page.evaluate(async () => { for (const w of [400, 500, 600]) await document.fonts.load(`${w} 1em "SM Inter"`); });
            let before = null;
            if (engine !== 'firefox') {
              await page.waitForFunction(() => performance.getEntriesByName('first-contentful-paint').length > 0, null, { timeout: 15000, polling: 50 });
              await faces();
              before = await page.evaluate(() => window.__bars());
              assert.equal(await page.evaluate(() => !!document.querySelector('link[href$="/app.css"]')?.sheet), false, 'app.css is still on its way');
              const tabs = before.drawn.find(([s]) => s === '.tab')[1];
              assert.equal(tabs.length, 5);
              assert.equal(await page.evaluate(() => getComputedStyle(document.querySelector('.freshness-late')).visibility), 'hidden', 'no "not connected" sign before anything tried to connect');
              for (const x of tabs) assert.ok(x.box[2] > 40 && x.box[3] >= 40 && x.box[1] + x.box[3] <= height + 0.5, `a tab at ${x.box.join(' ')}`);
            }
            letSheet();
            await appIn(page);
            await faces();
            const styled = await page.evaluate(() => window.__bars());
            if (before) same(before, styled, 'app.css came in');
            // the moment the frame is built, before anything of the account or the car is in it
            await page.evaluate(() => {
              window.__built = new Promise((resolve) => {
                new MutationObserver((_, o) => { o.disconnect(); resolve(window.__bars()); }).observe(document.getElementById('dock'), { childList: true });
              });
            });
            letScript();
            const built = await page.evaluate(() => window.__built);
            same(styled, built, 'the frame was built');
            await readyAs(page, id);
            assert.equal(await page.locator('.frame-first').count(), 0);
            assert.deepEqual(errors, []);
            await context.close();
          });
        }
      } finally { await browser.close(); }
    }
  } finally { await server.stop(); }
});

test('a computer, a browser not known to be signed in and the sign-in page show no made-up bars', OPTS, async (t) => {
  const server = await devServer();
  const browser = await playwright.chromium.launch();
  try {
    const phone = { width: 390, height: 844 };
    for (const [name, viewport, address, note, boxes] of [
      ['a computer', { width: 1440, height: 900 }, '/cars/c1/drives', true, { topbar: true, sidebar: true, dock: false }],
      ['a narrow computer window', { width: 1100, height: 900 }, '/cars/c1/drives', true, { topbar: true, sidebar: true, dock: false }],
      ['a wide screen', { width: 1920, height: 1080 }, '/cars/c1/drives', true, { topbar: true, sidebar: true, dock: false }],
      ['a phone without the note', phone, '/cars/c1/drives', false, { topbar: true, sidebar: false, dock: true }],
      ['the sign-in page', phone, '/sign-in', true, { topbar: false, sidebar: false, dock: false }],
    ]) {
      await t.test(name, async () => {
        const context = await browser.newContext({ viewport, screen: viewport, serviceWorkers: 'block' });
        if (note) await context.addInitScript(() => { try { localStorage.setItem('sentrymate.signed-in', '1'); } catch { /* a frame without storage */ } });
        const page = await context.newPage();
        const letSheet = await hold(page, '/app.css'), letScript = await hold(page, '/core/app.js');
        await page.goto(server.origin + address, { waitUntil: 'commit' });
        await page.waitForFunction(() => !!document.querySelector('link[href$="/first.css"]')?.sheet && !!document.querySelector('#dock .tab--menu'), null, { timeout: 15000, polling: 50 });
        const look = () => page.evaluate(() => {
          const box = (id) => { const r = document.getElementById(id).getBoundingClientRect(); return [r.left, r.top, r.width, r.height].map((v) => Math.round(v * 10) / 10); };
          return {
            made: [...document.querySelectorAll('.frame-first')].filter((e) => e.getClientRects().length).length,
            shown: Object.fromEntries(['topbar', 'sidebar', 'dock'].map((id) => [id, getComputedStyle(document.getElementById(id)).display !== 'none'])),
            boxes: ['topbar', 'sidebar', 'view', 'dock'].map((id) => [id, ...box(id)]),
          };
        });
        const before = await look();
        assert.equal(before.made, 0);
        assert.deepEqual(before.shown, boxes);
        letSheet();
        await appIn(page);
        assert.deepEqual(await look(), before, 'app.css moves nothing');
        letScript();
        await page.waitForFunction(() => document.documentElement.dataset.ready, null, { timeout: 30000 });
        await context.close();
      });
    }
  } finally { await browser.close(); await server.stop(); }
});

test('a page\'s own style sheet stands behind app.css, whoever asked for it', OPTS, async () => {
  const server = await devServer();
  const browser = await playwright.chromium.launch();
  try {
    const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, serviceWorkers: 'block' });
    const page = await context.newPage();
    const order = () => page.evaluate(() => {
      const all = [...document.querySelectorAll('link[rel="stylesheet"]')], app = all.findIndex((l) => l.href.endsWith('/app.css'));
      return { before: all.slice(0, app).map((l) => l.dataset.pageCss ?? new URL(l.href).pathname.split('/').pop()), behind: all.slice(app + 1).map((l) => l.dataset.pageCss ?? l.href) };
    });
    const letScript = await hold(page, '/core/app.js');
    await page.goto(`${server.origin}/cars/c1/battery`, { waitUntil: 'commit' });
    await page.waitForFunction(() => document.querySelector('link[data-page-css="battery"]'), null, { timeout: 15000 });
    assert.deepEqual(await order(), { before: ['first.css'], behind: ['battery'] }, 'asked for by boot.js');
    letScript();
    await readyAs(page, 'battery');
    await page.evaluate(() => {
      delete document.documentElement.dataset.ready;
      history.pushState(null, '', '/settings/display');
      window.dispatchEvent(new PopStateEvent('popstate', { state: null }));
    });
    await readyAs(page, 'settings-display');
    const { before, behind } = await order();
    assert.ok(behind.includes('battery') && behind.includes('settings-display'), 'asked for by the router');
    assert.ok(behind.every((id) => !/[/:]/.test(id)), `page sheets alone: ${behind}`);
    assert.deepEqual(before.at(-1), 'first.css');
    assert.ok(before.includes('uPlot.min.css'), 'the chart library\'s is before the pack\'s');
    assert.equal(await page.evaluate(() => [...document.querySelectorAll('link[data-page-css]')].filter((l) => l.media === 'all').map((l) => l.dataset.pageCss).join()), 'settings-display');
    await context.close();
  } finally { await browser.close(); await server.stop(); }
});
