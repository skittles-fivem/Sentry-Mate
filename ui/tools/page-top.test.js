// A new page opens at its top, and Back brings the page left back to where it was scrolled, in Chromium on the dev API
// server: scrolled to the end of a long page (the car's Overview, the Logbook), a click on a link of the menu opens the
// next page at its top with its heading in view (not an empty window far below the page, with room kept under the page
// before it), and Back puts the reader where they were once the page is tall enough. Desktop and phone sizes.
// Also: Back after a live refresh of the page left, Back to a page after its own #section link, Prev / Next drive, and an
// error page opened from the end of a long page each open or return at the right place.
// And a list "Show more" was pressed on (Drives, Charges, Timeline) comes back as long, in the order picked and with the row
// that was opened where it was, from one read; the next press asks for one page again, and a link opens it anew. Charges
// built again live keeps its rows.
// `PACKS=a,b` runs only those. Run: node --test ui/tools/page-top.test.js. Skipped when Playwright is not installed.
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

const ONLY = process.env.PACKS ? new Set(process.env.PACKS.split(',')) : null;
const BUILT_ON_INSTRUMENT = BUILTIN_PACKS.filter((p) => p === 'instrument' && (!ONLY || ONLY.has(p)));
const SKIP = !playwright && 'Playwright is not installed';

function devServer(pack, extra = []) {
  return new Promise((resolve, reject) => {
    const child = spawn('python3', [path.join(UI_DIR, 'devserver', 'serve.py'), '--pack', path.join(UI_DIR, 'packs', pack),
      '--port', '0', '--freeze-clock', ...extra], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'pipe'] });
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

const ready = (page, id) => page.waitForFunction((id) => document.documentElement.dataset.ready === id, id, { timeout: 30000 });
const scrollY = (page) => page.evaluate(() => Math.round(window.scrollY));
const toEnd = async (page) => { await page.evaluate(() => window.scrollTo(0, document.documentElement.scrollHeight)); await page.waitForTimeout(300); };

async function headingInView(page) {
  return page.evaluate(() => {
    const h1 = document.querySelector('main h1');
    if (!h1) return { found: false };
    const r = h1.getBoundingClientRect();
    return { found: true, top: r.top, bottom: r.bottom, high: window.innerHeight };
  });
}

for (const pack of BUILT_ON_INSTRUMENT) {
  // the phone's dock has no Logbook tab: it goes Overview -> Drives -> Charges
  for (const [name, viewport, route] of [['desktop', { width: 1440, height: 900 }, ['logbook', 'drives']], ['phone', { width: 390, height: 844 }, ['drives', 'charges']]]) {
    test(`${pack}: ${name}: a page opened from the end of a long page starts at its top, and Back restores the place`, { skip: SKIP, timeout: 240000 }, async () => {
      const browser = await playwright.chromium.launch();
      const server = await devServer(pack);
      try {
        const context = await browser.newContext({ viewport });
        await context.route(/^https?:\/\/(?!127\.0\.0\.1)/, (r) => r.fulfill({ status: 200, contentType: 'image/png',
          body: Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==', 'base64') }));
        const page = await context.newPage();
        const errors = [];
        page.on('pageerror', (e) => errors.push(e.message));
        await page.goto(`${server.origin}/cars/c1`);
        await ready(page, 'car');

        // Overview -> a long page, then on to another: each time from the end of the page
        let from = 'car';
        for (const to of route) {
          const id = to;
          await toEnd(page);
          const before = await scrollY(page);
          assert.ok(before > 200, `${name}: the ${from} page is long enough to scroll (${before})`);
          await page.locator(`a[href^="/cars/c1/${to}"]:not([href^="/cars/c1/${to}/"])`).filter({ visible: true }).first().click();
          await ready(page, id);
          await page.waitForTimeout(600);
          assert.equal(await scrollY(page), 0, `${name}: ${to} opens at the top`);
          const h1 = await headingInView(page);
          assert.ok(h1.found && h1.top >= 0 && h1.bottom <= h1.high, `${name}: the heading of ${to} is on screen: ${JSON.stringify(h1)}`);
          const left = await page.evaluate(() => ({ pad: document.querySelectorAll('[data-scroll-pad]').length, tall: document.documentElement.scrollHeight, view: window.innerHeight }));
          assert.equal(left.pad, 0, `${name}: no room is kept under ${to} for the page before`);
          await page.evaluate(() => window.scrollTo(0, 120));
          assert.ok((await scrollY(page)) > 0 || left.tall <= left.view, `${name}: ${to} can be scrolled`);
          await page.evaluate(() => window.scrollTo(0, 0));
          from = to;
        }

        // Back twice: the Logbook, then the Overview at the place it was left (or, at least, on screen and scrollable)
        await page.goBack();
        await ready(page, route[0]);
        await page.goBack();
        await ready(page, 'car');
        await page.waitForFunction(() => window.scrollY > 100, null, { timeout: 8000 });
        const back = await scrollY(page);
        const end = await page.evaluate(() => Math.round(document.documentElement.scrollHeight - window.innerHeight));
        assert.ok(Math.abs(back - end) <= 40, `${name}: Back restores the Overview near its end (${back} of ${end})`);
        const shown = await page.evaluate(() => document.elementFromPoint(window.innerWidth / 2, window.innerHeight / 2)?.closest('main') != null);
        assert.ok(shown, `${name}: content is on screen after Back`);
        assert.doesNotMatch(await page.evaluate(() => `${getComputedStyle(document.body).overflowY} ${getComputedStyle(document.documentElement).overflowY}`), /hidden|clip/, `${name}: the window is not locked`);

        assert.deepEqual(errors, []);
        await context.close();
      } finally {
        await server.stop();
        await browser.close();
      }
    });
  }

  const VIEWPORTS = [['desktop', { width: 1440, height: 900 }], ['phone', { width: 390, height: 844 }]];

  /** Runs fn(page, origin, context) in a fresh browser with the dev server (extra: its arguments). */
  async function session(viewport, extra, fn) {
    const browser = await playwright.chromium.launch();
    const server = await devServer(pack, extra);
    try {
      const context = await browser.newContext({ viewport });
      await context.route(/^https?:\/\/(?!127\.0\.0\.1)/, (r) => r.fulfill({ status: 200, contentType: 'image/png',
        body: Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==', 'base64') }));
      const page = await context.newPage();
      const errors = [];
      page.on('pageerror', (e) => errors.push(e.message));
      await fn(page, server.origin, context);
      assert.deepEqual(errors, []);
      await context.close();
    } finally {
      await server.stop();
      await browser.close();
    }
  }
  const nearEnd = (page) => page.evaluate(() => Math.round(document.documentElement.scrollHeight - window.innerHeight));
  const atTop = async (page, what) => {
    assert.equal(await scrollY(page), 0, `${what} opens at the top`);
    const h1 = await headingInView(page);
    assert.ok(h1.found && h1.top >= 0 && h1.bottom <= h1.high, `the heading of ${what} is on screen: ${JSON.stringify(h1)}`);
    assert.equal(await page.evaluate(() => document.querySelectorAll('[data-scroll-pad]').length), 0, `no room is kept under ${what}`);
  };

  for (const [name, viewport] of VIEWPORTS) {
    test(`${pack}: ${name}: Back after the page was built again live puts the reader where they were last`, { skip: SKIP, timeout: 240000 }, async () => {
      // a `rows` event every 2 s: the Charges page builds itself again in place (the page's children are swapped)
      await session(viewport, ['--rows-every-s', '2'], async (page, origin) => {
        await page.goto(`${origin}/cars/c1/charges`);
        await ready(page, 'charges');
        await page.evaluate(() => { window.__old = document.querySelector('#view').firstElementChild; window.scrollTo(0, 300); });
        await page.waitForFunction(() => document.querySelector('#view').firstElementChild !== window.__old, null, { timeout: 30000 });
        // after the live refresh: scrolled on, then on to another page
        await toEnd(page);
        const end = await nearEnd(page);
        assert.ok(end > 700, `${name}: Charges is long enough (${end})`);
        await page.locator('a[href^="/cars/c1/drives"]').filter({ visible: true }).first().click();
        await ready(page, 'drives');
        await page.goBack();
        await ready(page, 'charges');
        await page.waitForFunction(() => window.scrollY > 450, null, { timeout: 8000 }).catch(() => {});
        await page.waitForTimeout(700);
        const back = await scrollY(page);
        assert.ok(back > 450 && Math.abs(back - (await nearEnd(page))) <= 80, `${name}: Back restores Charges where it was left after the refresh, not where it was before it (${back} of ${await nearEnd(page)})`);
      });
    });

    for (const from of [60, 0]) test(`${pack}: ${name}: Back from a page's own #section returns to where the page was (left at ${from})`, { skip: SKIP, timeout: 240000 }, async () => {
      await session(viewport, [], async (page, origin) => {
        await page.goto(`${origin}/help`);
        await ready(page, 'help');
        await page.evaluate((y) => window.scrollTo(0, y), from);
        await page.waitForTimeout(300);
        const y0 = await scrollY(page);
        // the page's own link to its Questions and answers (clicked without scrolling to it first)
        if (!(await page.locator('a[href="#qa"]').count())) await page.evaluate(() => { const a = document.createElement('a'); a.href = '#qa'; a.textContent = 'qa'; document.querySelector('main').append(a); });
        await page.locator('a[href="#qa"]').first().evaluate((el) => el.click());
        await page.waitForFunction((y) => window.scrollY > y + 100, y0, { timeout: 8000 });
        assert.equal(await page.evaluate(() => location.hash), '#qa');
        await page.goBack();
        await page.waitForFunction(() => !location.hash, null, { timeout: 8000 });
        await page.waitForFunction((y) => Math.abs(window.scrollY - y) <= 40, y0, { timeout: 8000 })
          .catch(async () => assert.fail(`${name}: Back to /help leaves the reader at ${await scrollY(page)}, not at ${y0}`));
      });
    });

    test(`${pack}: ${name}: Previous and Next drive open at the top`, { skip: SKIP, timeout: 240000 }, async () => {
      await session(viewport, [], async (page, origin, context) => {
        const drive = (await (await context.request.get(`${origin}/api/v1/cars/c1/drives?limit=3`)).json()).items[1].id;
        await page.goto(`${origin}/cars/c1/drives/${drive}`);
        await ready(page, 'drive');
        for (const label of ['Previous drive', 'Next drive']) {
          await page.waitForTimeout(500);
          await toEnd(page);
          const before = await scrollY(page);
          assert.ok(before > 100, `${name}: the drive page is long enough to scroll (${before})`);
          const url = page.url();
          await page.locator(`a[aria-label="${label}"]`).first().evaluate((el) => el.click());
          await page.waitForFunction((u) => location.href !== u, url, { timeout: 8000 });
          await ready(page, 'drive');
          await page.waitForTimeout(600);
          await atTop(page, `${name}: ${label}`);
        }
      });
    });

    test(`${pack}: ${name}: an error page opened from the end of a long page starts at its top`, { skip: SKIP, timeout: 240000 }, async () => {
      await session(viewport, [], async (page, origin) => {
        await page.goto(`${origin}/cars/c1`);
        await ready(page, 'car');
        await toEnd(page);
        assert.ok((await scrollY(page)) > 200, `${name}: the Overview is long enough to scroll`);
        // an address no page answers (reached as Back reaches one): "not found" is shown before any skeleton is
        await page.evaluate(() => { history.pushState(null, '', '/there-is-no-page-here'); window.dispatchEvent(new PopStateEvent('popstate')); });
        await page.waitForFunction(() => /no page at this address/i.test(document.body.innerText), null, { timeout: 15000 });
        await page.waitForTimeout(600);
        assert.equal(await scrollY(page), 0, `${name}: the error page is at the top`);
        assert.equal(await page.evaluate(() => document.querySelectorAll('[data-scroll-pad]').length), 0, `${name}: no room is kept under the error page`);
        const shown = await page.evaluate(() => { const r = document.querySelector('main')?.getBoundingClientRect(); return !!r && r.top < window.innerHeight && r.bottom > 0; });
        assert.ok(shown, `${name}: the error page is on screen`);
      });
    });

    /* ---------- a long list comes back as long as it was, in the reader's order */
    const LISTS = [
      { id: 'drives', item: 'drive', page: 25, rows: '.drives-table tbody tr[data-href]', link: 'a.main', more: '.drives-table .tbl-foot button', sort: 'distance:desc' },
      { id: 'charges', item: 'charge', page: 25, rows: '.charges-table tbody tr[data-href]', link: 'a.main', more: '.charges-table .tbl-foot button', sort: 'added:desc' },
      { id: 'timeline', item: 'drive', page: 50, rows: '.tl-rows .tl-item:not(.tl-skel)', link: '[data-kind="drive"] a.tl-kind', more: '.tl-rows .list-foot button' },
    ];
    // every row, also one whose page is not there yet (it is no link); of the page on screen alone: while a live refresh
    // builds the next one, that one's list is in the document too, outside #view
    const ALL = { drives: '#view .drives-table tbody tr:not(.tbl-skel)', charges: '#view .charges-table tbody tr:not(.tbl-skel)', timeline: '#view .tl-rows .tl-item:not(.tl-skel)' };
    const rowsOf = (page, l) => page.locator(ALL[l.id]).count();
    const rowsAre = (page, l, n) => page.waitForFunction(([sel, x]) => document.querySelectorAll(sel).length === x, [ALL[l.id], n], { timeout: 30000 });
    // the car with the longest list, and the list's address there over all its history
    const longest = async (origin, context, l) => {
      let best = null;
      for (const car of ['c1', 'c2', 'c3']) {
        const { items } = await (await context.request.get(`${origin}/api/v1/cars/${car}/${l.id}?limit=200`)).json();
        if (!best || items.length > best.n) best = { car, n: items.length };
      }
      assert.ok(best.n > l.page + 5, `a car with a list of more than one page of ${l.id} (${best.n})`);
      return { ...best, url: `/cars/${best.car}/${l.id}?preset=all` };
    };
    // the reads of the list itself (Charges reads the same path for its statistics, both for the rows with missing data:
    // those have no sort)
    const listReads = (page, l, car) => {
      const got = [];
      page.on('request', (r) => {
        const u = new URL(r.url());
        if (u.pathname === `/api/v1/cars/${car}/${l.id}` && (l.id === 'timeline' || u.searchParams.has('sort'))) got.push(u.searchParams);
      });
      return got;
    };
    // a move inside the app (page.goto would load it whole)
    const go = (page, href) => page.evaluate((to) => {
      const a = document.createElement('a');
      a.href = to; a.textContent = 'go';
      document.querySelector('main').append(a);
      a.click();
    }, href);

    for (const l of LISTS) for (const sort of [null, l.sort]) if (sort !== undefined) {
      test(`${pack}: ${name}: ${l.id}${sort ? `, ordered by ${sort}` : ''}: Back brings a list loaded on back as long, in its order and at its place`, { skip: SKIP, timeout: 240000 }, async () => {
        await session(viewport, [], async (page, origin, context) => {
          const { car, n: all, url } = await longest(origin, context, l);
          await page.goto(`${origin}${url}`);
          await ready(page, l.id);
          await rowsAre(page, l, l.page);
          if (sort) {
            const answer = page.waitForResponse((r) => { const u = new URL(r.url()); return u.pathname === `/api/v1/cars/${car}/${l.id}` && u.searchParams.get('sort') && u.searchParams.get('sort') !== 'start'; });
            // (the phone's pick list; on a wide screen it is there too, hidden, beside the header that sorts)
            await page.evaluate(([id, v]) => { const s = document.querySelector(`.${id}-table .tbl-sort-pick`); s.value = v; s.dispatchEvent(new Event('change')); }, [l.id, sort]);
            await (await answer).finished();
            await rowsAre(page, l, l.page);
          }
          for (const pages of [2, 3]) {
            await page.locator(l.more).click();
            await rowsAre(page, l, Math.min(all, pages * l.page));
          }
          const n = await rowsOf(page, l);

          // a row near the end, past the first page, in the middle of the window
          const href = await page.evaluate(([sel, link, from]) => {
            const a = [...document.querySelectorAll(sel)].slice(from).map((x) => x.querySelector(link)).find(Boolean);
            a.scrollIntoView({ block: 'center' });
            return a.getAttribute('href');
          }, [l.rows, l.link, Math.max(l.page, n - 20)]);
          // (the link of that row: its place in the window, or a press on it)
          const onRow = (press) => page.evaluate(([sel, link, to, click]) => {
            const a = [...document.querySelectorAll(sel)].map((x) => x.querySelector(link)).find((x) => x?.getAttribute('href') === to);
            if (click) a.click();
            return a ? a.getBoundingClientRect().top : null;
          }, [l.rows, l.link, href, press]);
          await page.waitForTimeout(500);
          const top = await onRow(false);
          await onRow(true);
          await ready(page, l.item);
          await page.waitForTimeout(300);

          const reads = listReads(page, l, car);
          await page.goBack();
          await ready(page, l.id);
          await page.waitForTimeout(700);
          assert.equal(await rowsOf(page, l), n, 'as many rows as were loaded');
          const now = await onRow(false);
          assert.ok(now != null && Math.abs(now - top) <= 40, `the row that was opened is where it was (${now}, not ${top})`);
          assert.equal(reads.length, 1, `one read of the list: ${reads.map(String).join(' | ')}`);
          assert.equal(reads[0].get('limit'), String(n));
          if (sort) assert.equal(await page.evaluate((id) => document.querySelector(`.${id}-table .tbl-sort-pick`).value, l.id), sort, 'in the order that was picked');

          // the list goes on by its own page, not by what it came back with
          if (all > n) {
            await page.locator(l.more).click();
            await rowsAre(page, l, Math.min(all, n + l.page));
            assert.equal(reads.length, 2);
            assert.equal(reads[1].get('limit'), String(l.page));
            assert.ok(reads[1].get('after'));
          }

          // a link to the same address is another visit: one page, newest first
          await go(page, '/help');
          await ready(page, 'help');
          reads.length = 0;
          await go(page, url);
          await ready(page, l.id);
          await rowsAre(page, l, l.page);
          // (no read at all when the first visit's own answer is still fresh: a quick run is back here within its 10 s)
          assert.ok(reads.length <= 1, `at most one read of the list: ${reads.map(String).join(' | ')}`);
          for (const q of reads) {
            assert.equal(q.get('limit'), String(l.page));
            if (l.id !== 'timeline') assert.deepEqual([q.get('sort'), q.get('dir')], ['start', 'desc']);
          }
          if (sort) assert.notEqual(await page.evaluate((id) => document.querySelector(`#view .${id}-table .tbl-sort-pick`).value, l.id), sort, 'newest first again');
        });
      });
    }

    test(`${pack}: ${name}: Charges built again live keeps the rows "Show more" brought`, { skip: SKIP, timeout: 240000 }, async () => {
      const l = LISTS[1];
      await session(viewport, ['--rows-every-s', '2'], async (page, origin, context) => {
        const { url } = await longest(origin, context, l);
        const swap = async () => {
          await page.evaluate(() => { window.__old = document.querySelector('#view').firstElementChild; });
          await page.waitForFunction(() => document.querySelector('#view').firstElementChild !== window.__old, null, { timeout: 60000 });
        };
        await page.goto(`${origin}${url}`);
        await ready(page, 'charges');
        // (a press on a page about to be replaced may be lost: pressed again)
        for (let i = 0; i < 10 && (await rowsOf(page, l)) <= l.page; i++) {
          await page.locator('#view').locator(l.more).click({ timeout: 5000 }).catch(() => {});
          await page.waitForTimeout(1000);
        }
        await swap();
        const n = await rowsOf(page, l);
        assert.ok(n > l.page, `the rows loaded are still there after the first time (${n})`);
        await swap();
        assert.equal(await rowsOf(page, l), n, 'and after the next');
      });
    });
  }
}
