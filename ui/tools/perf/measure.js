#!/usr/bin/env node
// Browser-delivery measurement for Sentry Mate's UI packs: for each pack x page, a cold load (new browser context,
// empty cache) and a warm load (the same URL again in the same page), on an emulated phone with a throttled CPU and
// network. Made-up data only (a `dev seed` data folder).
//
//   node measure.js --base https://127.0.0.1:10101 --user owner --pass 'correct horse battery staple' \
//     [--packs instrument,logbook,...] [--pages car,drives,charges,battery,settings|all] \
//     [--out results.json] [--md results.md] [--label baseline] [--timeout 90000] [--quiet 500]
//     [--desktop] [--nav] [--back [2]]
//
//   --desktop  a 1440 x 900 desktop (deviceScaleFactor 1, no touch) with no CPU or network throttling
//   --nav      after the warm load of the car page, in-app navigation to every other page of --pages (a click on the
//              pack's own link to it where there is one, else the router's history.pushState + popstate), each
//              timed from the click to the new view being ready (rows with phase "nav")
//   --back     on drives, charges and timeline over all time, last: "Show more" pressed twice (--back N: N times), a row
//              past the first page opened, then Back: when that row is where it was, the reads of the list, the rows and
//              the long tasks (rows of their own: "backs" in the JSON, a table of their own in the markdown)
//     [--device phone|laptop] [--scroll] [--no-return] [--query preset=all]
//
// After the cold and the warm load (and --nav) each page is loaded once more with the site's service worker stopped
// just before (phase "return"): a person coming back after a while, when the browser has long stopped the idle worker,
// so its memory is empty and it starts again before it answers anything. Waiting would not do: a browser does not stop
// a worker a debugger is attached to, and throttleWorkers() attaches one. --no-return leaves these loads out.
//
// --device laptop: 1440 x 900 at 1x, no touch, CPU 2x slower (a mid laptop), no network throttling unless --latency
// is given (a server on the home network). --scroll: after each load, the list on the page (the box holding its first
// row, else the page) is scrolled 60 px a frame for 180 frames; frames per second and slow frames are reported.
// rows ms: when the page's first list row (a drive link in a table body, a Pebble .lb-row, or a [data-vl-row]) was
// first painted (the frame after it was in the document), in the page's clock; list ms: the same, counted from the
// start of the page's first request for its list (the API path ending in /<page>, e.g. /cars/c1/logbook); dom rows:
// list rows in the document at the end.
//
// Conditions (stated in the output too):
//   CPU      Emulation.setCPUThrottlingRate { rate: 4 }
//   network  Network.emulateNetworkConditions { latency: 150 ms, download 1.6 Mbit/s * 0.9 = 180000 B/s,
//            upload 750 kbit/s * 0.9 = 84375 B/s } (Lighthouse's mobile "slow 4G / fast 3G" figures)
//            on the page and on the site's service worker too: the page's own throttling leaves a request the worker
//            answers alone, so without it the worker's network reads (every API read once it controls the page: warm
//            loads and navigations) took no round trip at all (--no-sw-throttle: as before, for comparison)
//   device   390 x 844 CSS px, deviceScaleFactor 3, isMobile, hasTouch
//
// Time to usable (ms after navigation start, in the page's own clock):
//   the later of (a) the moment the page's main view (#view, else #main, else <main>) last became "ready" — it
//   has content (an element child and some text), no aria-busy="true" on it or inside it, and no loading
//   placeholder inside it (.loading, .page--loading, .lb-loading, .loading-grid, .loading-head, .skeleton,
//   [class*="skeleton"]) — and (b) the last responseEnd of any resource except /api/v1/events (the SSE stream);
//   the run waits until the view is ready and the network (CDP, excluding /api/v1/events) has had no request in
//   flight for --quiet ms (500 by default). All counts (bytes, requests, duplicates, long tasks) are taken over
//   the load up to that settle point.
// view_ready_ms is (a) alone. page_ms is the later of (a) and the last answer to anything asked for before (a): what the
// page itself waited for. ttu_ms also counts what is loaded in the background afterwards (the other sections' modules
// from 2 s on), so it says how long the line is busy, not when a person can use the page; after_ready is how many
// resources of the page (not the service worker's own requests) that was. Compare runs on all of them.
//
// Whole-page snaps (core/snap.js snapAll(), its performance measures sm-snap; null or 0 for a pack or a build without them):
// snaps is how many ran in the load, snap_ready_ms the last that began before <html data-ready> was seen (it runs in the
// task that sets it, as the page is put in place), snap_max_ms the longest,
// snap_total_ms all of them, snap_list each with when it started; fonts_at_ready is document.fonts.status when the view
// was ready. --query is put behind the address of every page loaded (--query preset=all: over all time).
'use strict';
const { chromium } = require('playwright');
const fs = require('fs');
const os = require('os');
const path = require('path');

const args = (() => {
  const a = {};
  const v = process.argv.slice(2);
  for (let i = 0; i < v.length; i++) {
    if (v[i].startsWith('--')) {
      const k = v[i].slice(2);
      const nx = v[i + 1];
      if (nx === undefined || nx.startsWith('--')) a[k] = true; else { a[k] = nx; i++; }
    }
  }
  return a;
})();

const BASE = (args.base || 'https://127.0.0.1:10101').replace(/\/$/, '');
const USER = args.user || 'owner';
const PASS = args.pass || process.env.SM_PASS || 'correct horse battery staple';
const PACKS = args.packs ? args.packs.split(',') : [...require('../builtin-packs').BUILTIN_PACKS];
const { PATHS } = require('./pages');
const PAGES = args.pages === 'all' ? Object.keys(PATHS)
  : (args.pages || 'car,drives,drive,charges,battery,statistics,settings,settings-integrations').split(',');
const UNKNOWN = PAGES.filter((p) => !Object.hasOwn(PATHS, p));
if (UNKNOWN.length) { console.error(`no such page: ${UNKNOWN.join(', ')} (there are ${Object.keys(PATHS).join(', ')})`); process.exit(2); }
const TIMEOUT = Number(args.timeout || 90000);
const QUIET = Number(args.quiet || 500);
const LABEL = args.label || 'run';
const OUT = args.out || 'perf-results.json';
const MD = args.md || OUT.replace(/\.json$/, '') + '.md';

const LAPTOP = args.device === 'laptop';
const NET = { offline: false, latency: Number(args.latency || 150), downloadThroughput: Math.round(1.6e6 * 0.9 / 8), uploadThroughput: Math.round(750e3 * 0.9 / 8) };
const CPU = Number(args.cpu || (LAPTOP ? 2 : 4));
const DESKTOP = !!args.desktop;
if (DESKTOP) args['no-throttle'] = true;
const THROTTLE_NET = !LAPTOP || args.latency != null;
const DEVICE = DESKTOP || LAPTOP ? { viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1, isMobile: false, hasTouch: false }
  : { viewport: { width: 390, height: 844 }, deviceScaleFactor: 3, isMobile: true, hasTouch: true,
    userAgent: 'Mozilla/5.0 (Linux; Android 13; Phone) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0 Mobile Safari/537.36' };

const ROW_SELECTOR = '[data-vl-row], tbody a[href*="/drives/"], .lb-row';
const READY_SELECTOR_BLOCKERS = '[aria-busy="true"], .loading, .page--loading, .lb-loading, .loading-grid, .loading-head, .skeleton, [class*="skeleton"]';

// runs in every document before its scripts: long tasks, a resource buffer big enough, and the "view ready" clock
const INIT = `(() => {
  try { performance.setResourceTimingBufferSize(100000); } catch (e) {}
  const lt = { count: 0, total: 0, max: 0 };
  window.__perf = { lt, snaps: [], readyAt: null, ready: false, blocker: 'no view' };
  try {
    new PerformanceObserver((l) => { for (const e of l.getEntriesByName('sm-snap')) window.__perf.snaps.push([e.startTime, e.duration]); })
      .observe({ type: 'measure', buffered: true });
  } catch (e) {}
  try {
    new PerformanceObserver((l) => { for (const e of l.getEntries()) { lt.count++; lt.total += e.duration; if (e.duration > lt.max) lt.max = e.duration; } })
      .observe({ type: 'longtask', buffered: true });
  } catch (e) {}
  const BLOCK = ${JSON.stringify(READY_SELECTOR_BLOCKERS)};
  const ROWS = ${JSON.stringify(ROW_SELECTOR)};
  function check() {
    const p = window.__perf;
    if (p.rowsSeen == null && document.querySelector(ROWS)) {
      p.rowsSeen = performance.now();
      requestAnimationFrame(() => { p.rowsAt = performance.now(); });
    }
    const v = document.getElementById('view') || document.getElementById('main') || document.querySelector('main');
    let blocker = null;
    if (!v) blocker = 'no view';
    else if (v.getAttribute('aria-busy') === 'true') blocker = 'view aria-busy';
    else if (!v.firstElementChild || (v.textContent || '').trim().length < 2) blocker = 'view empty';
    else if (window.__perf.navTo && (location.pathname !== window.__perf.navTo || !document.documentElement.dataset.ready)) blocker = 'old view';
    else { const b = v.querySelector(BLOCK); if (b) blocker = 'placeholder: ' + (b.getAttribute('aria-busy') === 'true' ? '[aria-busy]' : '.' + String(b.className).split(' ').join('.')); }
    const ready = blocker === null;
    if (ready && !window.__perf.ready) { window.__perf.readyAt = performance.now(); window.__perf.fonts = document.fonts ? document.fonts.status : null; }
    window.__perf.ready = ready; window.__perf.blocker = blocker;
    // (the page's own mark: the task that sets it goes on to the snap, and this runs after it)
    if (window.__perf.markedAt == null && document.documentElement.dataset.ready) window.__perf.markedAt = performance.now();
  }
  window.__perfCheck = check;
  const start = () => {
    new MutationObserver(check).observe(document.documentElement, { subtree: true, childList: true, attributes: true, characterData: true });
    check();
  };
  if (document.documentElement) start(); else document.addEventListener('readystatechange', start, { once: true });
})();`;

const isSse = (u) => new URL(u).pathname === '/api/v1/events';

async function load(page, cdp, url) {
  const t0 = Date.now();
  // in flight, as Playwright sees it (it follows workers' requests to the end, which the page's CDP session
  // does not); the SSE stream never ends and is left out
  const pw = new Set();
  const ctx = page.context();
  const pwReq = (q) => { if (!isSse(q.url()) && !q.url().startsWith('data:')) { pw.add(q); lastActivity = Date.now(); } };
  const pwDone = [];
  const pwEnd = (q) => { if (pw.delete(q)) { lastActivity = Date.now(); pwDone.push(q); } };
  ctx.on('request', pwReq); ctx.on('requestfinished', pwEnd); ctx.on('requestfailed', pwEnd);
  const reqs = new Map(); // requestId -> {url, method, start, protocol, bytes, done, status, fromCache}
  let inflight = 0;
  let lastActivity = Date.now();
  const on = (ev, fn) => { cdp.on(ev, fn); return () => cdp.off(ev, fn); };
  const offs = [
    on('Network.requestWillBeSent', (e) => {
      if (e.request.url.startsWith('data:')) return;
      if (reqs.has(e.requestId)) { reqs.get(e.requestId).redirects++; return; }
      const sse = isSse(e.request.url);
      reqs.set(e.requestId, { url: e.request.url, method: e.request.method, type: e.type, sse, done: false, bytes: 0, redirects: 0, at: Date.now() - t0 , staleOk: Object.entries(e.request.headers || {}).some(([k, v]) => k.toLowerCase() === 'x-sentry-mate-stale-ok' && v === '1') });
      if (!sse) inflight++;
      lastActivity = Date.now();
    }),
    on('Network.responseReceived', (e) => {
      const r = reqs.get(e.requestId); if (!r) return;
      r.respondedAt = Date.now(); lastActivity = Date.now();
      r.memory = Object.keys(e.response.headers || {}).some((k) => k.toLowerCase() === 'x-sentry-mate-stale');
      r.protocol = e.response.protocol; r.status = e.response.status; r.fromCache = !!(e.response.fromDiskCache || e.response.fromServiceWorker || e.response.fromPrefetchCache);
    }),
    on('Network.dataReceived', (e) => { const r = reqs.get(e.requestId); if (r) { r.received = (r.received || 0) + (e.encodedDataLength || 0); if (!r.sse) lastActivity = Date.now(); } }),
    on('Network.loadingFinished', (e) => {
      const r = reqs.get(e.requestId); if (!r || r.done) return;
      r.done = true; r.bytes = e.encodedDataLength; if (!r.sse) inflight--; lastActivity = Date.now();
    }),
    on('Network.loadingFailed', (e) => {
      const r = reqs.get(e.requestId); if (!r || r.done) return;
      r.done = true; r.failed = e.errorText; if (!r.sse) inflight--; lastActivity = Date.now();
    }),
  ];
  let navError = null;
  await page.goto(url, { waitUntil: 'commit', timeout: TIMEOUT }).catch((e) => { navError = String(e.message || e); });
  let timedOut = false;
  for (;;) {
    await new Promise((r) => setTimeout(r, 100));
    let ready = false;
    try { ready = await page.evaluate(() => (window.__perfCheck && window.__perfCheck(), !!(window.__perf && window.__perf.ready))); } catch (e) { /* navigating */ }
    const now = Date.now();
    const pending = pw.size;
    if (ready && pending <= 0 && now - lastActivity >= QUIET) break;
    if (Date.now() - t0 > TIMEOUT) { timedOut = true; break; }
  }
  offs.forEach((f) => f());
  ctx.off('request', pwReq); ctx.off('requestfinished', pwEnd); ctx.off('requestfailed', pwEnd);
  const listName = '/' + new URL(url).pathname.split('/').pop();
  const m = await page.evaluate((listName) => {
    const p = window.__perf || {};
    const listReq = performance.getEntriesByType('resource').find((e) => { try { const u = new URL(e.name); return u.pathname.startsWith('/api/') && u.pathname.endsWith(listName); } catch (x) { return false; } });
    const fcp = performance.getEntriesByName('first-contentful-paint')[0];
    const res = performance.getEntriesByType('resource').filter((e) => !/\/api\/v1\/events(\?|$)/.test(new URL(e.name).pathname));
    const nav = performance.getEntriesByType('navigation')[0];
    const lastRes = Math.max(nav ? nav.responseEnd : 0, ...res.map((e) => e.responseEnd));
    const own = p.readyAt == null ? res : res.filter((e) => e.startTime <= p.readyAt);
    const lastOwn = Math.max(nav ? nav.responseEnd : 0, ...own.map((e) => e.responseEnd));
    const rowsIn = document.querySelectorAll('[data-vl-row], tbody tr:not(.vl-gap):not(.tbl-skel), .lb-row').length;
    return { listAt: listReq ? listReq.startTime : null, rowsAt: p.rowsAt ?? null, rowsIn, nodes: document.getElementsByTagName('*').length, fcp: fcp ? fcp.startTime : null, readyAt: p.readyAt, markedAt: p.markedAt ?? null, ready: p.ready, blocker: p.blocker, lastRes, lastOwn, afterReady: res.length - own.length, lt: p.lt, snaps: p.snaps || [], fonts: p.fonts ?? null,
      dcl: nav ? nav.domContentLoadedEventEnd : null, load: nav ? nav.loadEventEnd : null, finalPath: location.pathname };
  }, listName).catch((e) => ({ error: String(e) }));
  const list = [...reqs.values()];
  // a worker's own script: its response never reaches the page's CDP session; take its size from Playwright
  for (const r of list) {
    if (r.done || r.sse) continue;
    const q = pwDone.find((x) => x.url() === r.url);
    if (!q) continue;
    try {
      const z = await q.sizes(); const resp = await q.response();
      r.done = true; r.bytes = z.responseBodySize + z.responseHeadersSize; r.status = resp ? resp.status() : r.status; r.via = 'playwright';
    } catch (e) { /* gone */ }
  }
  const api = list.filter((r) => new URL(r.url).pathname.startsWith('/api/'));
  const stat = list.filter((r) => !new URL(r.url).pathname.startsWith('/api/'));
  const sum = (a) => a.reduce((s, r) => s + (r.done ? (r.bytes || 0) : (r.received || 0)), 0);
  const gets = {};
  // a stale-ok read the service worker answers from its memory reaches no server (counted apart)
  for (const r of api) if (r.method === 'GET' && !r.sse && !r.memory) gets[r.url] = (gets[r.url] || 0) + 1;
  const dups = Object.entries(gets).filter(([, n]) => n > 1).map(([u, n]) => ({ url: new URL(u).pathname + new URL(u).search, n }));
  const protos = {};
  for (const r of list) if (r.protocol) protos[r.protocol] = (protos[r.protocol] || 0) + 1;
  const snaps = m.snaps || [];
  // (by the page's own mark, not readyAt: the view can count as ready a moment before the page is put in place and snapped)
  const snapReady = m.markedAt != null ? snaps.filter(([at]) => at <= m.markedAt).pop() : null;
  const ms1 = (v) => Math.round(v * 10) / 10;
  const ttu = m.readyAt != null ? Math.round(Math.max(m.readyAt, m.lastRes || 0)) : null;
  return {
    url: new URL(url).pathname, final_path: m.finalPath, nav_error: navError, timed_out: timedOut, blocker: timedOut ? m.blocker : null,
    inflight_at_end: timedOut ? [...pw].map((q) => new URL(q.url()).pathname) : undefined,
    late_requests: timedOut ? list.filter((r) => r.at > TIMEOUT - 5000).map((r) => new URL(r.url).pathname).slice(0, 20) : undefined,
    bytes: sum(list), bytes_static: sum(stat), bytes_api: sum(api),
    requests: list.length, requests_static: stat.length, requests_api: api.length,
    not_modified: list.filter((r) => r.status === 304).length, from_cache: list.filter((r) => r.fromCache).length,
    failed: list.filter((r) => r.failed).length,
    protocols: protos,
    fcp_ms: m.fcp != null ? Math.round(m.fcp) : null,
    view_ready_ms: m.readyAt != null ? Math.round(m.readyAt) : null,
    rows_ms: m.rowsAt != null ? Math.round(m.rowsAt) : null,
    list_ms: m.rowsAt != null && m.listAt != null ? Math.round(m.rowsAt - m.listAt) : null, dom_rows: m.rowsIn ?? null, dom_nodes: m.nodes ?? null,
    ttu_ms: ttu,
    page_ms: m.readyAt != null ? Math.round(Math.max(m.readyAt, m.lastOwn || 0)) : null, after_ready: m.afterReady ?? null,
    dcl_ms: m.dcl != null ? Math.round(m.dcl) : null,
    long_tasks: m.lt ? m.lt.count : null, long_tasks_ms: m.lt ? Math.round(m.lt.total) : null, long_task_max_ms: m.lt ? Math.round(m.lt.max) : null,
    snaps: snaps.length, snap_ready_ms: snapReady ? ms1(snapReady[1]) : null, snap_max_ms: snaps.length ? ms1(Math.max(...snaps.map(([, d]) => d))) : null,
    snap_total_ms: ms1(snaps.reduce((a, [, d]) => a + d, 0)), snap_list: snaps.map(([at, d]) => [Math.round(at), ms1(d)]), fonts_at_ready: m.fonts ?? null,
    dup_api_gets: dups.reduce((s, d) => s + d.n - 1, 0), dup_api_list: dups, memory_api_gets: api.filter((r) => r.memory).length,
    all: args.verbose ? list.map((r) => [new URL(r.url).pathname, r.status, r.done ? r.bytes : r.received, r.type, r.at]) : undefined,
    biggest: list.map((r) => ({ path: new URL(r.url).pathname, status: r.status, bytes: r.done ? r.bytes : (r.received || 0) }))
      .sort((x, y) => y.bytes - x.bytes).slice(0, 8),
    api_gets: Object.keys(gets).map((u) => new URL(u).pathname + new URL(u).search),
  };
}

// An in-app navigation: the pack's own link to `target` clicked where one is on the page (a touchstart/hover first,
// as a person's finger or mouse gives), else the router told through history.pushState + popstate. Timed in the
// page's clock from the click to the new view being ready (its data-ready cleared before the click: the new page sets
// it when it has drawn, and until then, or on the old path, the view is not ready). Bytes and requests are counted from the click until the network is
// quiet.
async function navigate(page, cdp, base, target) {
  const reqs = []; let lastActivity = Date.now(); const pw = new Set();
  const ctx = page.context();
  const pwReq = (q) => { if (!isSse(q.url()) && !q.url().startsWith('data:')) { pw.add(q); reqs.push(q); lastActivity = Date.now(); } };
  const pwEnd = (q) => { if (pw.delete(q)) lastActivity = Date.now(); };
  ctx.on('request', pwReq); ctx.on('requestfinished', pwEnd); ctx.on('requestfailed', pwEnd);
  const t0 = Date.now();
  const via = await page.evaluate((to) => {
    delete document.documentElement.dataset.ready;
    window.__perf.ready = false; window.__perf.readyAt = null; window.__perf.navTo = to;
    const links = [...document.querySelectorAll('a[href]')].filter((a) => {
      try { const u = new URL(a.href, location.href); return u.origin === location.origin && u.pathname === to; } catch (e) { return false; }
    });
    const visible = links.find((a) => { const r = a.getBoundingClientRect(); return r.width > 0 && r.height > 0; });
    window.__perf.navStart = performance.now();
    if (visible) {
      visible.dispatchEvent(new PointerEvent('pointerenter', { bubbles: false }));
      visible.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
      visible.dispatchEvent(new MouseEvent('mouseenter', { bubbles: false }));
      try { visible.dispatchEvent(new TouchEvent('touchstart', { bubbles: true, cancelable: true })); } catch (e) {}
      visible.click();
      return 'link';
    }
    history.pushState(null, '', to);
    window.dispatchEvent(new PopStateEvent('popstate', { state: null }));
    return 'pushState';
  }, target);
  let timedOut = false;
  for (;;) {
    await new Promise((r) => setTimeout(r, 50));
    let ready = false;
    try { ready = await page.evaluate(() => (window.__perfCheck && window.__perfCheck(), !!(window.__perf && window.__perf.ready))); } catch (e) { /* navigating */ }
    if (ready && pw.size <= 0 && Date.now() - lastActivity >= QUIET) break;
    if (Date.now() - t0 > TIMEOUT) { timedOut = true; break; }
  }
  ctx.off('request', pwReq); ctx.off('requestfinished', pwEnd); ctx.off('requestfailed', pwEnd);
  const m = await page.evaluate(() => { const p = window.__perf; const r = { readyAt: p.readyAt, start: p.navStart, blocker: p.blocker, path: location.pathname }; p.navTo = null; return r; }).catch((e) => ({ error: String(e) }));
  const sizes = [];
  for (const q of reqs) { try { const z = await q.sizes(); sizes.push(z.responseBodySize + z.responseHeadersSize); } catch (e) { sizes.push(0); } }
  const isApi = (q) => new URL(q.url()).pathname.startsWith('/api/');
  return {
    url: target, final_path: m.path, via, timed_out: timedOut, blocker: timedOut ? m.blocker : null,
    ttu_ms: m.readyAt != null && m.start != null ? Math.round(m.readyAt - m.start) : null, fcp_ms: null,
    bytes: sizes.reduce((a, b) => a + b, 0), requests: reqs.length, requests_static: reqs.filter((q) => !isApi(q)).length,
    requests_api: reqs.filter(isApi).length, not_modified: 0, dup_api_gets: 0, dup_api_list: [], memory_api_gets: 0, protocols: {},
    long_tasks: null, long_tasks_ms: null,
  };
}

// The lists of --back: their rows, the link of a row's own page, and the button for more
const LISTS = {
  drives: { rows: '.drives-table tbody tr:not(.tbl-skel)', link: 'a.main', more: '.drives-table .tbl-foot button' },
  charges: { rows: '.charges-table tbody tr:not(.tbl-skel)', link: 'a.main', more: '.charges-table .tbl-foot button' },
  timeline: { rows: '.tl-rows .tl-item:not(.tl-skel)', link: 'a.row-chev', more: '.tl-rows .list-foot button' },
};

// Back to a list loaded on (all time, so that it is long): "Show more" pressed --back times (2), a row past the first
// page put in the middle of the window and opened, then history.back(). Timed in the page's clock from there until that
// row is within 40 px of where it was (null: not within 10 s, as before lists came back whole), and until the page says
// it is ready.
async function backRun(page, pg, url) {
  const l = LISTS[pg];
  await page.goto(url, { waitUntil: 'commit', timeout: TIMEOUT });
  const count = () => page.locator(l.rows).count();
  await page.waitForFunction((id) => document.documentElement.dataset.ready === id, pg, { timeout: TIMEOUT });
  const first = await count();
  for (let i = 0; i < Number(args.back === true ? 2 : args.back); i++) {
    const n = await count();
    if (!(await page.locator(l.more).isVisible())) break;
    await page.locator(l.more).click();
    await page.waitForFunction(([s, x]) => document.querySelectorAll(s).length > x, [l.rows, n], { timeout: TIMEOUT });
  }
  const rows = await count();
  const href = await page.evaluate(([s, link, from]) => {
    const a = [...document.querySelectorAll(s)].slice(from).map((x) => x.querySelector(link)).find(Boolean);
    a?.scrollIntoView({ block: 'center' });
    return a?.getAttribute('href') ?? null;
  }, [l.rows, l.link, Math.max(first, rows - 20)]);
  if (!href) return { rows_left: rows, error: 'no row past the first page' };
  await new Promise((r) => setTimeout(r, 1000));
  const top = await page.evaluate(([s, link, to]) => {
    const a = [...document.querySelectorAll(s)].map((x) => x.querySelector(link)).find((x) => x?.getAttribute('href') === to);
    const y = a.getBoundingClientRect().top;
    a.click();
    return y;
  }, [l.rows, l.link, href]);
  await page.waitForFunction((id) => document.documentElement.dataset.ready && document.documentElement.dataset.ready !== id, pg, { timeout: TIMEOUT });
  await new Promise((r) => setTimeout(r, 2000)); // (the item's page goes quiet)
  const asked = [];
  const onReq = (q) => { const u = new URL(q.url()); if (u.pathname.startsWith('/api/v1/cars/') && u.pathname.endsWith(`/${pg}`) && (pg === 'timeline' || u.searchParams.has('sort'))) asked.push(u.search); };
  page.on('request', onReq);
  const m = await page.evaluate(async ([s, link, to, y, id]) => {
    const root = document.documentElement, lt = { ...window.__perf.lt }, t0 = performance.now();
    let ready = null, there = null;
    history.back();
    while (performance.now() - t0 < 10000 && (ready == null || there == null)) {
      await new Promise((r) => { requestAnimationFrame(r); });
      if (ready == null && root.dataset.ready === id) ready = performance.now() - t0;
      if (there == null && !root.hasAttribute('data-building') && location.pathname.endsWith(`/${id}`)) {
        const a = [...document.querySelectorAll(s)].map((x) => x.querySelector(link)).find((x) => x?.getAttribute('href') === to);
        if (a && Math.abs(a.getBoundingClientRect().top - y) <= 40) there = performance.now() - t0;
      }
    }
    await new Promise((r) => { setTimeout(r, 1000); });
    return { ready, there, rows: document.querySelectorAll(s).length, lt: { count: window.__perf.lt.count - lt.count, total: window.__perf.lt.total - lt.total } };
  }, [l.rows, l.link, href, top, pg]);
  page.off('request', onReq);
  const round = (v) => (v == null ? null : Math.round(v));
  return { back_ready_ms: round(m.ready), row_back_ms: round(m.there), rows_left: rows, rows_back: m.rows, list_requests: asked.length, list_asked: asked,
    long_tasks: m.lt.count, long_tasks_ms: round(m.lt.total) };
}

// scrolls the list holding the first row (its scrolling box, else the page) 60 px a frame and times the frames
async function scrollRun(page) {
  return page.evaluate(async (sel) => {
    const first = document.querySelector(sel);
    let box = first ? first.parentElement : null;
    while (box && !(box.scrollHeight > box.clientHeight + 1 && /(auto|scroll)/.test(getComputedStyle(box).overflowY))) box = box.parentElement;
    const el = box || document.scrollingElement;
    const times = [];
    await new Promise((done) => {
      let n = 0;
      const step = (t) => {
        times.push(t);
        el.scrollTop += 60;
        if (++n < 180) requestAnimationFrame(step); else done();
      };
      requestAnimationFrame(step);
    });
    const d = times.slice(1).map((t, i) => t - times[i]);
    const sorted = [...d].sort((a, b) => a - b);
    return { target: box ? 'box' : 'page', frames: times.length, fps: Math.round((d.length * 1000) / (times.at(-1) - times[0])),
      p95_ms: Math.round(sorted[Math.floor(sorted.length * 0.95)] * 10) / 10, slow_frames: d.filter((x) => x > 25).length,
      max_ms: Math.round(sorted.at(-1)), scrolled_px: Math.round(el.scrollTop) };
  }, ROW_SELECTOR).catch((e) => ({ error: String(e) }));
}

// Stops every service worker of the browser, from a blank page (the page before could wake its worker again at once
// with a request). Whether all of them stopped: null when there is none.
async function stopWorkers(page, cdp) {
  await page.goto('about:blank');
  const running = new Map();
  const on = (e) => { for (const v of e.versions) running.set(v.versionId, v.runningStatus); };
  cdp.on('ServiceWorker.workerVersionUpdated', on);
  try {
    // (it tells of the workers there are, then of each change)
    await cdp.send('ServiceWorker.enable');
    await new Promise((r) => setTimeout(r, 200));
    if (!running.size) return null;
    await cdp.send('ServiceWorker.stopAllWorkers');
    const all = () => [...running.values()].every((s) => s === 'stopped');
    for (let i = 0; i < 50 && !all(); i++) await new Promise((r) => setTimeout(r, 100));
    return all();
  } finally {
    cdp.off('ServiceWorker.workerVersionUpdated', on);
    await cdp.send('ServiceWorker.disable').catch(() => {});
  }
}

// The network conditions on every service worker of the browser too (the page's CDP session cannot reach them):
// the browser's own CDP endpoint, auto-attached to each new target, which waits until it is set. Returns close(), and
// again(): the same for the workers attached before, once they were stopped (one that starts again under the session it
// had is no new target, and may wait to be let go too; what is sent meanwhile reaches it as it starts).
async function throttleWorkers(port, net) {
  const v = await (await fetch(`http://127.0.0.1:${port}/json/version`)).json();
  const ws = new WebSocket(v.webSocketDebuggerUrl);
  await new Promise((res, rej) => { ws.addEventListener('open', res); ws.addEventListener('error', rej); });
  let id = 0;
  const pend = new Map();
  const workers = new Set();
  const send = (method, params = {}, sessionId) => new Promise((res) => {
    const i = ++id; pend.set(i, res); ws.send(JSON.stringify({ id: i, method, params, ...(sessionId ? { sessionId } : {}) }));
  });
  ws.addEventListener('message', async (m) => {
    const d = JSON.parse(m.data);
    if (d.id && pend.has(d.id)) { pend.get(d.id)(d); pend.delete(d.id); return; }
    if (d.method === 'Target.detachedFromTarget') { workers.delete(d.params.sessionId); return; }
    if (d.method !== 'Target.attachedToTarget') return;
    const { sessionId, targetInfo } = d.params;
    if (targetInfo.type === 'service_worker') {
      workers.add(sessionId);
      await send('Network.enable', {}, sessionId);
      const r = await send('Network.emulateNetworkConditions', net, sessionId);
      if (r.error) console.error('service worker not throttled:', r.error.message);
    }
    await send('Runtime.runIfWaitingForDebugger', {}, sessionId);
  });
  const r = await send('Target.setAutoAttach', { autoAttach: true, waitForDebuggerOnStart: true, flatten: true });
  if (r.error) throw new Error('Target.setAutoAttach: ' + r.error.message);
  return {
    close: () => { try { ws.close(); } catch { /* gone */ } },
    // (not waited for: the answers come once the workers run)
    again: () => {
      for (const s of workers) {
        send('Network.enable', {}, s);
        send('Network.emulateNetworkConditions', net, s);
        send('Runtime.runIfWaitingForDebugger', {}, s);
      }
    },
  };
}

async function main() {
  const browser = await chromium.launch({ args: ['--ignore-certificate-errors'] });
  // one sign-in for the whole run (the server limits right-password sign-ins per minute)
  const auth = await browser.newContext({ ignoreHTTPSErrors: true });
  const h = { 'X-Sentry-Mate': '1', 'Content-Type': 'application/json' };
  const s = await auth.request.post(BASE + '/api/v1/session', { headers: h, data: { name: USER, password: PASS } });
  if (!s.ok()) throw new Error('sign-in: ' + s.status() + ' ' + (await s.text()));
  const cars = await (await auth.request.get(BASE + '/api/v1/cars', { headers: h })).json();
  const car = args.car || cars.items[0].id;
  const drives = await (await auth.request.get(BASE + `/api/v1/cars/${car}/drives?limit=5`, { headers: h })).json().catch(() => ({ items: [] }));
  const drive = args.drive || (drives.items && drives.items[0] && drives.items[0].id);
  const charges = PAGES.includes('charge') && !args.charge
    ? await (await auth.request.get(BASE + `/api/v1/cars/${car}/charges?limit=5`, { headers: h })).json().catch(() => ({ items: [] })) : null;
  const charge = args.charge || charges?.items?.[0]?.id;
  if (PAGES.includes('charge') && !charge) throw new Error(`car ${car} has no charge to open (--charge ID, or leave the page out)`);
  const cookies = (await auth.storageState()).cookies;
  const about = await (await auth.request.get(BASE + '/api/v1/about', { headers: h })).json().catch(() => ({}));
  const results = { label: LABEL, base: BASE, when: new Date().toISOString(), server_version: about.version || null,
    build: about.build || null, car, cars: cars.items.length, pages: PAGES,
    conditions: { desktop: DESKTOP, laptop: LAPTOP, throttled: !args['no-throttle'], network_throttled: THROTTLE_NET, service_worker_throttled: !args['no-throttle'] && THROTTLE_NET && !args['no-sw-throttle'], cpu_throttling_rate: CPU, network: NET, device: { ...DEVICE, userAgent: undefined }, quiet_ms: QUIET, timeout_ms: TIMEOUT,
      ttu: 'max(main view ready: content, no aria-busy, no placeholders; last resource responseEnd excl. /api/v1/events), after ' + QUIET + ' ms network quiet',
      warm: 'second page.goto of the same URL in the same page and persistent profile (fresh profile folder per pack/page) (HTTP cache warm; packs answer Cache-Control: no-cache, so 304 revalidations)',
      return: args['no-return'] ? null : 'a load after the warm one (and --nav) with every service worker stopped over CDP just before, from a blank page' },
    runs: [], backs: [] };
  for (const pack of PACKS) {
    const pr = await auth.request.patch(BASE + '/api/v1/me/preferences', { headers: h, data: { ui_pack: pack } });
    if (!pr.ok()) { console.error(`pack ${pack}: ${pr.status()} ${await pr.text()}`); continue; }
    const got = (await pr.json()).ui_pack;
    for (const pg of PAGES) {
      const plain = BASE + PATHS[pg](car, drive, charge);
      const url = args.query ? `${plain}${plain.includes('?') ? '&' : '?'}${args.query}` : plain;
      // a persistent profile in a new empty folder: an empty disk cache, like a phone's browser (an incognito
      // context's in-memory cache does not keep maplibre-gl.mjs, 1.1 MB, for the warm load)
      const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'sm-perf-'));
      const swNet = !args['no-throttle'] && THROTTLE_NET && !args['no-sw-throttle'];
      const dport = 20000 + Math.floor(Math.random() * 20000);
      const ctx = await chromium.launchPersistentContext(dir, { ignoreHTTPSErrors: true, args: ['--ignore-certificate-errors', ...(swNet ? [`--remote-debugging-port=${dport}`] : [])], ...DEVICE });
      const swThrottle = swNet ? await throttleWorkers(dport, NET) : null;
      await ctx.addCookies(cookies);
      await ctx.addInitScript(INIT);
      // a browser that was signed in at its last page, its cache emptied since (shared/prefetch.js SIGNED_IN_KEY)
      if (args['signed-in']) await ctx.addInitScript(() => { try { localStorage.setItem('sentrymate.signed-in', '1'); } catch { /* opaque page */ } });
      const page = ctx.pages()[0] || await ctx.newPage();
      const cdp = await ctx.newCDPSession(page);
      await cdp.send('Network.enable');
      await cdp.send('Network.setCacheDisabled', { cacheDisabled: false });
      if (!args['no-throttle']) {
        await cdp.send('Emulation.setCPUThrottlingRate', { rate: CPU });
        if (THROTTLE_NET) await cdp.send('Network.emulateNetworkConditions', NET);
      }
      const run = async (phase) => {
        if (phase === 'warm') await new Promise((r) => setTimeout(r, Number(args['warm-pause'] || 0)));
        const stopped = phase === 'return' ? await stopWorkers(page, cdp) : undefined;
        if (phase === 'return') swThrottle?.again();
        const r = await load(page, cdp, url);
        if (phase === 'return') r.worker_stopped = stopped;
        if (args.scroll) r.scroll = await scrollRun(page);
        const row = { pack, pack_served: got, page: pg, phase, ...r };
        results.runs.push(row);
        console.log(`${pack.padEnd(10)} ${pg.padEnd(8)} ${phase} rows=${r.rows_ms}ms list=${r.list_ms}ms dom_rows=${r.dom_rows} nodes=${r.dom_nodes}${r.scroll ? ` fps=${r.scroll.fps} slow=${r.scroll.slow_frames} p95=${r.scroll.p95_ms}ms` : ''} ttu=${r.ttu_ms}ms ready=${r.view_ready_ms}ms page=${r.page_ms}ms after_ready=${r.after_ready} fcp=${r.fcp_ms}ms ${(r.bytes / 1024).toFixed(1)}KiB req=${r.requests_static}+${r.requests_api}api dup=${r.dup_api_gets} lt=${r.long_tasks}/${r.long_tasks_ms}ms max=${r.long_task_max_ms}ms snaps=${r.snaps}/${r.snap_total_ms}ms at_ready=${r.snap_ready_ms}ms fonts=${r.fonts_at_ready} ${JSON.stringify(r.protocols)}${r.timed_out ? ' TIMEOUT ' + r.blocker : ''}${stopped === false ? ' WORKER NOT STOPPED' : ''}`);
      };
      await run('cold');
      await run('warm');
      if (args.nav && pg === PAGES[0]) {
        for (const to of PAGES.slice(1)) {
          const r = await navigate(page, cdp, BASE, PATHS[to](car, drive, charge));
          const row = { pack, pack_served: got, page: to, phase: 'nav', ...r };
          results.runs.push(row);
          console.log(`${pack.padEnd(10)} ${to.padEnd(8)} nav ttu=${r.ttu_ms}ms via=${r.via} ${(r.bytes / 1024).toFixed(1)}KiB req=${r.requests_static}+${r.requests_api}api${r.timed_out ? ' TIMEOUT ' + r.blocker : ''}`);
          // back to the first page, ready, before the next one
          await navigate(page, cdp, BASE, PATHS[PAGES[0]](car, drive, charge));
        }
      }
      if (!args['no-return']) await run('return');
      // (last: its period, all time, stays in the tab)
      if (args.back && LISTS[pg]) {
        const r = await backRun(page, pg, `${plain}?preset=all`).catch((e) => ({ error: String(e.message || e) }));
        results.backs.push({ pack, page: pg, ...r });
        console.log(`${pack.padEnd(10)} ${pg.padEnd(8)} back ${r.error ? `ERROR ${r.error}` : `row=${r.row_back_ms}ms ready=${r.back_ready_ms}ms rows=${r.rows_left}->${r.rows_back} list_req=${r.list_requests} lt=${r.long_tasks}/${r.long_tasks_ms}ms`}`);
      }
      swThrottle?.close();
      await ctx.close();
      fs.rmSync(dir, { recursive: true, force: true });
    }
  }
  await auth.request.patch(BASE + '/api/v1/me/preferences', { headers: h, data: { ui_pack: null } }).catch(() => {});
  await browser.close();
  fs.writeFileSync(OUT, JSON.stringify(results, null, 2));
  fs.writeFileSync(MD, table(results));
  console.log('wrote', OUT, MD);
}

function table(res) {
  const c = res.conditions;
  let s = `# ${res.label}: browser delivery per pack and page\n\n`;
  s += `Server ${res.server_version || '?'} at ${res.base}, ${res.when}. Car ${res.car} (${res.cars} cars).\n`;
  s += c.desktop ? 'Desktop 1440x900 @1x, no CPU or network throttling.\n'
    : c.laptop ? `Laptop 1440x900 @1x, CPU x${c.cpu_throttling_rate}, ${c.network_throttled ? `network latency ${c.network.latency} ms` : 'no network throttling'}.\n`
    : `Phone 390x844 @3x, CPU x${c.cpu_throttling_rate}, network latency ${c.network.latency} ms, down ${c.network.downloadThroughput} B/s, up ${c.network.uploadThroughput} B/s.\n`;
  s += `TTU = ${c.ttu}. Warm = ${c.warm}.${c.return ? ` Return = ${c.return}.` : ''}\n`;
  s += `Pages (every mean is over these): ${res.pages.join(', ')}.\n\n`;
  s += '| pack | page | phase | TTU ms | view ready ms | page ms | FCP ms | rows ms | list ms | dom rows | nodes | fps | slow frames | KiB | static req | api req | 304 | dup GETs | long tasks (n / ms) | proto |\n';
  s += '|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|\n';
  for (const r of res.runs) {
    s += `| ${r.pack} | ${r.page} | ${r.phase} | ${r.timed_out ? 'timeout' : r.ttu_ms} | ${r.view_ready_ms ?? '-'} | ${r.page_ms ?? '-'} | ${r.fcp_ms ?? '-'} | ${r.rows_ms ?? '-'} | ${r.list_ms ?? '-'} | ${r.dom_rows ?? '-'} | ${r.dom_nodes ?? '-'} | ${r.scroll?.fps ?? '-'} | ${r.scroll?.slow_frames ?? '-'} | ${(r.bytes / 1024).toFixed(1)} | ${r.requests_static} | ${r.requests_api} | ${r.not_modified} | ${r.dup_api_gets} | ${r.long_tasks} / ${r.long_tasks_ms} | ${Object.keys(r.protocols).join(',')} |\n`;
  }
  // per pack means
  s += '\n| pack | phase | mean TTU ms | mean view ready ms | mean FCP ms | mean KiB | mean requests | total dup GETs |\n|---|---|---:|---:|---:|---:|---:|---:|\n';
  for (const p of [...new Set(res.runs.map((r) => r.pack))]) for (const ph of ['cold', 'warm', 'nav', 'return']) {
    const rs = res.runs.filter((r) => r.pack === p && r.phase === ph);
    if (!rs.length) continue;
    const mean = (f) => rs.reduce((a, r) => a + (f(r) || 0), 0) / rs.length;
    s += `| ${p} | ${ph} | ${Math.round(mean((r) => r.ttu_ms))} | ${ph === 'nav' ? '-' : Math.round(mean((r) => r.view_ready_ms))} | ${ph === 'nav' ? '-' : Math.round(mean((r) => r.fcp_ms))} | ${mean((r) => r.bytes / 1024).toFixed(1)} | ${mean((r) => r.requests).toFixed(1)} | ${rs.reduce((a, r) => a + r.dup_api_gets, 0)} |\n`;
  }
  if (res.backs?.length) {
    s += '\n## Back to a list loaded on\n\n| pack | page | the row back where it was ms | ready ms | rows left | rows back | reads of the list | long tasks (n / ms) |\n|---|---|---:|---:|---:|---:|---:|---:|\n';
    for (const r of res.backs) s += r.error ? `| ${r.pack} | ${r.page} | ${r.error} | | | | | |\n` : `| ${r.pack} | ${r.page} | ${r.row_back_ms ?? 'not in 10 s'} | ${r.back_ready_ms ?? '-'} | ${r.rows_left} | ${r.rows_back} | ${r.list_requests} | ${r.long_tasks} / ${r.long_tasks_ms} |\n`;
  }
  const loads = res.runs.filter((r) => r.snaps != null);
  if (loads.length) {
    s += '\n## Longest task and whole-page snaps\n\n| pack | page | phase | longest task ms | snaps | snap at ready ms | longest snap ms | all snaps ms | fonts at ready |\n|---|---|---|---:|---:|---:|---:|---:|---|\n';
    for (const r of loads) s += `| ${r.pack} | ${r.page} | ${r.phase} | ${r.long_task_max_ms ?? '-'} | ${r.snaps} | ${r.snap_ready_ms ?? '-'} | ${r.snap_max_ms ?? '-'} | ${r.snap_total_ms} | ${r.fonts_at_ready ?? '-'} |\n`;
  }
  const dups = res.runs.filter((r) => r.dup_api_list.length);
  if (dups.length) {
    s += '\n## Duplicate API GETs\n\n';
    for (const r of dups) s += `- ${r.pack} ${r.page} ${r.phase}: ${r.dup_api_list.map((d) => `${d.url} x${d.n}`).join(', ')}\n`;
  }
  return s;
}

main().catch((e) => { console.error(e); process.exit(1); });
