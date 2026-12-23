// The router: turns the address into a mounted page.
//
// shared/state.js owns the address (page, car, drive, charge, period, query). On every change this
// module decides whether the page must be built again (another page, car, drive, charge or period, or a
// query change it did not make itself), then:
//   1. asks core/session.js where the page may be shown (set-up first, then sign-in, then the page);
//   2. loads the car for car pages (GET /cars/{car}); an unknown or hidden car shows "not found";
//   3. works out the period in the car's time zone (the URL's, else the tab's, else the page's default);
//   4. imports pages/<id>.js (and links pages/<id>.css while the page is mounted, if it says css = true) with
//      shared/build.js's loadPage, both asked for beside the car of step 2 (the first page's as soon as the router
//      starts): after a server update the tab loads the address in full instead, and a file that fails is tried
//      once more that way before the page says page_failed (a live refresh takes the module
//      the tab has: the page on screen is never reloaded, a form in it may be half filled);
//   5. calls mount(ctx). The page draws into ctx.view and calls ctx.ready() after its first render with
//      data, or ctx.fail(err) when it cannot load. See core/README.md for ctx.
// Leaving a page cancels everything it started (ctx.api, ctx.on, ctx.every, ctx.events, ctx.onCleanup), but not what it
// is saving: that goes on until the person signs out, and one that is refused is told in a note (counted()).
//
// Fast page changes: a link under the pointer (or touched, or focused; a table's row or a period, as it is pressed)
// gets its page ready ahead (warm(): the module, the chart library, the car and, beside the module, the page's first
// reads, see core/first-reads.js and prefetch() in core/README.md), as the first page of a visit does; and once the first
// page is drawn the main sections' modules load while the browser is idle. A page that may show kept answers
// (not the settings forms) takes them at once for its first reads; <html data-stale> marks them until they
// are checked, and a page whose answers changed is built again in place, like a live refresh.

import * as api from '../shared/api.js';
import * as state from '../shared/state.js';
import { loadPage, reloadPage, isPageFailed, firstPageDrawn, buildChanged } from '../shared/build.js';
import { scrolling, afterScroll, SCROLL_REST_MS } from './stage.js';
import { h, replace, holdScroll, dropHold, builtWith, settled, ready as markReady, failed as markFailed, unready, setTitle as docTitle, on } from '../shared/dom.js';
import { resolvePeriod, periodParams, periodMoves, shownZone, getAccountZone, dayKey } from '../shared/time.js';
import { setPeriodShown } from './period.js';
import { pageInfo, showsPeriod } from './pages.js';
import * as frame from './frame.js';
import * as session from './session.js';
import { firstReads } from './first-reads.js';
import { forgetSorts } from './table.js';
import { noticesLoaded } from './notices.js';
import { errorState, errorWords, statePanel, loadingPage } from './states.js';
import { flash, showPending } from './flash.js';
import { fieldIdsFromStart } from './form.js';
import { closeDialogs, pageDialogs } from './dialog.js';
import { getMe, getPrefs, isAdmin, followUnits, unitsNow } from './prefs.js';
import { convert, toMetric } from '../shared/units.js';
import { holdSnap } from './snap.js';
import { watchLinks, warmModules, prefetchApi, pageSheet, pageSheetsOff, setStale, signedInHint, pageParts, preloadModules } from '../shared/prefetch.js';

const BARE = new Set(['sign-in', 'setup', 'two-step-setup']);
// the main sections: their modules load when the browser is idle after the first page; then the other pages opened
// most
const MAIN = ['car', 'fleet', 'drives', 'drive', 'charges', 'battery', 'statistics', 'timeline', 'thermal', 'logbook', 'settings-display'];
// the light display face (41 KB) is drawn with on these pages alone (their style sheets; fonts.test.js looks): it loads
// as one of them is opened, before its text is laid out. On idle its file is only fetched (see idleFiles): a face that
// loads runs the whole-pixel snap over the page on screen
const LIGHT = new Set(['car', 'battery', 'fleet']);
let lightAsked = false;
const loadLight = () => { lightAsked = true; globalThis.document?.fonts?.load?.('300 1em "SM Inter Display"').catch(() => {}); };
// the mono face the same way: the pages that draw with it themselves (fonts.test.js looks; any page's error code is in
// it too, and may swap late)
const MONO = new Set(['car', 'fleet', 'health', 'help', 'import', 'pi-logs', 'places', 'signals-chart', 'software', 'settings-app-log', 'settings-cars', 'settings-car-control', 'settings-integrations', 'settings-server', 'setup', 'two-step-setup']);
let monoAsked = false;
const loadMono = () => { monoAsked = true; globalThis.document?.fonts?.load?.('400 1em "SM JetBrains Mono"').catch(() => {}); };
// pages that may show kept answers at once (marked stale until checked): not forms
// (kept answers first are on again: the first draw is built off screen and a page drawn again from the fresh answers
// is swapped in at once, and the jump check, ui/tools/jumps.js, passes with them)
const takesStale = (id) => !BARE.has(id) && !/^(settings-|import$)/.test(id);
// the place editor is a form too: built again under the reader it would forget that something typed is not saved
const isEditor = (s) => s.page === 'places' && (s.query?.place != null || s.query?.new != null);
const pageModule = (id) => import(`../pages/${id}.js`);
const pageSheetHref = (id) => new URL(`../pages/${id}.css`, import.meta.url).href;
// a page's module, with its style sheet asked for beside it, not after it (every page has one; it stays off until the
// page is mounted, see pageCss()), and so are the chunks it imports, where the server names them (pageParts)
const parts = pageParts();
const opened = new Set(); // the pages whose files were asked for
function pageFiles(id) {
  opened.add(id);
  pageSheet(id, pageSheetHref(id), { on: false });
  if (parts.has(id)) preloadModules(parts.get(id).map((p) => new URL(`../${p}`, import.meta.url).href));
  return pageModule(id);
}
// The chart library, for the pages that are not ready without it: asked for beside the page's module (core/chart.js,
// which comes with the module, runs it from the same addresses), once, and not for the pages that load on idle. Only
// preloaded: loadUPlot() has to be there when the script runs
const CHARTS = new Set(['car', 'drive', 'charge', 'charges', 'battery', 'statistics']);
let chartsAsked = false;
function chartFiles(id) {
  if (chartsAsked || !CHARTS.has(id) || globalThis.uPlot) return;
  chartsAsked = true;
  for (const [file, as] of [['uPlot.iife.min.js', 'script'], ['uPlot.min.css', 'style']]) {
    document.head.append(h('link', { rel: 'preload', as, href: new URL(`../vendor/uplot/${file}`, import.meta.url).href }));
  }
}
// Files only fetched on idle, after the main sections, so that the browser (or the service worker) has them: nothing of
// them is compiled or run for a page most visits never open. The light and the mono face, where no page asked for them,
// and for an admin Integrations (its connections' settings make it the largest page), without the chunks the pages before brought
const fetchFile = (path) => fetch(new URL(`../${path}`, import.meta.url), { priority: 'low' }).then((r) => r.arrayBuffer());
function idleFiles() {
  const big = 'settings-integrations';
  const files = () => {
    if (opened.has(big)) return null;
    const have = new Set([...opened].flatMap((id) => parts.get(id) || []));
    return Promise.all([`pages/${big}.js`, `pages/${big}.css`, ...(parts.get(big) || []).filter((p) => !have.has(p))].map(fetchFile));
  };
  return [() => (lightAsked ? null : fetchFile('fonts/interdisplay-light.woff2')), () => (monoAsked ? null : fetchFile('fonts/jetbrainsmono-regular.woff2')), ...(isAdmin() ? [files] : [])];
}
const left = new Map();  // address -> where the window was scrolled on that page, for Back / Forward
let popped = false;      // the address change under way is Back / Forward
let replaced = false;    // the address change under way takes the entry of the page before (no Back to that one)
const replacing = () => { replaced = true; setTimeout(() => { replaced = false; }, 0); };
// (the #section too: /help and /help#qa are two places of one page, and Back from the one to the other must find its own)
const addressNow = () => globalThis.location.pathname + globalThis.location.search + globalThis.location.hash;

/**
 * Scroll to y once the page is tall enough to show it (at most 3 s after its mount is over; a reader who scrolls first is
 * left alone).
 * It waits while the page is still being built hidden (data-building: a window scrolled down then shows nothing),
 * and stops when another page is mounted; a live refresh of the same page (same key) goes on.
 */
function restoreScroll(y, rec) {
  let t0 = 0;
  const evs = ['wheel', 'touchstart', 'keydown', 'mousedown'];
  let off = false;
  const quit = () => { off = true; for (const e of evs) globalThis.removeEventListener(e, quit); };
  for (const e of evs) globalThis.addEventListener(e, quit, { passive: true });
  const step = () => {
    if (off || mounted?.key !== rec.key) { quit(); return; }
    if (document.documentElement.hasAttribute('data-building')) { requestAnimationFrame(step); return; } // (the wait starts once it is shown)
    const max = document.documentElement.scrollHeight - globalThis.innerHeight;
    if (!t0 || !mounted.built) t0 = performance.now();
    if (max >= y - 1 || performance.now() - t0 > 3000) { globalThis.scrollTo(0, Math.max(0, Math.min(y, max))); quit(); return; }
    requestAnimationFrame(step);
  };
  step();
}
let mounted = null;      // { key, queryKey, opened, cameFrom, hash, ctx, instance, cleanups, scope, cssHref }
let seq = 0;
let firstMount = true;
let warmedMain = false;
let firstReadyDone;
/** Resolves once the first page of this visit is ready (its data drawn). */
export const firstReady = new Promise((resolve) => { firstReadyDone = resolve; });
// a page drawn: a new build of the server now waits for the next page (shared/build.js), it never reloads this one
firstReady.then(firstPageDrawn);

const periodKey = (p) => (p ? JSON.stringify(p) : '');
const routeKey = (s) => [s.page, s.car, s.drive, s.charge, periodKey(s.period)].join('|');
const queryKey = (q) => JSON.stringify(Object.entries(q || {}).sort());

// The lists of the pages left, for Back and Forward and for the page a live refresh builds: how many rows each had and
// in what order, by the page's address with its period and its own filters (LISTS_KEPT of them, in memory alone).
// { name: { count, sort: { key, dir, by } or null, keep?, now? } }; keep: what else a list wants back (the search and the
// place in the box of a windowTable); now(): the rows of a page still on screen
const LISTS_KEPT = 20;
const leftLists = new Map();
// what the page has now; a list it was given and has not made yet stays as it was given
function listsOf(m, live) {
  const out = {}, now = (f) => (live ? { now: f } : {});
  for (const [name, l] of Object.entries(m.ctx?.leftLists || {})) out[name] = { count: l.count, sort: l.sort, keep: l.keep, ...(l.now ? now(l.now) : {}) };
  for (const [name, l] of m.ctx?.lists || []) out[name] = { count: l.count(), sort: l.sort?.() || null, keep: l.keep?.() || null, ...now(l.count) };
  return Object.keys(out).length ? out : null;
}
/** Taken before the page on screen (if any) is cleaned up: its lists are kept, or handed to its live refresh. */
function takeLists(s, { live, back }) {
  const key = `${routeKey(s)}|${queryKey(s.query)}`;
  const m = mounted?.ctx || mounted?.held ? mounted : null;
  const was = m ? `${m.key}|${m.ctx ? queryKey(m.ctx.query) : m.queryKey}` : null; // (its own filters: m.queryKey may be the next page's by now)
  // (one that waits to try again: the lists of the page still on screen)
  const lists = m?.held ? m.lists && Object.fromEntries(Object.entries(m.lists).map(([name, l]) => [name, { count: l.now ? l.now() : l.count, sort: l.sort, keep: l.keep }])) : m ? listsOf(m, live) : null;
  if (live) return was === key ? lists : null;
  if (!session.status()?.signedIn) { leftLists.clear(); return null; } // (another account starts with none)
  if (lists) {
    leftLists.delete(was);
    leftLists.set(was, lists);
    if (leftLists.size > LISTS_KEPT) leftLists.delete(leftLists.keys().next().value);
  }
  // (a copy: what the page takes from it is there again at the next Back)
  return back && leftLists.has(key) ? { ...leftLists.get(key) } : null;
}

/** The page a normal link to s was followed from, one step Back from it (ctx.cameFrom), or null. One built again keeps its own. */
function openedFrom(s, { live, back, over }) {
  const m = mounted;
  if (!m) return null;
  if (live || (!back && m.key === routeKey(s) && (m.ctx ? queryKey(m.ctx.query) : m.opened) === queryKey(s.query))) return m.hash === globalThis.location.hash ? m.cameFrom : null;
  return back || over || BARE.has(m.id) ? null : { page: m.id, car: m.car };
}

/** The zone for pages without a car: the last car's, else this browser's. zoneHeard: a car has said its zone. */
let zoneHeard = false;
let fallbackZone = Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
export const setFallbackZone = (tz) => { if (tz) { fallbackZone = tz; zoneHeard = true; } };
// how long the first page of a visit waits for the car whose zone its times are in
const ZONE_MS = 1500;
export const defaultZone = () => fallbackZone;

// The period a warm and the mount after it share: a warm's period is taken by the next mount of the same address
// within PERIOD_KEEP_MS, so the page asks for the very reads that were warmed (a "now" taken 40 ms later is another
// address, read a second time); any other mount resolves its own, and so does every live refresh (a drive that began
// since would be missing). A warm that comes after the mount (the page's car came from a kept answer, the warm waited
// for the network's) takes the mount's the same way
const PERIOD_KEEP_MS = 10000;
let warmedPeriod = null; // { key, at, period }
let mountPeriod = null;  // the same, of the last mount
function periodOf(s, info, tz, { warming = false, live = false } = {}) {
  if (!showsPeriod(info, s.car)) return null;
  const key = JSON.stringify([s.page, s.car, s.period ?? null, info.period, tz]);
  const recent = (p) => (p && p.key === key && Date.now() - p.at < PERIOD_KEEP_MS ? p : null);
  const kept = live ? null : recent(warmedPeriod) || (warming ? recent(mountPeriod) : null);
  const made = kept || { key, at: Date.now(), period: resolvePeriod(s.period ?? { preset: info.period }, { now: api.now(), tz, fallback: info.period }) };
  if (warming) warmedPeriod = made;
  else { warmedPeriod = null; mountPeriod = made; }
  return made.period;
}

// A page whose period ends now ("Last 30 days") and that stays open into another day is built again for the new days,
// once nobody is using it: no key, pointer or scroll for DAY_REST_MS (FIELD_REST_MS with a field in use), no dialog or
// menu open, no text half written.
const DAY_LOOK_MS = 15000;
const DAY_REST_MS = 60000;
const FIELD_REST_MS = 600000; // a field keeps the focus long after it was used: it holds the page back this long
let usedAt = -Infinity;
for (const t of ['pointerdown', 'pointermove', 'keydown', 'wheel', 'touchmove']) globalThis.addEventListener?.(t, () => { usedAt = performance.now(); }, { passive: true, capture: true });
function inUse() {
  if (performance.now() - usedAt < DAY_REST_MS || scrolling()) return true;
  if (document.querySelector('dialog[open], [popover]:popover-open')) return true;
  const a = document.activeElement;
  if (performance.now() - usedAt < FIELD_REST_MS && a?.matches?.('input, textarea, select, [contenteditable]') && frame.view().contains(a)) return true;
  return [...frame.view().querySelectorAll('textarea')].some((x) => x.value !== x.defaultValue);
}

// Units or the account's time zone chosen in another tab (core/prefs.js, putUnits): the page is built again in them, in
// this one place. Not while a number typed on it would then be read in another unit: a dialog, a form half filled, or
// anything typed on a settings page or in the place editor, or a number in a field that is still in use. (Words that
// only narrow a list are no reason to wait.) Nor while something is being saved: the page built again would show what
// was there before.
const followed = () => mounted?.gated && !BARE.has(mounted.id);
function typing() {
  if (!followed()) return false;
  if (document.querySelector('dialog[open], [popover]:popover-open')) return true;
  if (mounted.scope.saves > 0) return true;
  const s = state.current(), isForm = !takesStale(s.page) || isEditor(s);
  return [...frame.view().querySelectorAll(CONTROLS)].some((el) => (isForm || el.closest('form') || (el.type === 'number' && el === document.activeElement)) && changedByReader(el) && !leftAsDrawn(el));
}
// (a table sets the picker of its order itself, and a list with nothing chosen in it shows its first line: neither is
// something the reader typed)
function leftAsDrawn(el) {
  if (el.tagName !== 'SELECT') return false;
  if (el.matches('.tbl-sort-pick')) return true;
  const all = [...el.options];
  return !all.some((o) => builtWith(o, 'selected') ?? o.defaultSelected) && el.selectedIndex === all.findIndex((o) => !o.disabled);
}
// the filters an address holds as they were typed, in the units shown: the same distance and speed in the new ones
const TYPED = { drives: { min_distance: 'distance', min_speed: 'speed' } };
function unitsChange() {
  if (!followed()) return null;
  const s = state.current();
  const was = Object.entries(TYPED[s.page] || {}).map(([k, kind]) => [k, kind, toMetric(s.query?.[k], kind)]).filter(([, , v]) => v != null);
  return () => {
    if (was.length) {
      const patch = Object.fromEntries(was.map(([k, kind, v]) => [k, String(Math.round(convert(v, kind) * 100) / 100)]));
      if (mounted.ctx) mounted.ctx.setQuery(patch); else state.setQuery(patch);
    }
    reload();
  };
}

/** Start following the address. Call once, after the frame exists. */
export function startRouter() {
  // Back / Forward: the browser's own scroll restore is off (it would act on the page before the new one has any height);
  // the router puts the page where it was left once the page is tall enough (see restoreScroll). The listener comes
  // before startRouting's, so the flag is set when the address change reaches onState.
  try { globalThis.history.scrollRestoration = 'manual'; } catch { /* a browser without it */ }
  globalThis.addEventListener('popstate', () => {
    popped = true;
    setTimeout(() => { popped = false; }, 0);
    // Back / Forward between two places of the page on screen (its #section, or none): the page stays, and the browser
    // does not restore the place any more; a #section is scrolled to by shared/state.js. An address with no kept place
    // was left at its top (a page opened at the top fires no scroll), so Back puts it at the top.
    if (mounted?.drawn && state.sameRoute(globalThis.location) && globalThis.location.hash.length <= 1) {
      restoreScroll(left.get(addressNow()) ?? 0, mounted);
    }
  });
  globalThis.addEventListener('scroll', () => { if (mounted?.drawn && mounted.key === routeKey(state.current())) left.set(addressNow(), globalThis.scrollY); }, { passive: true });
  state.subscribe((s) => queueMicrotask(() => onState(s)));
  state.startRouting();
  watchLinks(warm);
  followUnits({ typing, change: unitsChange });
  // the first page's module, car and first reads load while the session is checked, not after it (a signed-out
  // browser's reads come back 401 and are forgotten; the sign-in page shows as it would). A browser with no note that it
  // was signed in reads nothing, but its page's files are asked for all the same: they are the same for everyone
  const first = state.current();
  if (!first) return;
  if (signedInHint()) warm(first, { priority: 'auto' }).catch(() => {});
  else if (pageInfo(first.page) && !BARE.has(first.page)) pageFiles(first.page).catch(() => {}); // (mount() says what fails)
}

// The time zone of the car a page with no car takes its days from: the preferred one (Main car, else the last opened)
const zoneAmong = (items) => { const id = state.preferredCar(items); return items.find((c) => c.id === id)?.time_zone || null; };

// A link to s may be followed: load its page's module and style sheet, the chart library where it draws with it, its
// car, and the first reads the page asks for (with the same ctx mount() will get), so it draws at once. The reads of
// core/first-reads.js go out beside the module; the page's own prefetch(ctx) takes those and adds what follows from them.
// reads: options for all of them (the first page of a visit wants them now, not at a link's low priority)
async function warm(s, reads = null) {
  const id = s.page;
  const info = pageInfo(id);
  if (!info || BARE.has(id) || getMe()?.two_step_setup_only) return; // (behind the wall nothing is read ahead)
  const modP = pageFiles(id);
  // a file that fails while the car is still being read is not an error nobody handles: whoever warms waits for
  // modP below and takes its failure there (and the page itself loads the file again, see mount())
  modP.catch(() => {});
  chartFiles(id);
  // (its faces too: in before the page is drawn, so its text does not swap under the reader)
  if (LIGHT.has(id)) loadLight();
  if (MONO.has(id)) loadMono();
  let car = null;
  if (s.car) {
    // a car page may show a map: its tile settings, as core/map.js reads them
    api.prefetch('maps/config', null, { maxAgeMs: 300000 });
    car = await api.prefetch(api.apiPath`cars/${s.car}`, null, { maxAgeMs: 15000 });
    if (!car) return;
  }
  // who is signed in, before anything else is read: the units, the time zone and what the account may see are in the
  // reads' addresses. On the first page the check is under way: the page's mount, queued before this, began it
  await null;
  const who = session.status() ?? await Promise.resolve(session.pending()).catch(() => null);
  if (!who?.signedIn || getMe()?.two_step_setup_only) return; // (nothing to read, or the page says what is wrong)
  const ahead = prefetchApi(api, reads);
  let zone = car?.time_zone || fallbackZone;
  // (a page with a period but no car: the days of the preferred car, as mount() works them out)
  if (!car && info.period) zone = zoneAmong((await ahead.page('cars', { sort: 'custom', limit: 50 }, { maxAgeMs: 60000 }))?.items || []) || fallbackZone;
  if (!session.status()?.signedIn) return; // (signed out meanwhile)
  const tz = shownZone(zone); // the account's own zone when it chose one
  const period = periodOf(s, info, tz, { warming: true });
  const ctx = {
    id, info, state: s, query: s.query, car, carId: s.car, tz, period, params: period ? periodParams(period) : {},
    api: ahead, me: getMe(), prefs: getPrefs(), admin: isAdmin(), prefetching: true,
  };
  firstReads(id, ctx).catch(() => {}); // (the page asks for them itself)
  const mod = await modP;
  if (typeof mod.prefetch === 'function') await mod.prefetch(ctx);
}

/** Build the current page again (after signing in, after a change that affects everything). */
export function reload() { const s = state.current(); mount(s, { keepScroll: true }); }

function onState(s) {
  if (s !== state.current()) return; // a newer change is on its way
  if (mounted && mounted.key === routeKey(s)) {
    const qk = queryKey(s.query);
    if (qk === mounted.queryKey) {
      // the same filters, or the page set them itself (ctx.setQuery). An address that says the same in other words took
      // the page's word that it is ready away (state.navigate), and nothing else would give it back
      if (mounted.saidReady) markReady(mounted.id);
      return;
    }
    mounted.queryKey = qk;
    const onQuery = mounted.instance?.onQuery || mounted.mod?.onQuery;
    // (not a page that shows an error, or that could not be read yet: that one is built from the start)
    if (onQuery && !mounted.held && !mounted.failed) {
      // back / forward between filters: the page updates itself, and is ready again once onQuery resolves
      const m = mounted;
      m.ctx.query = s.query;
      m.ctx.state = s;
      Promise.resolve().then(() => onQuery(s.query, m.ctx))
        .then(() => { if (mounted === m) markReady(m.ctx.id); }, (e) => { if (mounted === m) m.ctx.fail(e); });
      return;
    }
  }
  // (another drive or charge of the car is another page: Prev / Next open it at its top)
  const samePage = mounted && mounted.ctx?.id === s.page && mounted.ctx?.carId === s.car
    && mounted.ctx.state?.drive === s.drive && mounted.ctx.state?.charge === s.charge;
  mount(s, { keepScroll: samePage });
}

/** One function that runs both (each may be missing), or null. */
const both = (a, b) => (a || b ? () => { a?.(); b?.(); } : null);

// keep: a live refresh builds the new page off screen first (see stageView), so the old page's own clean-up
// (charts and maps it removes) waits until the new one takes its place; its requests and events stop at once
function unmountCurrent(keep = false) {
  if (!mounted) return null;
  const m = mounted;
  mounted = null;
  m.tracker?.stop();
  m.release();
  m.scope.abort();
  const finish = () => {
    try { m.instance?.unmount?.(); } catch (e) { console.error(e); }
    for (const f of m.cleanups.splice(0).reverse()) { try { f(); } catch (e) { console.error(e); } }
  };
  // (a live refresh that failed was never on screen: nothing of it is kept for the one that tries again)
  if (keep && !m.held) return finish;
  if (!keep) closeDialogs();
  finish();
  return null;
}

// A live refresh (ctx.refresh: a drive or charge started or ended) builds the page again in an invisible box of
// the view's size, and puts it in the view in one step once it is drawn and has stopped changing: the old page
// stays on screen until then, so nothing goes away, shows a loading skeleton, and comes back.
let staged = null;   // { stage, commit, drop, hold }
// keepOld: a newer live refresh takes over, and the page still on screen is cleaned up when that one commits
function dropStage(keepOld = false) { const f = staged?.drop(keepOld) || null; staged = null; return f; }
// The controls of a page, each with a key that stays the same when the page is built again: its name, id or label,
// and its place among the controls with that key.
const CONTROLS = 'input, select, textarea';
// what a control said at its last `change`: chosen, or typed to the end, not half typed
const chosen = new WeakMap();
const saysNow = (el) => `${el.checked}|${el.value}`;
globalThis.addEventListener?.('change', (e) => { if (e.target?.matches?.(CONTROLS)) chosen.set(e.target, saysNow(e.target)); }, { capture: true });
function controlKeys(root) {
  const seen = new Map();
  return [...root.querySelectorAll(CONTROLS)].map((el) => {
    const k = `${el.tagName}|${el.type}|${el.name || el.id || el.getAttribute('aria-label') || ''}`;
    const n = seen.get(k) || 0;
    seen.set(k, n + 1);
    return [el, `${k}|${n}`];
  });
}
// (what the page built a control with is what h() set, builtWith; the markup's defaults for a control it left alone)
function changedByReader(el) {
  if (el.type === 'file' || el.type === 'password' && !el.value) return false;
  if (el.tagName === 'SELECT') return [...el.options].some((o) => o.selected !== (builtWith(o, 'selected') ?? o.defaultSelected));
  if (el.type === 'checkbox' || el.type === 'radio') return el.checked !== (builtWith(el, 'checked') ?? el.defaultChecked);
  if (el.type === 'hidden' || el.type === 'button' || el.type === 'submit') return false;
  return el.value !== (builtWith(el, 'value') ?? el.defaultValue);
}
function readerChanges(view) {
  const active = document.activeElement;
  const out = new Map();
  for (const [el, key] of controlKeys(view)) {
    if (!changedByReader(el) && el !== active) continue;
    const c = { el, focus: el === active, changed: changedByReader(el) };
    if (el.tagName === 'SELECT') c.value = el.value;
    else if (el.type === 'checkbox' || el.type === 'radio') c.checked = el.checked;
    else { c.value = el.value; try { c.sel = [el.selectionStart, el.selectionEnd, el.selectionDirection]; } catch { /* no selection */ } }
    out.set(key, c);
  }
  return out;
}
function putBack(view, kept) {
  if (!kept.size) return;
  for (const [el, key] of controlKeys(view)) {
    const c = kept.get(key);
    if (!c || el.disabled && !c.changed) continue;
    if (c.changed) {
      const isBox = 'checked' in c;
      if (isBox ? el.checked === c.checked : el.value === c.value) { /* the new page has it already */ } else {
        if (isBox) el.checked = c.checked; else el.value = c.value;
        // the page's own handlers (a search that filters, a total that adds up) hear it as they hear the reader
        el.dispatchEvent(new Event(isBox || el.tagName === 'SELECT' ? 'change' : 'input', { bubbles: true }));
      }
    }
    if (c.focus) {
      el.focus?.({ preventScroll: true });
      if (c.sel && c.sel[0] != null) { try { el.setSelectionRange(c.sel[0], c.sel[1], c.sel[2]); } catch { /* no selection */ } }
    }
  }
}

// a page that never says ready (nor fails) takes the old one's place this long after its mount returned
const STAGE_MS = 12000;
// a page a live refresh put on screen stays at least as long as it took to come, at most this long, before the next live
// refresh: the controls of the page on screen are dead while the next one is built
const REST_MS = 10000;
// What a page could not get is asked for again this long after (then twice as long, up to a minute), and at once when
// the live stream opens: the server is back
const AGAIN_MS = 2000;
const AGAIN_MAX_MS = 60000;
// an answer that stays as it is (signed out, not allowed, not there), or a file that reloading the tab may bring
const isFinal = (err) => [401, 403, 404].includes(err?.status) || isPageFailed(err);
/**
 * Runs f(tries) once: f(tries + 1) when the wait after that many tries is over (a tab nobody looks at waits until it is
 * looked at), or f(0) as the live stream opens or the browser is online again. tries null: only as they are. Not after
 * `signal` aborts.
 */
function tryAgain(tries, signal, f) {
  if (signal.aborted) return;
  let due = false, timer = 0;
  const offs = [];
  const stop = () => { clearTimeout(timer); for (const off of offs.splice(0)) off(); };
  const run = () => { due = true; if (document.hidden) return; stop(); f(tries + 1); };
  if (tries != null) timer = setTimeout(run, Math.min(AGAIN_MAX_MS, AGAIN_MS * 2 ** tries));
  // (not within the stream's own event: a page that is left ends its part of the stream)
  const back = () => { stop(); setTimeout(() => { if (!signal.aborted) f(0); }, 0); };
  offs.push(api.on('events', (info) => { if (info.state === 'open') back(); }));
  offs.push(on(globalThis, 'online', back));
  offs.push(on(document, 'visibilitychange', () => { if (due) run(); }));
  signal.addEventListener('abort', stop, { once: true });
}
// onSwap runs as soon as the new page is in the view: what it draws later goes there, not into the stage taken away
// (saving: whether the page on screen still saves something the reader did while this one was built)
function stageView(view, finishOld, onSwap, saving) {
  // the old page's clean-up is let go of once it is handed on or run: the new page keeps this stage as long as it
  // lives, and would keep the page before it, and that one the page before, each with everything it drew
  const takeOld = () => { const f = finishOld; finishOld = null; return f; };
  const r = view.getBoundingClientRect();
  const stage = h('div', { class: view.className + ' view-stage', 'aria-hidden': 'true', inert: '' });
  Object.assign(stage.style, {
    position: 'fixed', top: '0', left: `${r.left}px`, width: `${r.width}px`, boxSizing: 'border-box', height: '100vh', overflow: 'hidden',
    visibility: 'hidden', pointerEvents: 'none', zIndex: '-1',
  });
  document.body.append(stage);
  let done = false, ready = false, held = false, quietT = 0, maxT = 0, mo = null;
  const end = () => { done = true; clearTimeout(maxT); clearTimeout(quietT); mo?.disconnect(); stage.remove(); if (staged?.stage === stage) staged = null; };
  function commit() {
    if (done || held) return;
    // while the page scrolls the swap waits for the scroll to rest: the new page puts its maps and charts on screen in one task
    if (scrolling()) { clearTimeout(quietT); quietT = setTimeout(commit, SCROLL_REST_MS); return; }
    // while the page on screen saves, the swap waits for its answer: a change not saved yet would be put into the new
    // page and sent a second time
    if (saving()) { clearTimeout(quietT); quietT = setTimeout(commit, 200); return; }
    const nodes = [...stage.childNodes];
    // (moved to another place in the document, a box that scrolls is at its top again: a long list's stays at its row)
    const boxes = [...stage.querySelectorAll('.vl-box')].map((e) => [e, e.scrollTop]).filter(([, y]) => y > 0);
    end();
    // what the reader typed or chose in the page on screen is put into the same controls of the new page
    const kept = readerChanges(view);
    // a list opened to all its rows, also while the new page was built (core/table.js firstRows)
    const openLists = new Set([...view.querySelectorAll('[data-list-open]')].map((e) => e.dataset.listOpen));
    // a note the reader folded open (.tbl-more)
    const folds = [...view.querySelectorAll('.tbl-more')].map((e) => e.open);
    // the control that had the focus: the same place in the new page gets it back
    const path = [];
    for (let e = document.activeElement; e && e !== view && view.contains(e); e = e.parentElement) path.unshift([...e.parentElement.children].indexOf(e));
    holdScroll(view);
    view.replaceChildren(...nodes);
    for (const [e, y] of boxes) e.scrollTop = y;
    onSwap();
    if (openLists.size) for (const b of view.querySelectorAll('[data-show-all]')) if (openLists.has(b.dataset.showAll)) b.click();
    if (folds.includes(true)) view.querySelectorAll('.tbl-more').forEach((e, i) => { if (folds[i]) e.open = true; });
    putBack(view, kept); // (the page's own handlers may draw)
    setStale(false); // the page built again has checked answers only
    takeOld()?.();
    if (path.length) {
      let e = view;
      for (const i of path) e = e?.children[i];
      e?.focus?.({ preventScroll: true });
    }
  }
  // The page's mount returned. One that is not ready yet stays off screen until it says ready or fails, however long its
  // reads take (a busy server, a computer that slept): the old page is never swapped for an empty one. One that says
  // neither is shown after STAGE_MS, once it has no request under way and has drawn something.
  function mounted(busy) {
    if (done || ready || held) return;
    maxT = setTimeout(() => { if (busy() > 0 || !stage.hasChildNodes()) mounted(busy); else commit(); }, STAGE_MS);
  }
  // after ready: wait until the new page has stopped changing (charts drawn, late parts loaded)
  // and has no request of its own under way (a route or a list that loads after ready), at most 6 s
  function settle(busy = () => 0) {
    if (done || held) return;
    ready = true;
    clearTimeout(maxT);
    const later = setTimeout(() => commit(), 6000);
    const again = () => {
      clearTimeout(quietT);
      quietT = setTimeout(() => { if (busy() > 0) { again(); return; } clearTimeout(later); commit(); }, 200);
    };
    mo = new MutationObserver(again);
    mo.observe(stage, { subtree: true, childList: true, attributes: true, characterData: true });
    again();
  }
  const drop = (keepOld) => { if (done) return null; end(); const f = takeOld(); if (keepOld) return f; f?.(); return null; };
  // what is in it failed: it never goes on screen. It stays, with the old page's clean-up, until another takes over
  const hold = () => { held = true; clearTimeout(maxT); clearTimeout(quietT); mo?.disconnect(); };
  staged = { stage, commit, mounted, settle, drop, hold };
  return staged;
}

// A page drawn for the first time (not a live refresh) is built in an invisible box of the view's size too, while the
// view shows the loading skeleton, and put in the view in one step when it says it is ready (or after FIRST_MS, a
// slow page: what it draws after that is drawn in place). Its parts come in one by one as their answers arrive; on
// screen they would each push what is under them down (a phone: the page jumps while it loads). Charts and maps
// that land near the screen are drawn in the box; the rest when they come near once in place (shared/lazy.js).
const FIRST_MS = 3000;
const NOTICES_MS = 3000;
function firstStage(view, onCommit) {
  // drawn in the view itself, hidden (with the footer) while it is built, under a copy of the skeleton laid over it:
  // the page lays itself out part by part as on screen, and putting it in place is only showing it (moving a whole
  // page in from a box laid it all out again at once, and a live update that came in meanwhile was drawn over the
  // answers it was ready with)
  const root = document.documentElement;
  const r = view.getBoundingClientRect();
  // laid over the page (data-snap-over, data-nosnap): its coming and going is no change for the whole-pixel snap
  // (inert: its copies of links and fields are nobody's to click, and the key Tab goes past them)
  const cover = h('div', { class: view.className + ' view-cover', 'aria-hidden': 'true', inert: '', 'data-snap-over': '', 'data-nosnap': '' }, [...view.childNodes].map((n) => n.cloneNode(true)));
  Object.assign(cover.style, {
    position: 'absolute', top: `${r.top + window.scrollY}px`, left: `${r.left + window.scrollX}px`, width: `${r.width}px`, boxSizing: 'border-box',
    minHeight: '0', pointerEvents: 'none', zIndex: '1',
  });
  document.body.append(cover);
  root.setAttribute('data-building', '');
  let done = false;
  const maxT = setTimeout(() => commit(), FIRST_MS);
  const end = () => { done = true; clearTimeout(maxT); cover.remove(); root.removeAttribute('data-building'); };
  function commit() {
    if (done) return;
    end();
    onCommit();
  }
  const drop = () => { if (!done) end(); };
  return { stage: view, commit, drop };
}

// What pages save goes on after they are left, but only for the person who did it: signing out ends it, and nothing that
// waits its turn is sent any more (it would go out as whoever signs in next). signOut() waits a moment for it first.
let lasting = api.scope();
session.onSession(({ signedIn }) => { if (!signedIn) { lasting.abort(); lasting = api.scope(); } });
const LAST_SAVES_MS = 3000;
session.beforeSignOut(() => Promise.race([Promise.allSettled([...underWay].map((w) => w.done)), new Promise((r) => { setTimeout(r, LAST_SAVES_MS); })]));

// What pages are saving now: { id, left(), done }, the page, whether another one took its place meanwhile, the save
const underWay = new Set();
const lateSaves = (id = null) => [...underWay].some((w) => (id == null || w.id === id) && w.left());
// A page that was left (or is being built again) has saved its last: the page there now read its data before that
function savedLate(id) {
  if (!session.status()?.signedIn || lateSaves() || !mounted || isEditor(state.current()) || (mounted.id !== id && !takesStale(mounted.id))) return;
  if (mounted.ctx) mounted.ctx.refresh(); else mounted.changed = true;
}

// A page's API client that also counts its requests under way (a live refresh waits for them, see stageView).
// With a tracker its reads may take kept answers at once until the page is drawn (api.staleTracker). It counts what the
// page is saving too (saves): its own writes, and any promise given to saving(), as a queue of changes. The page is not
// built again until they are done.
// A write is not cut off as the page is left. The page can't say any more that it was refused: a note does, and the page
// gets an AbortError, as for a read that was cut off. untilLeft has the writes that do end with the page (a command to
// the car, a part of an upload); the sign-in and set-up pages have those only. gone(): the page is off the screen.
function counted(sc, tracker, id, gone) {
  let n = 0, saves = 0, toldOut = false;
  const mine = lasting;
  const track = (p) => { n++; const off = () => { n--; }; p.then(off, off); return p; };
  const count = (p) => { saves++; const off = () => { saves--; }; p.then(off, off); return p; };
  const saving = (p) => {
    const w = { id, left: () => sc.aborted, done: p };
    underWay.add(w);
    const off = () => { underWay.delete(w); if (sc.aborted) savedLate(id); };
    count(p).then(off, off);
    return p;
  };
  const page = pageInfo(id)?.title || 'the page before';
  const refused = (method, e) => {
    const why = e?.fields ? Object.values(e.fields).join(' ') : errorWords(e).text;
    flash(method === 'POST' ? `What you did on “${page}” did not work: ${why}` : `Your change on “${page}” was not saved: ${why}`, { kind: 'error' });
  };
  const write = async (method, path, body, o) => {
    // (a control used while the page is built again behind it: what it saves is not put into the new page as well)
    // (not one that is still being typed in: the save is another control's then)
    const at = document.activeElement;
    const by = sc.aborted && !gone() && at?.matches(CONTROLS) && chosen.get(at) === saysNow(at) ? at : null;
    const now = by && saysNow(by);
    const dlg = pageDialogs().pop(); // (the one it is saved from, if any)
    try {
      const r = await mine.send(method, path, body, o);
      if (by && saysNow(by) === now) settled(by);
      return r;
    } catch (e) {
      if (mine.aborted && api.isAbort(e)) {
        if (!toldOut) flash(`You were signed out before your last change on “${page}” was done: it may not be saved.`, { kind: 'error' });
        toldOut = true;
        throw e;
      }
      // (a dialog stays while the page under it is built again, and says it itself; one whose page was left is closed)
      if (!sc.aborted || api.isAbort(e) || dlg?.open || (!gone() && document.querySelector('dialog[open]'))) throw e;
      refused(String(method).toUpperCase(), e);
      // (a switch or a list put into the new page would send what was refused once more)
      if (by && !gone() && (by.tagName === 'SELECT' || by.type === 'checkbox' || by.type === 'radio') && saysNow(by) === now) settled(by);
      throw new DOMException('The page was left.', 'AbortError');
    }
  };
  const verbs = (f) => ({
    send: f,
    post: (path, body, o) => f('POST', path, body, o),
    put: (path, body, o) => f('PUT', path, body, o),
    patch: (path, body, o) => f('PATCH', path, body, o),
    del: (path, o) => f('DELETE', path, undefined, o),
  });
  const untilLeft = verbs((...a) => count(sc.send(...a)));
  const st = (o) => (tracker?.open ? { ...o, stale: tracker } : o);
  return {
    ...sc,
    get busy() { return n; },
    get saves() { return saves; },
    saving,
    get aborted() { return sc.aborted; },
    /** Off the screen: left, not only being built again (aborted is true for both). */
    get left() { return gone(); },
    get: (path, params, o) => track(sc.get(path, params, st(o))),
    page: (path, params, o) => track(sc.page(path, params, st(o))),
    list: (path, params, o) => { const l = sc.list(path, params, st(o)); const all = l.all.bind(l); return Object.assign(l, { all: (...b) => track(all(...b)) }); },
    pager: (path, params, o) => sc.pager(path, params, st(o)),
    ...(BARE.has(id) ? untilLeft : verbs((...a) => saving(write(...a)))),
    untilLeft,
  };
}

// pages/<id>.css: on while the page is mounted, off (kept) once it is left, see pageSheet(); resolves when it has
// loaded (no unstyled flash)
function pageCss(id) { return pageSheet(id, pageSheetHref(id)); }
const dropCss = pageSheetsOff;

// wall: the account may only set two-step sign-in up (core/session.js gate): its page is shown at every address
// retried (a live mount after a failure): { tries: how many failed since the server was last heard to be there, lists:
// the lists the failed page was given, over: what is on screen is this page's error, not the page }
async function mount(s, { keepScroll = false, live = false, wall = false, retried = null } = {}) {
  const my = ++seq;
  const restoreY = popped && !keepScroll && !live ? left.get(addressNow()) ?? null : null;
  const back = popped, over = replaced; // (over: in place of the entry of the page before)
  popped = replaced = false;
  // the wall page is no car's and no period's: it loads nothing of the address it stands at
  if (wall) s = { ...s, car: null, period: null };
  const listsLeft = retried ? retried.lists && { ...retried.lists } : takeLists(s, { live, back });
  const listsGiven = listsLeft && { ...listsLeft }; // (the page takes from its own)
  const cameFrom = openedFrom(s, { live, back, over });
  const refreshing = live && !retried?.over; // the page itself is on screen, not its error
  // (the clean-up of what was there is handed to the stage alone: this page's own functions must not hold it)
  let finishOld = both(dropStage(live), unmountCurrent(live));
  if (!live) {
    unitsNow(); // (nothing typed is left to read in the old ones)
    unready(); setStale(false); forgetSorts();
    if (LIGHT.has(s.page)) loadLight();
    if (MONO.has(wall ? 'two-step-setup' : s.page)) loadMono();
  }
  // the page builds itself again for its own address (Places' list and its editor): the control that had the
  // focus goes away with the old drawing (or lost it already, a Save button disabled while its request ran), and
  // the focus must not be left on <body>: the page gets it, as on a move to another page
  const had = !live && keepScroll ? document.activeElement || document.body : null;
  const focusWas = had && (had === document.body || frame.view().contains(had)) ? had : null;
  const focusBack = () => {
    if (!focusWas || !alive() || (focusWas !== document.body && focusWas.isConnected)) return;
    if (!document.activeElement || document.activeElement === document.body) frame.view().focus({ preventScroll: true });
  };
  const id = wall ? 'two-step-setup' : s.page;
  // (staging: a live refresh not on screen yet)
  let shownOnce = false, refreshAsked = false, refreshWaits = false, staging = live, restUntil = 0;
  // a refresh asked for before this page was ready and on screen: now that it is both
  const askedRefresh = () => {
    if (!refreshAsked || !shownOnce || staging) return;
    refreshAsked = false;
    setTimeout(() => rec.ctx.refresh(), 0);
  };
  const startedAt = performance.now();
  const onSwap = () => {
    view = frame.view();
    if (rec.ctx) rec.ctx.view = view;
    staging = false;
    if (!refreshing && shownOnce) sayReady(); // (over an error: ready once it is what is on screen)
    const now = performance.now();
    restUntil = now + Math.min(now - startedAt, REST_MS);
    askedRefresh();
  };
  const st = live ? stageView(frame.view(), finishOld, onSwap, () => lateSaves(id)) : null;
  finishOld = null;
  let view = st ? st.stage : frame.view();
  let first = null; // the first draw's box (firstStage), once the page module is in
  const shown = () => { if (st) st.commit(); first?.commit(); };
  const info = pageInfo(id);
  // the dock's period bar is there from the first paint on a page with a period (core/frame.js fills it in)
  if (!live) {
    const withPeriod = showsPeriod(info, s.car);
    document.documentElement.toggleAttribute('data-has-period', withPeriod);
    if (!BARE.has(id)) {
      const zone = getAccountZone() || (zoneHeard ? fallbackZone : null);
      frame.opening(info?.parent || id, withPeriod ? resolvePeriod(s.period ?? { preset: info.period }, { now: api.now(), tz: zone || fallbackZone, fallback: info.period }) : null, zone);
    }
  }
  // the first page of a visit waits for the notices bar (at most NOTICES_MS) before it shows its skeleton and itself:
  // a bar that came in after them would push the whole page down
  const noticesIn = firstMount && !BARE.has(id) ? Promise.race([noticesLoaded, new Promise((r) => { setTimeout(r, NOTICES_MS); })]) : null;
  // kept answers at once for the first reads (after a reload: the service worker's); the page is built again
  // in place when one of them changed
  const tracker = !live && takesStale(id) && !isEditor(s) ? api.staleTracker({
    // only a page the service worker serves: with none (the first visit, a browser without one) the worker's
    // answer would be a second request for the same read to the server
    worker: firstMount && !!globalThis.navigator?.serviceWorker?.controller,
    onStale: () => { if (alive()) setStale(true); },
    onFresh: ({ changed, failed }) => {
      if (!alive()) return;
      if (changed) rebuild();
      else if (failed) checkAgain(0);
      else setStale(false);
    },
  }) : null;
  let gone = false; // the page is off the screen (one being built again stays on it until the new one is in)
  const scope = counted(api.scope(), tracker, id, () => gone);
  const cleanups = [() => { gone = true; }];
  // the page is built in one go from kept answers: the whole-pixel snap runs once, when it is drawn (core/snap.js)
  // (gated: the session was asked, so the units are the person's; a live refresh keeps a page on screen that has them)
  const rec = { id, car: s.car ?? null, key: routeKey(s), queryKey: queryKey(s.query), opened: queryKey(s.query), cameFrom, hash: globalThis.location.hash, ctx: null, instance: null, mod: null, cleanups, scope, tracker, release: holdSnap(),
    gated: live, saidReady: refreshing && document.documentElement.dataset.ready === id };
  mounted = rec;
  const alive = () => mounted === rec && my === seq;
  const sayReady = () => { rec.saidReady = true; markReady(id); };
  const rebuild = () => { if (rec.ctx) rec.ctx.refresh(); else rec.changed = true; }; // (the page gets it once it is there)
  // one small read of what the page needs: whether the server can be asked at all
  const probe = () => scope.get(s.car ? api.apiPath`cars/${s.car}` : 'maps/config', null, { fresh: true, timeoutMs: 10000 });
  // kept answers on screen that could not be checked: the page is built again, once the server answers
  const checkAgain = (tries) => tryAgain(tries, scope.signal, async (n) => {
    try { await probe(); } catch (e) { if (!isFinal(e)) { checkAgain(n); return; } }
    if (alive()) rebuild();
  });
  const mountAgain = (tries, over) => { if (alive()) mount(state.current(), { keepScroll: true, live: true, retried: { tries, over, lists: listsGiven } }); };
  // A live refresh that could not get its page leaves the one on screen as it is (that one's own requests ended as the
  // refresh began, so the first wait is short) and tries again. True when it does: the failure is not shown then.
  const holdBack = (err) => {
    if (rec.held) return true;
    if (!st || !staging || isFinal(err)) return false;
    rec.held = true;
    rec.lists = listsGiven;
    if (refreshing) rec.drawn = true; // (the page on screen is the one whose place Back must find)
    st.hold();
    rec.release();
    tryAgain(retried?.tries ?? 0, scope.signal, (n) => mountAgain(n, !refreshing));
    return true;
  };

  document.documentElement.dataset.screen = BARE.has(id) ? 'bare' : 'app';
  view.setAttribute('aria-busy', 'true');

  // a new page opens at its top: once, when its skeleton (or, without one, the page) goes in, never after its mount
  // returns (a page that goes on loading after it is shown would throw the reader back up the page)
  let topped = false;
  const toTop = () => { if (keepScroll || live || topped) return; topped = true; dropHold(); window.scrollTo(0, 0); };
  // From here on the place the reader scrolls to is kept for Back, and Back's own place is found again: once, as the page
  // says it is ready (a page with a map goes on for a while after that, and its reader may have left by then), or when
  // its mount is over
  let placed = false;
  // (a slow page is on screen before it is ready: a reader who uses it by then is left where they are)
  let used = false, unwatch = () => {};
  const watchReader = () => {
    if (placed || !(restoreY > 0)) return;
    const use = () => { used = true; }, evs = ['wheel', 'touchstart', 'keydown', 'mousedown'];
    for (const e of evs) globalThis.addEventListener(e, use, { passive: true });
    unwatch = () => { for (const e of evs) globalThis.removeEventListener(e, use); };
    cleanups.push(unwatch);
  };
  const findPlace = () => {
    if (placed) return;
    placed = true;
    unwatch();
    rec.drawn = true; // (a live refresh too: its page is the one whose place Back must find)
    toTop();
    if (!keepScroll && !live && !used && restoreY > 0 && location.hash.length <= 1) restoreScroll(restoreY, rec);
  };
  let shownCar = null; // the car once loaded: the trail of a page that fails before it is built names it
  const showError = (err, retry = () => mount(state.current(), { keepScroll: true })) => {
    if (!alive() || holdBack(err)) return;
    // failed before the page was built: the trail and the title are this page's, never the one before
    if (!rec.ctx && !refreshing) {
      frame.setCrumbs(frame.defaultCrumbs(s, info || null, shownCar));
      // (what is not there says so: the tab is not named after a page that is not shown)
      if (info && id !== 'not-found') docTitle(err?.status === 404 ? 'Not found' : info.title, shownCar?.name);
    }
    toTop(); // (an error panel is a short page: the window must not stay down where the page before was scrolled)
    // no answer, or a server that is busy or failing, may be over by the next try, stream or not: by the clock too. (What
    // it refused stays refused: only as the stream opens. No stream before it is known who is signed in.)
    const byClock = !isFinal(err) && (err?.status === 0 || err?.status === 429 || err?.status >= 500 || !session.status());
    replace(view, statePanel(errorState(err, { retry, page: true, home: id !== 'fleet' && !BARE.has(id), again: byClock })));
    rec.release();
    shown();
    frame.view().removeAttribute('aria-busy');
    focusBack();
    rec.saidReady = false;
    markFailed(id === 'not-found' ? 'not-found' : id);
    // the server is back, or the page heard of a change (ctx.refresh): it is built over its error, which stays until then
    if (isFinal(err) || rec.failed) return;
    rec.failed = true;
    tryAgain(byClock ? retried?.tries ?? 0 : null, scope.signal, (n) => mountAgain(n, true));
  };

  // where may this page be shown?
  let gate;
  try {
    gate = await session.gate(id, s.path + (location.search || '') + (location.hash || '')); // the section too (/help#licences)
  } catch (err) {
    if (!alive() || holdBack(err)) return;
    frame.update({ s, info, car: null, period: null });
    showError(err);
    return;
  }
  if (!alive()) return;
  rec.gated = true;
  if (gate.redirect) { replacing(); state.navigate(gate.redirect, { replace: true }); return; }
  if (gate.wall) { mount(s, { keepScroll: false, live: false, wall: true }); return; }

  if (id === 'not-found' || !info) {
    frame.update({ s, info: null, car: null, period: null });
    docTitle('Not found');
    showError(Object.assign(new api.ApiError({ status: 404, code: 'not_found', message: 'There is no page at this address.' })), null);
    return;
  }

  if (noticesIn) noticesIn.then(() => { if (alive() && !frame.view().hasChildNodes()) { replace(frame.view(), loadingPage(info.loading ?? 3)); toTop(); } });
  else if (!keepScroll || firstMount) { replace(view, loadingPage(info.loading ?? 3)); toTop(); }

  // the page module and its style sheet, asked for beside the car, not after it: a page opened without a link that
  // warmed it (the first one, Back, Forward) waits one round trip less. What fails is said below, once the car is in
  let asked = false;
  const load = () => {
    asked = true;
    // (a page left meanwhile: its file that failed must not load its address over the page opened since)
    return pageFiles(id).catch((e) => { if (alive()) throw e; return new Promise(() => {}); });
  };
  if (!live) chartFiles(id);
  const builtBefore = !buildChanged();
  const files = refreshing ? null : loadPage(load);
  files?.catch(() => {});

  // the car of a car page
  let car = null;
  if (s.car) {
    try {
      // (a kept record may be from before the last change: what the live stream said since goes over it)
      // (its `now` moves with every contact and no page shows it from here: one that shows the state asks /now itself,
      // and the side bar follows the stream; a record that differs in nothing else does not build the page again)
      car = frame.withHeard(await scope.get(api.apiPath`cars/${s.car}`, null, { maxAgeMs: 15000, except: ['now'] }));
    } catch (err) {
      if (api.isAbort(err) || !alive() || holdBack(err)) return;
      // not found, or not for this account (a 403 that is not the two-step set-up): the id is not kept in this browser
      if (err.status === 404 || (err.status === 403 && err.code !== 'two_step_setup')) state.forgetCar(s.car);
      frame.update({ s, info, car: null, period: null });
      docTitle(info.title);
      showError(err.status === 404 ? Object.assign(err, { message: 'There is no car at this address, or your account may not see it.' }) : err);
      return;
    }
    if (!alive()) return;
    shownCar = car;
    state.rememberCar(car.id, { sold: state.isSold(car) }); // the car opened: the one to show next time
    setFallbackZone(car.time_zone);
  } else if (info.period) {
    // a page with a period but no car (Travel): days are the preferred car's days (Main car, else the last opened)
    try {
      const p = await scope.page('cars', { sort: 'custom', limit: 50 }, { maxAgeMs: 60000 });
      setFallbackZone(zoneAmong(p.items));
    } catch (err) {
      if (api.isAbort(err) || !alive()) return;
    }
    if (!alive()) return;
  } else if (!zoneHeard && !getAccountZone() && !BARE.has(id) && id !== 'fleet') {
    // the first page of a visit is one without a car (Places, Integrations): its times are in the zone the clock at the
    // top shows, not in this browser's until a car's page was open. The side bar asks for the same list (All cars shows
    // each car's times in its own zone: it does not wait)
    const heard = api.page('cars', { sort: 'custom', limit: 50 }, { maxAgeMs: 30000 }).then((p) => setFallbackZone(zoneAmong(p.items))).catch(() => {});
    await Promise.race([heard, new Promise((r) => { setTimeout(r, ZONE_MS); })]);
    if (!alive()) return;
  }
  const tz = shownZone(car?.time_zone || fallbackZone); // the account's own zone when it chose one
  const period = periodOf(s, info, tz, { live });

  frame.update({ s, info, car, period, tz });

  let mod;
  try {
    // (a live refresh after a server update: the tab has this module already, and loading the address in full would
    // lose what is typed, open or scrolled to; the next page loads in full)
    // (a new build was first named after the files were asked for, by the car's answer say: asked again, so the address
    // is loaded in full; files not asked for yet do that by themselves)
    mod = await (refreshing ? load() : asked && builtBefore && buildChanged() ? loadPage(load) : files);
    if (!alive()) return;
    if (mod.css) await pageCss(id);
  } catch (err) {
    if (!alive()) return;
    console.error(err);
    // a file that could not load: Reload loads the address in full; no answer from the server: Try again opens the page again
    showError(err, isPageFailed(err) ? () => reloadPage() : undefined);
    return;
  }
  if (!alive()) return;
  dropCss(mod.css ? id : null);
  rec.mod = mod;
  if (!live && !BARE.has(id)) {
    // (once in place, the page's view is the view itself: what it looks up or draws later is there)
    first = firstStage(frame.view(), () => { view = frame.view(); if (rec.ctx) rec.ctx.view = view; toTop(); watchReader(); });
    cleanups.push(first.drop);
    view = first.stage;
  }

  const moves = !!period && periodMoves(s.period);
  let onDay = null;
  const ctx = {
    id, info, view, state: s, query: s.query, car, carId: s.car, tz, period,
    // { page, car } of the page whose link opened this one: history.back() goes to it. Null after Back or Forward, for an
    // address opened directly, where this page took the entry of the one before, and once a #section of the page was
    // gone to (an entry more: one step back is then this page): read it when it is needed
    get cameFrom() { return rec.hash === globalThis.location.hash ? cameFrom : null; },
    params: period ? periodParams(period) : {},
    live, // built off screen for live data, while the page before stays on screen until this one is ready
    // the page's lists: lists.set(name, { count(), sort() }) says how each is now, leftLists how they were when this
    // address was left (Back, Forward) or built again (see leftList in first-reads.js), until the page is ready
    lists: new Map(), leftLists: listsLeft,
    api: scope, me: getMe(), prefs: getPrefs(), admin: isAdmin(),
    alive,
    onCleanup(f) { cleanups.push(f); return f; },
    dropCleanup(f) { const i = cleanups.indexOf(f); if (i >= 0) cleanups.splice(i, 1); },
    // f is asked before the reader moves to another page: true, or a promise of whether to go on (unsaved edits)
    beforeLeave(f) { cleanups.push(state.setLeaveCheck(f)); },
    // f runs just before the page is built again for a new day: what the reader put on it is kept for the next one
    onDay(f) { onDay = f; },
    on(target, type, f, opts) { const off = on(target, type, f, opts); cleanups.push(off); return off; },
    every(ms, f) { const t = setInterval(() => { if (alive()) f(); }, ms); cleanups.push(() => clearInterval(t)); return t; },
    events(types, f) { return scope.events((ev) => { if (alive()) f(ev); }, { types: [].concat(types) }); },
    ready() {
      if (!alive() || rec.held) return;
      tracker?.close();
      ctx.leftLists = null; // (taken by now; a list made later starts with one page)
      if (!BARE.has(id)) signedInHint(true);
      if (!warmedMain) { warmedMain = true; warmModules([...MAIN.map((m) => () => pageFiles(m)), ...idleFiles()]); }
      firstReadyDone();
      shownOnce = true;
      askedRefresh();
      st?.settle(() => scope.busy);
      findPlace();
      // ready (once the fonts the page uses are in: a late swap would re-flow the text it just drew) and one snap of
      // what the page drew, after ready() too
      const settle = (markFirst) => {
        if (!alive()) return;
        focusBack();
        const fonts = document.fonts;
        const loading = fonts && fonts.status === 'loading';
        const mark = () => { if (alive() && (refreshing || !staging)) sayReady(); }; // (else as it is swapped in)
        if (markFirst && !loading) mark();
        rec.release();
        if (loading) fonts.ready.then(mark);
        else if (!markFirst) mark();
      };
      if (first) {
        // a first draw is put in place, said ready and snapped in one task, once the page's own code after ready() has
        // run: the snap lays out the page just put in place, and a live update that came in meanwhile would be drawn
        // over the answers the page was ready with
        Promise.resolve(noticesIn).then(() => { if (!alive()) return; first.commit(); settle(true); });
      }
      frame.view().removeAttribute('aria-busy');
      // otherwise at the next frame (the page's own code after ready() and the router's are done by then)
      // (a page built again while the page on screen scrolls: its snap, a run over the whole page, waits for the scroll to rest)
      if (!first) requestAnimationFrame(() => afterScroll(() => settle(false)));
    },
    fail(err, opts = {}) {
      if (api.isAbort(err) || !alive()) return;
      console.warn(err);
      showError(err, opts.retry === undefined ? undefined : opts.retry);
    },
    // The page's period as it is now: "Last 24 hours" is worked out when the page is built, and a page left open has
    // to move it on before it reads its data again. Null when it ends at a fixed time (or the page has none).
    periodNow: () => (moves ? resolvePeriod(s.period ?? { preset: info.period }, { now: api.now(), tz, fallback: info.period }) : null),
    // takes it as the page's period (ctx.period, ctx.params) and shows its days in the top bar
    movePeriod(p = ctx.periodNow()) {
      if (!p || !alive()) return false;
      ctx.period = p;
      ctx.params = periodParams(p);
      setPeriodShown(p, tz);
      return true;
    },
    setTitle(...parts) { docTitle(...parts, car?.name); },
    setCrumbs(list) { frame.setCrumbs(list); },
    link: (page, params) => state.linkTo(page, params),
    // The page's own filters: the router knows them at once, so it does not build the page again; a page
    // that was left changes nothing (a late timer must not write into the next page's address).
    setQuery(patch, opts) {
      if (!alive()) return state.current();
      const next = state.setQuery(patch, opts);
      rec.queryKey = queryKey(next.query);
      ctx.query = next.query;
      ctx.state = next;
      return next;
    },
    // (a page that was left moves nobody: a save of it may end long after)
    navigate: (href, opts) => {
      if (gone) return undefined;
      if (opts?.replace) replacing();
      return state.navigate(href, opts);
    },
    reload: () => (gone ? undefined : mount(state.current(), { keepScroll: true })),
    // live data changed (a 'rows' event): build the page again without taking the one on screen away first
    // (asked before this page was ready and on screen: once it is, so a slow load is never started over and over, and a
    // finished page is never thrown away for the next one)
    refresh: () => {
      if (!alive()) return;
      if (rec.failed) { mountAgain(0, true); return; }
      if (!shownOnce || staging) { refreshAsked = true; return; }
      if (refreshWaits) return;
      const again = () => { refreshWaits = false; ctx.refresh(); };
      const rest = restUntil - performance.now();
      if (rest > 0) { refreshWaits = true; setTimeout(again, rest); return; }
      // the new page is built in one task of tens of ms (its tables, charts and maps), and its swap waits for the scroll
      // to rest anyway: building it then takes no frame from a scroll
      if (scrolling()) { refreshWaits = true; afterScroll(again); return; }
      // it ends this page's requests: not while something is being saved or a dialog waits for its answer, nor under the
      // price editor, whose save is one
      if (scope.saves > 0 || document.querySelector('dialog[open][data-busy], dialog.pp-dialog[open]')) { refreshWaits = true; setTimeout(again, 1000); return; }
      mount(state.current(), { keepScroll: true, live: true });
    },
  };
  rec.ctx = ctx;
  if (rec.changed) ctx.refresh();
  // the days of a page left open overnight (the Overview moves its own period; a drive's or charge's page only
  // carries one)
  if (moves && !info.movesPeriod && !info.parent) {
    // (the day it was built for, not its period's: rows read again since may have moved that on, with the page's head
    // and the rest still as built)
    // (its period may be from a moment before a midnight, and ends later than now when it has not begun)
    const day = dayKey(Math.min(period.to_ms, api.now()), tz);
    let asking = false;
    const due = () => alive() && shownOnce && !document.hidden && dayKey(api.now(), tz) !== day && !inUse();
    const look = async () => {
      if (asking || !due()) return;
      // a computer just woken may not reach the server yet, and the controls of this page are dead from when the next one
      // is begun: one small read first, asked again at the next look when it fails
      asking = true;
      try {
        await probe();
        if (!due()) return;
        onDay?.();
        ctx.refresh();
      } catch { /* at the next look */ } finally { asking = false; }
    };
    ctx.every(DAY_LOOK_MS, look);
    ctx.on(document, 'visibilitychange', look);
  }

  docTitle(typeof mod.title === 'function' ? mod.title(ctx) : info.title, car?.name);
  // (a live refresh keeps the trail on screen: the page sets its own again, so it never flips to the usual one)
  if (!refreshing) frame.setCrumbs(frame.defaultCrumbs(s, info, car));

  // a page that asks for its data one answer after another (`readsAhead`): its first reads go out side by side now, and
  // its mount joins them or takes them warm. A link under the pointer did that already (warm() above; nothing is sent
  // twice then); Back, Forward and another period come without one. They stop when the page is left, as its own reads
  // do. Not a live refresh: nobody waits for that one
  if (!live && mod.readsAhead) {
    const ahead = prefetchApi(api, { signal: scope.signal, priority: 'auto' });
    try { Promise.resolve(mod.prefetch({ ...ctx, leftLists: { ...ctx.leftLists }, api: ahead, prefetching: true })).catch(() => {}); } catch { /* mount asks itself */ }
  }

  try {
    fieldIdsFromStart();
    const inst = await mod.mount(ctx);
    if (!alive()) { try { inst?.unmount?.(); } catch { /* left already */ } return; }
    rec.instance = inst || null;
  } catch (err) {
    if (api.isAbort(err) || !alive()) return;
    ctx.fail(err);
  }
  if (!alive()) return;
  // a page that never calls ready(): snapped all the same, a moment after its mount (a page that does is snapped
  // once, at ready: its mount often returns before its data is in, and every part it draws after would otherwise
  // start a whole-page snap of its own)
  setTimeout(() => afterScroll(rec.release), 2000);
  rec.built = true;
  findPlace();
  if (live) { firstMount = false; st.mounted(() => scope.busy); showPending(); return; }
  // a link to a section of a page (/cars/c1/charges?…#habits): open the page there (it wins over a place kept for Back)
  let target = null;
  try { target = location.hash.length > 1 ? document.getElementById(decodeURIComponent(location.hash.slice(1))) : null; } catch { /* not valid percent-encoding: no section to open */ }
  // (not away from a field the reader is in by now: a page with a map ends its mount long after it is shown)
  if (!keepScroll && !firstMount && !frame.view().contains(document.activeElement)) frame.view().focus({ preventScroll: true });
  if (target && frame.view().contains(target)) {
    const bar = document.querySelector('.topbar')?.getBoundingClientRect().height || 0; // the sticky top bar
    const rem = parseFloat(getComputedStyle(document.documentElement).fontSize) || 16;
    window.scrollTo(0, Math.max(0, target.getBoundingClientRect().top + window.scrollY - bar - rem));
  }
  firstMount = false;
  showPending();
}
