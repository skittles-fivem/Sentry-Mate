// The app frame every page shares: the sidebar (logo, page finder, car switcher, the menu grouped by
// task, the account menu), the top bar (menu button, breadcrumb, the shared period picker, live status,
// the car's clock), the notices bar, flash notes and the footer (version, licences, release notice).
// On a phone (<html data-phone>, set by boot.js) the sidebar gives way to a dock at the bottom: the
// period bar (upright phones) and a tab bar (All cars, Overview, Drives, Charges, Menu); the top bar
// then holds the car and the account.
// The router calls update() for every page it mounts; pages never touch the frame except through ctx
// (ctx.setCrumbs, ctx.setTitle).

import * as api from '../shared/api.js';
import * as state from '../shared/state.js';
import { buildLabel, buildTitle } from '../shared/release.js';
import { h, replace, cover, safeUrl } from '../shared/dom.js';
import { formatTime, zoneName, shownZone, getAccountZone } from '../shared/time.js';
import { liveWords } from '../shared/live.js';
import { format } from '../shared/units.js';
import { icon, brandMark } from './icons.js';
import { GROUPS, pagesIn, pageInfo } from './pages.js';
import { inMenu, refreshAccess } from './control-access.js';
import { periodPicker, setPeriodShown } from './period.js';
import { openFinder } from './finder.js';
import { openCarSwitcher, carLink, pressedByKey, SWITCH_KEYS } from './carswitch.js';
import { accountMenu, toggleAccountMenu, roleText } from './account.js';
import { initNotices, loadNotices, noticesUnread, forgetNotices, onNotices, noticesPage } from './notices.js';
import { initFlash, flash } from './flash.js';
import { applyPrefs, getMe, getPrefs, isAdmin, onPrefs } from './prefs.js';
import { onSession } from './session.js';
import { signedInHint } from '../shared/prefetch.js';
import { refreshAgo, stateLabel, carMeta } from './fmt.js';

const $ = (sel) => document.querySelector(sel);
const NAV_KEY = 'sentrymate.nav-collapsed';
let els = {};
let shown = { car: null, tz: null, page: null };
let stopEvents = null;
let started = false;

/** The element pages draw into (<main id="view">). */
export const view = () => els.view || $('#view');

function collapsed() {
  try { const v = JSON.parse(localStorage.getItem(NAV_KEY)); return new Set(Array.isArray(v) ? v : ['setup']); } catch { return new Set(['setup']); }
}
function setCollapsed(set) { try { localStorage.setItem(NAV_KEY, JSON.stringify([...set])); } catch { /* fine */ } }

/* ------------------------------------------------------------------ sidebar */

// Whether the account is no admin, as far as is known: until the session is read it is what this browser saw last (an
// admin's at first), so that the admins' entries are in the menu from the first paint and push nothing down later.
// It only decides what the menu lists: the server answers for everything behind it.
const WATCH_KEY = 'sentry-mate:menu-watch';
function noAdmin() {
  if (!getMe()) { try { return localStorage.getItem(WATCH_KEY) === '1'; } catch { return false; } }
  const no = !isAdmin();
  try { if (no) localStorage.setItem(WATCH_KEY, '1'); else localStorage.removeItem(WATCH_KEY); } catch { /* no storage */ }
  return no;
}

function buildSidebar() {
  const shut = collapsed();
  const navLinks = new Map();
  const groups = GROUPS.map((g) => {
    const body = h('div', { class: 'nav-group-body', id: `nav-${g.id}` }, pagesIn(g.id).map((p) => {
      const a = h('a', { class: 'nav-link', href: '/', dataset: { page: p.id }, title: p.desc },
        icon(p.icon), h('span', null, p.nav || p.title),
        p.id === 'fleet' ? h('span', { class: 'nav-count', id: 'nav-fleet-count' }) : null);
      if (p.id === 'places') cover(a, 'shell.nav.geofences', 'web.shell.geofences-nav');
      if (p.id === 'settings-cars') cover(a, 'shell.nav.settings', 'web.shell.settings-nav');
      a.hidden = (!!p.needs && !inMenu(p, null, { admin: !noAdmin() })) || (!!p.admin && noAdmin()); // (once the car is known: showAllowed())
      navLinks.set(p.id, a);
      return a;
    }));
    const head = h('button', {
      class: 'nav-group-head', type: 'button', 'aria-expanded': String(!shut.has(g.id)), 'aria-controls': `nav-${g.id}`, dataset: { group: g.id },
      onclick: () => {
        const open = head.getAttribute('aria-expanded') !== 'true';
        head.setAttribute('aria-expanded', String(open));
        const s = collapsed();
        if (open) s.delete(g.id); else s.add(g.id);
        setCollapsed(s);
      },
    }, h('span', null, g.title), h('span', { class: 'nav-group-current', 'aria-hidden': 'true' }), icon('chev-d'));
    return h('div', { class: 'nav-group', dataset: { group: g.id } }, head, body);
  });

  const carBtn = h('button', { class: 'car-switch', type: 'button', 'aria-haspopup': 'dialog', title: 'Switch car', onclick: openCarSwitcher },
    icon('car', 'car-switch-ico'),
    h('span', { class: 'car-switch-dot', 'aria-hidden': 'true' }),
    h('span', { class: 'car-switch-text' }, h('span', { class: 'car-switch-name' }, 'Choose a car'), h('span', { class: 'car-switch-sub' }, h('span', { class: 'car-switch-sub-text' }, 'No car open'))),
    h('span', { class: 'kbd' }, SWITCH_KEYS.join(' ')));

  const acct = h('button', { class: 'account', type: 'button', 'aria-haspopup': 'dialog', 'aria-expanded': 'false', onclick: (e) => toggleAccountMenu(e.currentTarget) },
    h('span', { class: 'avatar', 'aria-hidden': 'true' }, '·'),
    h('span', { class: 'account-text' }, h('span', { class: 'account-name' }, 'Account'), h('span', { class: 'account-role' })),
    icon('chev-ud', 'account-chev'));

  const nav = h('nav', { class: 'nav', 'aria-label': 'Pages', onscroll: menuMore }, groups);
  if (typeof ResizeObserver === 'function') { const sized = new ResizeObserver(menuMore); sized.observe(nav); for (const g of groups) sized.observe(g); }
  const side = $('#sidebar');
  replace(side,
    h('a', { class: 'brand', href: '/', 'aria-label': 'Sentry Mate: all cars', cover: ['shell.nav.home', 'web.shell.logo-home', 'web.shell.home-routing'] },
      brandMark(), h('span', { class: 'brand-text' }, h('span', { class: 'brand-name' }, 'Sentry Mate'), h('span', { class: 'brand-sub' }, 'Car logger'))),
    h('button', { class: 'finder-btn', type: 'button', onclick: (e) => openFinder({ keys: pressedByKey(e) }), title: 'Find a page (/)' }, icon('search'), h('span', null, 'Find a page'), h('span', { class: 'kbd' }, '/')),
    h('div', { class: 'nav-section' }, h('span', { class: 'nav-label' }, 'Car'), carBtn),
    nav,
    h('div', { class: 'sidebar-foot' }, acct));
  // the account menu lives outside the sidebar, which a phone hides
  document.body.append(accountMenu());
  Object.assign(els, { nav, navLinks, carBtn, acct });
}

function showCarInSidebar(car) {
  for (const b of [els.carBtn, els.topCar]) if (b) showCarIn(b, car);
}
function showCarIn(b, car) {
  const name = b.querySelector('.car-switch-name'), sub = b.querySelector('.car-switch-sub-text'), dot = b.querySelector('.car-switch-dot');
  if (!car) {
    name.textContent = 'Choose a car';
    sub.textContent = 'No car open';
    b.removeAttribute('aria-label');
    b.removeAttribute('data-state');
    dot.classList.remove('is-stale');
    return;
  }
  const n = car.now || {};
  b.dataset.state = n.state || 'unknown';
  name.textContent = car.name;
  const sold = state.isSold(car);
  // (the state first: it is the part that changes, and the end of the line is what a narrow menu cuts)
  sub.textContent = [sold ? 'Sold' : n.stale ? `Last known: ${stateLabel(n.state).toLowerCase()}` : stateLabel(n.state), carMeta(car)].filter(Boolean).join(' · ');
  dot.classList.toggle('is-stale', !!n.stale || sold);
  b.setAttribute('aria-label', `Car: ${car.name}, ${stateLabel(n.state)}. Switch car`);
}

/* ------------------------------------------------------------------ top bar */

function buildTopbar() {
  const menuBtn = h('button', {
    class: 'btn btn--ghost btn--icon menu-btn', type: 'button', 'aria-label': 'Menu: every page, with a short description',
    title: 'Menu', onclick: (e) => openFinder({ keys: pressedByKey(e) }), cover: ['shell.nav.mobile_menu', 'web.shell.menu-toggle'],
  }, icon('menu'));
  const crumbs = h('nav', { class: 'crumbs', 'aria-label': 'Breadcrumb' });
  const fresh = h('span', { class: 'freshness', title: 'This page is connected to the server and updates by itself as each new log or reading is processed. It does not say a car\'s values are live: the status beside the car\'s name on its Overview says that.' },
    h('span', { class: 'live-dot', 'aria-hidden': 'true' }), icon('warn', 'freshness-late'), h('span', { class: 'freshness-text' }, 'Connecting'));
  const clock = h('span', { class: 'clock', 'aria-label': "The car's local time" });
  // a phone: the car and the account in the top bar (the sidebar is hidden there)
  const topCar = h('button', { class: 'car-switch top-car', type: 'button', 'aria-haspopup': 'dialog', title: 'Switch car', onclick: openCarSwitcher },
    h('span', { class: 'car-switch-dot', 'aria-hidden': 'true' }),
    h('span', { class: 'car-switch-text' }, h('span', { class: 'car-switch-name' }, 'Choose a car'), h('span', { class: 'car-switch-sub' }, h('span', { class: 'car-switch-sub-text' }, 'No car open'))),
    icon('chev-d', 'ico--sm top-car-chev'));
  const topAcct = h('button', { class: 'top-acct', type: 'button', 'aria-haspopup': 'dialog', 'aria-expanded': 'false', 'aria-label': 'Your account and display', onclick: (e) => toggleAccountMenu(e.currentTarget) },
    h('span', { class: 'avatar', 'aria-hidden': 'true' }, '·'));
  const period = periodPicker();
  const tools = h('div', { class: 'topbar-tools' }, period, fresh, clock, topAcct);
  replace($('#topbar'),
    h('div', { class: 'topbar-start' }, menuBtn, topCar, crumbs),
    tools);
  Object.assign(els, { crumbs, fresh, clock, topCar, topAcct, period, tools });
}

/* ------------------------------------------------------------------ the phone dock */

// the pages in the tab bar; the last tab opens the menu with every page. A page the account may not use on the car
// (Controls, where there is no Sentry USB or no role) has no tab: the others take its room
const TABS = [
  { page: 'fleet', label: 'All cars', icon: 'fleet' },
  { page: 'car', label: 'Overview', icon: 'gauge' },
  { page: 'controls', label: 'Controls', icon: 'steer' },
  { page: 'drives', label: 'Drives', icon: 'route' },
  { page: 'charges', label: 'Charges', icon: 'bolt' },
];

function buildDock() {
  const dock = $('#dock');
  if (!dock) return;
  const tabs = new Map();
  const list = TABS.map((t) => {
    const a = h('a', { class: 'tab', href: '/', dataset: { page: t.page }, hidden: !!pageInfo(t.page)?.needs }, icon(t.icon), h('span', { class: 'tab-label' }, t.label));
    tabs.set(t.page, a);
    return a;
  });
  const more = h('button', { class: 'tab tab--menu', type: 'button', 'aria-haspopup': 'dialog', onclick: (e) => openFinder({ keys: pressedByKey(e) }) },
    icon('menu'), h('span', { class: 'tab-label' }, 'Menu'));
  const periodSlot = h('div', { class: 'dock-period' });
  replace(dock, periodSlot, h('nav', { class: 'tabbar', 'aria-label': 'Main pages' }, list, more));
  Object.assign(els, { tabs, periodSlot, more });
  placePeriod();
  window.addEventListener('phonelayout', placePeriod);
}

// an upright phone: the period bar sits in the dock, in reach of the thumb; otherwise in the top bar
function placePeriod() {
  const p = els.period;
  if (!p || !els.periodSlot) return;
  const inDock = document.documentElement.dataset.phone === 'tall';
  if (inDock && p.parentNode !== els.periodSlot) els.periodSlot.append(p);
  else if (!inDock && p.parentNode !== els.tools) els.tools.prepend(p);
}

function showTabs(activePage) {
  if (!els.tabs) return;
  let any = false;
  for (const [id, a] of els.tabs) {
    carLink(a, id);
    const on = id === activePage;
    any ||= on;
    if (on) a.setAttribute('aria-current', 'page'); else a.removeAttribute('aria-current');
  }
  els.more.classList.toggle('is-current', !any && !!activePage);
}

/* ------------------------------------------------------------------ where the menu is scrolled to */

/** Whether more of the menu follows below (it fades out there then). */
function menuMore() {
  const nav = els.nav;
  if (nav) nav.classList.toggle('has-more', nav.scrollHeight - nav.clientHeight - nav.scrollTop > 4);
}
/** The open page's entry is in sight: the menu alone is scrolled, never the page, and not while it is being used. */
function menuToPage() {
  const nav = els.nav, a = nav?.querySelector('[aria-current="page"]');
  if (a && !a.hidden && nav.clientHeight && !nav.matches(':hover') && !nav.contains(document.activeElement)) {
    const n = nav.getBoundingClientRect(), r = a.getBoundingClientRect(), room = r.height * 1.5;
    if (r.height && (r.top < n.top || r.bottom + room > n.bottom)) nav.scrollTop += r.top - n.top - (n.height - r.height) / 2;
  }
  menuMore();
}

let freshTitle = null;   // the dot's own explanation, the state's words put before it
function showFreshness(info) {
  const f = els.fresh;
  if (!f) return;
  const t = f.querySelector('.freshness-text');
  const late = info.state === 'reconnecting' || info.state === 'closed' || info.state === 'unsupported';
  f.classList.toggle('is-late', late);
  f.hidden = info.state === 'signed_out';
  // while the stream is down the pages read their figures every few seconds instead: the dot says which it is
  const w = liveWords(info);
  f.dataset.live = w.tone;
  t.textContent = info.state === 'open' ? 'Connected' : info.state === 'connecting' || info.state === 'paused' ? 'Connecting'
    : info.state === 'reconnecting' ? `Reconnecting${info.retryInMs ? ` in ${Math.ceil(info.retryInMs / 1000)} s` : ''}`
      : info.state === 'unsupported' ? w.text : 'Not connected: reload to update';
  freshTitle ??= f.title;
  f.title = info.state === 'open' ? freshTitle : `${w.text}. ${freshTitle}`;
}

function tickClock() {
  paintVersion();
  if (!els.clock) return;
  const tz = shownZone(shown.tz); // the account's own zone when it chose one, else the car's
  els.clock.hidden = !tz;
  if (tz) els.clock.textContent = `${formatTime(api.now(), tz)} ${zoneName(api.now(), tz)}`;
  els.clock.setAttribute('aria-label', getAccountZone() ? 'The time in your own time zone' : "The car's local time");
}

/** The breadcrumb: [{ label, href }]; the last one is the page itself. */
export function setCrumbs(list) {
  if (!els.crumbs) return;
  const out = [];
  list.filter(Boolean).forEach((c, i, all) => {
    if (i) out.push(h('span', { class: 'sep', 'aria-hidden': 'true' }, '/'));
    out.push(i === all.length - 1 || !c.href ? h('span', { 'aria-current': i === all.length - 1 ? 'page' : null }, c.label) : h('a', { href: c.href }, c.label));
  });
  replace(els.crumbs, out);
}

/** A page changed a car (renamed it, moved its time zone): the sidebar card and the clock follow at once. */
export function carChanged(car) {
  if (!car || shown.car?.id !== car.id) return;
  shown.car = withHeard({ ...shown.car, ...car });
  if (car.time_zone) shown.tz = car.time_zone;
  tickClock();
  showCarInSidebar(shown.car);
}

/** The usual breadcrumb for a page: All cars / car / page. */
export function defaultCrumbs(s, info, car) {
  if (!info) return [{ label: 'Not found' }];
  const fleet = { label: 'All cars', href: '/' };
  if (info.id === 'fleet') return [{ label: 'All cars' }];
  const group = GROUPS.find((g) => g.id === info.group);
  const carCrumb = car ? { label: car.name, href: state.linkTo('car', { car: car.id }) } : null;
  if (info.id === 'car') return [fleet, { label: car?.name || 'Car' }];
  // (named as in the menu, and the tabs of one page under the same start of the path)
  const name = (p) => p.nav || p.title;
  const root = (g) => (g && g.id !== 'cars' ? { label: g.title } : fleet);
  if (info.parent) {
    const parent = pageInfo(info.parent);
    return [...(car ? [fleet, carCrumb] : [root(GROUPS.find((g) => g.id === parent.group))]), { label: name(parent), href: state.linkTo(info.parent) }, { label: name(info) }];
  }
  if (car) return [fleet, carCrumb, { label: name(info) }];
  return [root(group), { label: name(info) }];
}

/* ------------------------------------------------------------------ footer */

function buildFooter() {
  const version = h('span', { class: 'footer-version' }, 'Sentry Mate');
  const update = h('a', {
    class: 'footer-update', hidden: true, target: '_blank', rel: 'noopener noreferrer external',
    cover: ['shell.footer.update_available', 'web.shell.update-footer'],
  }, icon('arrow-r'), h('span', null, 'A newer version is out'));
  const legal = h('span', { class: 'footer-legal', cover: ['shell.footer.legal', 'web.shell.legal-footer'] },
    'Bundled parts keep their own licences: MapLibre GL JS (BSD-3-Clause), uPlot (MIT), Inter (SIL Open Font License 1.1) and JetBrains Mono (Apache-2.0). ',
    h('a', { href: '/help#licences' }, 'Licences and notices'), ' · ',
    h('a', { href: '/help#credits' }, 'Data credits'));
  replace($('#footer'), version, legal, h('span', { class: 'grow' }), update);
  Object.assign(els, { version, update });
}

// the build in the footer, its date in the zone of the clock at the top (else this browser's), the build's time on
// hover; drawn again when that zone changes
let aboutRead = null;
const browserZone = () => { try { return Intl.DateTimeFormat().resolvedOptions().timeZone || null; } catch { return null; } };
function paintVersion() {
  if (!aboutRead || !els.version) return;
  const tz = shownZone(shown.tz) || browserZone();
  const text = `Sentry Mate ${buildLabel(aboutRead, api.now(), tz)} · ${aboutRead.ui_pack?.name || 'Instrument'} ${aboutRead.ui_pack?.version || ''}`.trim();
  if (els.version.textContent !== text) els.version.textContent = text;
  const title = buildTitle(aboutRead, tz);
  if (els.version.title !== title) els.version.title = title;
}

// the frame's own reads that failed: asked for once more when the server is heard to be there again (frameAgain)
const unread = new Set();
async function loadAbout(maxAgeMs = 600000) {
  try {
    aboutRead = await api.get('about', null, { maxAgeMs });
    unread.delete('about');
    paintVersion();
  } catch { unread.add('about'); /* the footer keeps the plain name */ }
}

// the opt-in release notice: also a link in the footer (the bar shows it too, until dismissed)
function showRelease(items) {
  const n = items.find((x) => x.code === 'release_available');
  const u = els.update;
  u.hidden = !n;
  if (!n) return;
  u.querySelector('span').textContent = n.message || 'A newer version is out';
  const link = safeUrl(n.detail?.url) || safeUrl(n.fix_link) || '/help';
  u.setAttribute('href', link);
  if (link.startsWith('/')) { u.removeAttribute('target'); u.setAttribute('rel', 'noopener'); }
}

/* ------------------------------------------------------------------ the account, the car count */

function showAccount() {
  const me = getMe();
  const a = els.acct;
  if (!a) return;
  a.querySelector('.avatar').textContent = (me?.name || '?').slice(0, 1).toUpperCase();
  if (els.topAcct) els.topAcct.querySelector('.avatar').textContent = a.querySelector('.avatar').textContent;
  a.querySelector('.account-name').textContent = me?.name || 'Signed out';
  a.querySelector('.account-role').textContent = roleText(me);
}

async function loadCarCount() {
  try {
    const p = await api.get('fleet/summary', null, { maxAgeMs: 30000 });
    const el = document.getElementById('nav-fleet-count');
    if (el) el.textContent = format(p.cars, 'count');
    unread.delete('count');
  } catch { unread.add('count'); /* the count is a convenience */ }
}

// the car shown in the sidebar on pages without a car: the person's preferred car (Main car, else the last one opened)
// (the list also says whether there is a choice at all: with one car not sold the menu's links lead to it, onlyCarIs)
async function lastCarForSidebar(maxAgeMs = 30000) {
  try {
    const p = await api.page('cars', { sort: 'custom', limit: 50 }, { maxAgeMs });
    const { active } = state.splitSold(p.items);
    onlyCarIs(!p.next && active.length === 1 ? active[0].id : null);
    const id = state.preferredCar(p.items);
    return p.items.find((c) => c.id === id) || null;
  } catch {
    return null;
  }
}

// the car the menu's links lead to while none was ever opened (null: the car switcher asks): the links follow it
function onlyCarIs(id) {
  state.setOnlyCar(id);
  for (const links of [els.navLinks, els.tabs]) for (const [page, a] of links || []) carLink(a, page);
}

/* ------------------------------------------------------------------ live events */

// What the stream said of each car since it opened, by car id: the car's state, whether it is stale, and since when. It
// sends a change once, so a record kept from a moment before would put the old state back (withHeard). Only ever put
// over a record the server gave this account, and forgotten when the stream ends (one that opens sends every car's whole
// Now again), when the person signs out and when the car is taken from the account.
const HEARD = ['state', 'stale', 'since_ms'];
const heard = new Map();

/** The car's record with what the live stream has said of its state since (the record itself is never changed). */
export function withHeard(car) {
  const word = car ? heard.get(car.id) : null;
  if (!word || Object.keys(word).every((k) => car.now?.[k] === word[k])) return car;
  return { ...car, now: { ...car.now, ...word } };
}

/* ------------------------------------------------------------------ a car that is gone */

// The car whose page follows its own removal (pages/settings-cars-remove.js): it leaves by itself, with its own words.
let removing = null, removingBy = null;
/** The open page removes this car and leaves by itself. Returns what ends that. */
export function removalHere(id) {
  const by = {};
  removing = String(id);
  removingBy = by;
  // (a page built again says it anew before the one it takes the place of ends its own)
  return () => { if (removingBy === by) removing = removingBy = null; };
}

/** Nothing of the car is kept in this browser or shown again: it was removed, or this account may not see it any more. */
function forgetGone(id) {
  heard.delete(id);
  state.forgetCar(id);
  if (shown.car?.id === id) { shown.car = null; showCarInSidebar(null); }
  if (!state.current().car) otherCar();
}
// a page without a car goes on with the person's next car beside it
async function otherCar() {
  const c = withHeard(await lastCarForSidebar(0));
  if (!c || !started || shown.car || state.current().car) return;
  shown.car = c;
  shown.tz = c.time_zone;
  showCarInSidebar(c);
  tickClock();
  showAllowed();
}
// a page about it is left, once
function leaveGone(id) {
  if (removing === id || state.current().car !== id) return;
  flash('This car is no longer here, or your account may not see it any more.', { kind: 'info', next: true });
  state.navigate(state.buildUrl('fleet'), { replace: true });
}
// the page is left once the server itself says that the car is not there (while it does not answer: asked again)
const GONE_AGAIN_MS = 3000;
let goneTimer = 0;
async function lookGone(id) {
  clearTimeout(goneTimer);
  if (!started || removing === id || state.current().car !== id) return;
  try {
    await api.get(api.apiPath`cars/${id}`, null, { fresh: true });
  } catch (e) {
    if (e?.status === 404) leaveGone(id);
    else if (!e?.status || e.status === 429 || e.status >= 500) { clearTimeout(goneTimer); goneTimer = setTimeout(() => lookGone(id), GONE_AGAIN_MS); }
  }
}

// Back after a pause or an outage (api.js): what the stream would have told the frame meanwhile is read once.
const OUTAGE_WAIT_MS = 2000, OUTAGE_SPREAD_MS = 3000;
// outage: the server itself may have been restarted, with another version
async function afterPause(outage = false) {
  loadNotices();
  loadCarCount();
  if (outage || unread.has('about')) loadAbout(outage ? 0 : undefined);
  if (shown.car) refreshCar(); // (renamed, or taken from the account)
  const before = getPrefs();
  try {
    const p = await api.get('me/preferences', null, { maxAgeMs: 0 });
    // (changed here meanwhile: that is the newer word)
    if (started && getPrefs() === before && JSON.stringify(p) !== JSON.stringify(before)) applyPrefs(p);
  } catch { /* the ones in effect stay */ }
}

// (a read that can never be answered, one a browser add-on blocks, fails beside others that are: not again at each of them)
const AGAIN_REST_MS = 10000;
let againAt = -Infinity;
/** The server answers again: what the frame asked for in vain. Nothing is sent when nothing failed. */
function frameAgain() {
  if (!started || !(unread.size || noticesUnread())) return; // (signing in reads it all)
  if (performance.now() - againAt < AGAIN_REST_MS) return;
  againAt = performance.now();
  if (unread.has('about')) loadAbout();
  if (unread.has('count')) loadCarCount();
  if (noticesUnread()) loadNotices();
}

function startEvents() {
  stopEvents?.();
  // was: the stream was open before. gone: it was, and is not any more. (Not by the name of a state: a silent stream goes
  // from open to 'connecting' without 'reconnecting'.)
  let paused = false, was = false, gone = false, wait = 0;
  const off = api.events((ev) => {
    if (ev.type === 'prefs' && ev.data) applyPrefs(ev.data);
    else if (ev.type === 'notice') loadNotices();
    else if (ev.type === 'fleet') {
      if (ev.data?.change === 'removed' || ev.data?.change === 'list_changed') api.invalidate('cars');
      // a car this account may not see any more: nothing kept of it is shown again, and a page about it is left
      if (ev.data?.change === 'removed') { forgetGone(ev.data.car); lookGone(ev.data.car); }
      // (which cars there are changed: whether there is only one is looked up again, where a link needs to know)
      if (['added', 'removed', 'list_changed', 'sold'].includes(ev.data?.change)) {
        onlyCarIs(null);
        if (!state.lastCar()) lastCarForSidebar(0);
      }
      loadCarCount();
      if (shown.car) refreshCar();
    } else if (ev.type === 'now' && ev.data?.now) liveCar(ev.data.car, ev.data.now);
  }, { types: ['prefs', 'notice', 'fleet', 'now'], onStatus: (info) => {
    if (info.state !== 'open') { heard.clear(); clearTimeout(wait); gone = was; }
    if (info.state === 'paused') paused = true;
    else if (info.state === 'open') {
      // at once for the person who looks at the tab again; after an outage every open tab comes back in the same moment,
      // so they spread their reads over a few seconds
      if (paused) afterPause();
      else if (gone) wait = setTimeout(() => afterPause(true), OUTAGE_WAIT_MS + Math.random() * OUTAGE_SPREAD_MS);
      else frameAgain();
      was = true; paused = false; gone = false;
    }
  } });
  stopEvents = () => { clearTimeout(wait); off(); };
}
// A live `now` delta carries what the side bar shows of the car (its state, and whether it is stale): take it from
// the event instead of asking for the car again, which would repeat the router's GET of the page being loaded.
function liveCar(id, d) {
  const word = { ...heard.get(id) };
  for (const k of HEARD) if (k in d) word[k] = d[k];
  heard.set(id, word);
  if (shown.car?.id !== id) return;
  const car = withHeard(shown.car);
  if (car === shown.car) return;
  shown.car = car;
  showCarInSidebar(car);
}
let carTimer = 0;
function refreshCar() {
  if (carTimer) return; // at most one refresh every 2 s, also while live values keep coming
  carTimer = setTimeout(async () => {
    carTimer = 0;
    const id = shown.car?.id;
    if (!id) return;
    try {
      const car = withHeard(await api.get(api.apiPath`cars/${id}`));
      if (shown.car?.id !== id) return; // another car was opened meanwhile: this answer is not about it
      shown.car = car;
      showCarInSidebar(car);
    } catch (e) {
      // not there for this account any more: nothing of it stays, nor its page; any other failure keeps the last one
      if (e?.status === 404 && shown.car?.id === id) { api.invalidate(); forgetGone(id); leaveGone(id); }
    }
  }, 2000);
}

/* ------------------------------------------------------------------ keys */

function onKey(e) {
  const t = e.target;
  const typing = t && (t.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName));
  if ((e.metaKey || e.ctrlKey) && !e.altKey && (e.key === 'k' || e.key === 'K')) {
    if (document.documentElement.dataset.screen === 'bare') return;
    e.preventDefault();
    if (document.querySelector('dialog[open]')) return; // one dialog at a time (the finder, the switcher itself)
    openCarSwitcher({ keys: true });
  } else if (e.key === '/' && !typing && !e.metaKey && !e.ctrlKey && !e.altKey && document.documentElement.dataset.screen !== 'bare') {
    if (document.querySelector('dialog[open]')) return;
    e.preventDefault();
    openFinder({ keys: true });
  } else if (e.key === 'Enter' && !e.defaultPrevented && !e.isComposing && t?.tagName === 'INPUT' && t.type === 'search' && document.documentElement.dataset.phone) {
    t.blur(); // a phone: the list is filtered as it is typed, so Search on the keyboard puts the keyboard away
  }
}

/* ------------------------------------------------------------------ an iPhone's keyboard */

// the fields that bring a keyboard up: a tick box or a date has none
const NO_KEYBOARD = /^(checkbox|radio|range|file|date|time|color|button|submit)$/;
const bringsKeyboard = (f) => f?.localName === 'textarea' || (f?.localName === 'input' && !NO_KEYBOARD.test(f.type));

// It covers the page instead of making it lower: --kb is how much of the window's foot it covers, and the sheets end
// above it (app.css). 0 on every other device, and while the page is zoomed (the rest is then off the screen, not covered)
const KEYBOARD_MIN = 80; // (less is a browser's own bar sliding)
const KEYBOARD_GONE = 150; // (more than any bar of a browser)
function watchKeyboard() {
  const vv = window.visualViewport;
  if (!vv) return;
  let was = 0;
  const look = () => {
    const low = Math.round(window.innerHeight - vv.height - vv.offsetTop);
    const kb = vv.scale > 1.01 || low < KEYBOARD_MIN ? 0 : low;
    if (kb === was) return;
    was = kb;
    document.documentElement.style.setProperty('--kb', `${kb}px`);
  };
  vv.addEventListener('resize', look);
  vv.addEventListener('scroll', look);
  // Android makes the window lower for its keyboard, and its Back key puts that away with the field still chosen: the
  // field is left then, or the dock would stay out of sight (app.css)
  let size = [window.innerWidth, window.innerHeight];
  window.addEventListener('resize', () => {
    const [w, h] = size;
    size = [window.innerWidth, window.innerHeight];
    const field = document.activeElement;
    if (w !== size[0] || size[1] - h < KEYBOARD_GONE || !document.documentElement.dataset.phone) return;
    if (bringsKeyboard(field)) field.blur();
  });
}

/* ------------------------------------------------------------------ a field of the page being typed into */

// <html data-typing> while a text field of the page has the focus: the dock steps aside for the keyboard (app.css)
function watchTyping() {
  const root = document.documentElement;
  const look = () => {
    const f = document.activeElement;
    const typing = els.view.contains(f) && bringsKeyboard(f);
    if (typing === root.hasAttribute('data-typing')) return;
    root.toggleAttribute('data-typing', typing);
    // (a field taken off the page with the focus in it says nothing in some browsers)
    if (typing) gone.observe(els.view, { childList: true, subtree: true }); else gone.disconnect();
  };
  const gone = new MutationObserver(look);
  document.addEventListener('focusin', look);
  document.addEventListener('focusout', () => queueMicrotask(look)); // (the field still has it while the event runs)
}

/* ------------------------------------------------------------------ public */

/** Build the frame once, before the first page. */
export function initFrame() {
  els.view = $('#view');
  buildSidebar();
  buildTopbar();
  buildDock();
  buildFooter();
  initNotices($('#notices'));
  initFlash($('#flash'));
  onNotices(showRelease);
  api.on('events', showFreshness);
  showFreshness(api.eventsState());
  document.addEventListener('keydown', onKey);
  watchKeyboard();
  watchTyping();
  // (a read that got no answer is followed by one that did; the stream may have missed it all)
  let answered = true;
  api.on('network', (net) => { if (net.ok && !answered) frameAgain(); answered = net.ok; });
  setInterval(() => { tickClock(); refreshAgo(); }, 15000);
  onPrefs(() => tickClock()); // the account's own time zone changed: the clock and the footer say it at once
  // a browser signed in last time asks for the frame's first reads with the session check, not after it: the first
  // page waits for the notices bar (a signed-out browser's answers are 401s, forgotten; signing in asks again)
  let early = signedInHint();
  if (early) { loadAbout(); loadNotices(); loadCarCount(); }
  onSession((s) => {
    showAccount();
    if (s.signedIn) {
      if (!started) { started = true; if (!early) { loadAbout(); loadNotices(); loadCarCount(); } startEvents(); }
      early = false;
    } else {
      early = false;
      started = false;
      unread.clear();
      stopEvents?.(); stopEvents = null;
      forgetNotices();
      // the next person to sign in here may not see this car
      heard.clear();
      onlyCarIs(null);
      shown.car = null;
      showCarInSidebar(null);
    }
  });
}

/** The menu entries that depend on the account: the admins' own, and what it may do with the selected car. */
function showAllowed() {
  for (const links of [els.navLinks, els.tabs]) {
    for (const [id, a] of links || []) {
      const p = pageInfo(id);
      // (a phone's few tabs: Controls only where the car has commands; the menu behind the last tab lists it for an admin)
      if (p?.needs || p?.admin) a.hidden = (p.admin && noAdmin()) || !inMenu(p, shown.car?.id ?? null, { admin: links === els.navLinks && !noAdmin() });
    }
  }
  menuToPage();
}

/**
 * A page was asked for: its tab and its period answer the tap at once; update() follows when the car is in.
 * tz: the zone known so far, null when none is (the period then waits for update() before it can be changed).
 */
export function opening(activePage, period, tz) {
  showTabs(activePage);
  if (period) setPeriodShown(period, tz);
}

/** The router tells the frame what page is shown: { s (state), info, car, period, tz }. */
export async function update({ s, info, car, period, tz = null }) {
  const page = info?.id || s.page;
  const activePage = info?.parent || page;
  for (const [id, a] of els.navLinks || []) {
    carLink(a, id);
    if (id === activePage) a.setAttribute('aria-current', 'page'); else a.removeAttribute('aria-current');
  }
  for (const g of document.querySelectorAll('.nav-group')) {
    const has = pagesIn(g.dataset.group).some((p) => p.id === activePage);
    g.classList.toggle('has-current', has);
    const head = g.querySelector('.nav-group-head');
    // the group holding the open page is always open
    if (has && head.getAttribute('aria-expanded') === 'false') head.setAttribute('aria-expanded', 'true');
  }
  showTabs(activePage);
  noticesPage(s);
  document.documentElement.toggleAttribute('data-has-period', !!period);
  setPeriodShown(period, tz);
  shown = { car, tz: tz || (car ? car.time_zone : null), page };
  tickClock();
  showAllowed();
  if (s.page !== 'sign-in' && s.page !== 'setup') refreshAccess().then((changed) => { if (changed) showAllowed(); });
  if (car) showCarInSidebar(car);
  else if (s.page !== 'sign-in' && s.page !== 'setup') {
    const my = s;
    const c = withHeard(await lastCarForSidebar());
    // a page without a car shows the last car's clock
    if (state.current() === my) { showCarInSidebar(c); shown.car = c; if (c) { shown.tz = c.time_zone; tickClock(); } showAllowed(); }
  }
}
