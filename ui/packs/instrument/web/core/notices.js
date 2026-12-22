// The notices bar: server notices (certificate, vault, recovery key file, the opt-in release notice), each
// with its cause and a link to the fix. Loaded at start and after a `notice` event; information notices
// can be put away for this browser tab, the release notice for that newer build in this browser. What the open page says
// itself in a box of its own (Controls) is not said here too.
// On a phone the warnings and the information notices are one line, "3 notices · Show", which opens them; errors stay open.

import * as api from '../shared/api.js';
import { h, replace } from '../shared/dom.js';
import { icon } from './icons.js';
import { flash } from './flash.js';
import { pageInfo } from './pages.js';
import { parseUrl } from '../shared/state.js';
import { releaseDismissed, dismissRelease } from '../shared/release.js';
import { isTmNotice, tmNoticeFix, TM_NOTICE_ACTION } from '../shared/teslamate.js';
import { shownZone, getAccountZone, formatDateTime } from '../shared/time.js';
import { onPrefs } from './prefs.js';

const HIDDEN_KEY = 'sentrymate.notices-hidden';
let box = null;
let items = [];
const subs = new Set();
let firstDone = null;
/** Resolves once the notices were loaded the first time and are in the bar (or could not be loaded). */
export const noticesLoaded = new Promise((resolve) => { firstDone = resolve; });

const hidden = () => { try { return new Set(JSON.parse(sessionStorage.getItem(HIDDEN_KEY) || '[]')); } catch { return new Set(); } };
const hide = (code) => { try { const s = hidden(); s.add(code); sessionStorage.setItem(HIDDEN_KEY, JSON.stringify([...s])); } catch { /* fine */ } };

/** The notices now (the /notices items). */
export const getNotices = () => items;
/** f(items) after the notices changed. Returns off(). */
export function onNotices(f) { subs.add(f); return () => subs.delete(f); }

// 'Settings: Server and access' for a fix link inside the app
function fixLabel(link) {
  try {
    const p = parseUrl(link).page;
    const info = pageInfo(p);
    if (info) return `Open ${info.title}`;
  } catch { /* not an app link */ }
  return 'How to fix';
}

// a Tesla account's notice (admins only) links to that account on Settings: Integrations, a local TeslaMate notice
// (admins only) to its section there
const TESLA = new Set(['tesla_sign_in_needed', 'tesla_account_error']);
// the panel of Settings: Server and access where a notice is put right (the ids of pages/settings-server.js)
const SERVER_PANEL = {
  certificate_expired: 'certificate', certificate_expiring: 'certificate', key_file_with_data: 'certificate', key_file_open: 'certificate',
  recovery_key_unsaved: 'certificate', data_damaged: 'full-rebuild', data_repaired: 'full-rebuild', rebuild_failed: 'full-rebuild',
};
function fixOf(n) {
  if (TESLA.has(n.code) && n.detail?.account) return `${(n.fix_link || '/settings/integrations').split('#')[0]}#tesla-${encodeURIComponent(n.detail.account)}`;
  if (isTmNotice(n)) return tmNoticeFix(n);
  // (one that names the page alone: the page's panel it is about)
  if (n.fix_link === '/settings/server' && SERVER_PANEL[n.code]) return `${n.fix_link}#${SERVER_PANEL[n.code]}`;
  return n.fix_link || null;
}
function fixWords(n) {
  if (TESLA.has(n.code)) return 'Open the Tesla account';
  if (isTmNotice(n)) return TM_NOTICE_ACTION;
  return fixLabel(fixOf(n));
}

// a moment in the reader's own time: the account's zone, else this device's
const browserZone = () => { try { return Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC'; } catch { return 'UTC'; } };
const moment = (ms) => formatDateTime(ms, shownZone(browserZone()), { weekday: false, now: api.now() });
// the troubles whose since_ms is when they began, and those whose since_ms is when it was last tried
const SINCE = new Set(['tesla_sign_in_needed', 'teslafi_token_refused', 'data_damaged', 'rebuild_failed', 'wall_connector_unreachable']);
const TRIED = new Set(['tesla_account_error', 'teslafi_account_error']);
function whenWords(n) {
  if (!(n.since_ms > 0)) return null;
  return SINCE.has(n.code) || isTmNotice(n) ? `since ${moment(n.since_ms)}` : TRIED.has(n.code) ? `last tried ${moment(n.since_ms)}` : null;
}
// the server writes its moments in UTC; what each one is stands in `detail`
const UTC_MINUTE = /\d{4}-\d\d-\d\d \d\d:\d\d UTC/;
function textOf(n) {
  const ms = n.detail?.until_ms ?? n.detail?.last_data_ms, text = n.message || n.code;
  return ms > 0 ? text.replace(UTC_MINUTE, () => moment(ms)) : text;
}

// a damaged drives table (admins only): Repair puts what reads back, reads the imports' kept uploads again and makes
// the rest from the logs (POST cars/{car}/repair); the notices are read again when it is done
const repairCars = (n) => (n.code === 'data_damaged'
  ? [...new Set((n.detail?.files || []).filter((f) => f.mend === 'repair').map((f) => f.car))] : []);
async function repair(car, button) {
  button.disabled = true;
  button.textContent = 'Repairing…';
  try {
    await api.post(`cars/${car}/repair`, { table: 'drives' });
  } catch (e) {
    button.disabled = false;
    button.textContent = 'Repair';
    button.title = e?.message || 'The repair did not start';
    flash(`The repair did not start: ${e?.message || 'try again.'}`, { kind: 'error' });
  }
}

// the page that is open: { page, car }. Controls says its own notices on top, with what to do
let here = null;
function saidThere(n, at) {
  if (at?.page !== 'controls') return false;
  try { const to = parseUrl(fixOf(n) || ''); return to.page === 'controls' && to.car === at.car; } catch { return false; }
}
/** The frame tells what page is open, so that a notice which leads there is left out while it is. */
export function noticesPage({ page, car = null }) {
  const was = here;
  here = { page, car };
  if (items.some((n) => saidThere(n, was) !== saidThere(n, here))) render();
}

// a phone (<html data-phone>, boot.js): what is not an error is folded into one line until it is opened
const onPhone = () => !!document.documentElement.dataset.phone;
let opened = false; // the reader opened them: kept from page to page, until the page is loaded again or they sign out

/** The line over the folded notices, and the notices under it. */
function folded(list, rows) {
  const warns = list.some((n) => n.level === 'warning');
  const what = `${list.length} ${list.length === 1 ? 'notice' : 'notices'}`;
  const under = h('div', { class: 'notice-folded', id: 'notices-folded', hidden: !opened }, rows);
  const button = h('button', { class: 'notice-fold-btn', type: 'button', 'aria-controls': 'notices-folded', onclick: () => { opened = !opened; say(); } });
  const say = () => {
    under.hidden = !opened;
    button.textContent = opened ? 'Hide' : 'Show';
    button.setAttribute('aria-expanded', String(opened));
    button.setAttribute('aria-label', `${button.textContent} ${what}`);
  };
  say();
  return [h('div', { class: 'notice notice-fold', dataset: { level: warns ? 'warning' : 'info' } }, icon(warns ? 'warn' : 'info'),
    h('span', { role: warns ? 'alert' : 'status' }, what), h('span', { 'aria-hidden': 'true' }, '·'), button), under];
}

function render() {
  if (!box) return;
  const gone = hidden();
  // the release notice (admins only) is put away per newer build, in this browser; the others per tab
  const shown = items.filter((n) => !saidThere(n, here) && (n.code === 'release_available' ? !releaseDismissed(n) : !(n.level === 'info' && gone.has(n.code))));
  box.hidden = !shown.length;
  const rowOf = (n) => {
    const level = n.level === 'error' || n.level === 'warning' ? n.level : 'info';
    const row = h('div', { class: 'notice', dataset: { level, code: n.code }, role: level === 'info' ? 'status' : 'alert' },
      icon(level === 'info' ? 'info' : 'warn'),
      h('span', { class: 'notice-text' }, textOf(n)),
      whenWords(n) ? h('span', { class: 'notice-when' }, whenWords(n)) : null,
      repairCars(n).map((car) => h('button', { class: 'btn btn--sm', type: 'button', onclick: (ev) => repair(car, ev.currentTarget) },
        repairCars(n).length > 1 ? `Repair ${car}` : 'Repair')),
      fixOf(n) ? h('a', { class: 'btn btn--sm', href: fixOf(n) }, fixWords(n), icon('arrow-r', 'ico--sm')) : null,
      level === 'info' ? h('button', { class: 'btn btn--ghost btn--icon btn--sm', type: 'button', 'aria-label': 'Hide this notice for now',
        onclick: () => { if (n.code === 'release_available') dismissRelease(n); else hide(n.code); render(); } }, icon('x', 'ico--sm')) : null);
    return row;
  };
  const fold = onPhone() ? shown.filter((n) => n.level !== 'error') : [];
  const onFold = !!document.activeElement?.closest?.('.notice-fold');
  replace(box, shown.filter((n) => !fold.includes(n)).map(rowOf), fold.length ? folded(fold, fold.map(rowOf)) : null);
  if (onFold) box.querySelector('.notice-fold-btn')?.focus({ preventScroll: true }); // (the line was drawn again under the keyboard)
}

/** Load the notices into the bar. Safe to call again (after a `notice` event, after signing in). A read that fails
 * leaves the ones shown, which are still the newest known, and is made once more a little later. */
export const loadNotices = () => readNotices(false);

const AGAIN_MS = 5000;
let again = 0;        // the timer of the second try
let person = 0;       // counts the sign-outs: an answer asked for before one is not the next person's
let unread = false;   // the last read failed
/** True when the notices could not be read the last time they were asked for. */
export const noticesUnread = () => unread;
async function readNotices(second) {
  clearTimeout(again);
  const who = person;
  try {
    const r = await api.get('notices', null, { keep: true }); // a page that lists notices too reuses it
    if (who !== person) { firstDone(); return items; }
    items = r.items || [];
    unread = false;
  } catch (e) {
    if (who !== person) { firstDone(); return items; }
    unread = e?.status !== 401;
    if (e?.status === 401) items = []; // signed out
    clearTimeout(again); // (two reads that failed: one second try)
    if (!second && e?.status !== 401 && e?.status !== 403) again = setTimeout(() => readNotices(true), AGAIN_MS);
  }
  tell();
  firstDone();
  return items;
}
function tell() {
  render();
  for (const f of [...subs]) { try { f(items); } catch (e) { console.error(e); } }
}

/** Signed out: nothing of this person's notices is left for the next one. */
export function forgetNotices() {
  person++;
  unread = false;
  opened = false;
  clearTimeout(again);
  if (!items.length) return;
  items = [];
  tell();
}

/** The frame calls this once with the #notices element. */
export function initNotices(el) {
  box = el;
  // the window became a phone's, or stopped being one: folded, or each open (a phone only turned draws nothing again:
  // a Repair under way keeps its button)
  let phone = onPhone();
  globalThis.addEventListener('phonelayout', () => { if (onPhone() !== phone) { phone = !phone; render(); } });
  // the account's own time zone came in, or changed: the moments said are in it
  let zone = getAccountZone();
  onPrefs(() => { if (getAccountZone() !== zone) { zone = getAccountZone(); render(); } });
}
