// The car switcher: a search over the cars this account may see (GET /api/v1/cars?search=, in the
// person's own order), opened by the car button in the sidebar or Ctrl/Cmd+K. Choosing a car keeps the
// page: /cars/c1/battery becomes /cars/c2/battery (shared/state.js linkForCar); a drive or charge goes
// to the other car's list; a page without a car goes to the car's overview. Works for any number of
// cars: it asks the server for as many matches as fit and says how many there are.

import * as api from '../shared/api.js';
import * as state from '../shared/state.js';
import { h, replace } from '../shared/dom.js';
import { format } from '../shared/units.js';
import { icon } from './icons.js';
import { ago, stateLabel, carMeta, batteryNow } from './fmt.js';

let dlg = null, input = null, list = null, foot = null, active = -1, rows = [], timer = 0, seq = 0, showSold = false, lastPage = null;
let waiting = false; // the list for what is typed is still to come: `rows` is empty until then
let enter = false;   // Enter was pressed while it was: the first car of the list is opened once it is there
let asking = null;   // the list of cars asked last: cancelled once a newer search asks or the switcher closes (the server stops it)
const IS_MAC = /Mac|iPhone|iPad/.test(navigator.platform || navigator.userAgent || '');
export const SWITCH_KEYS = IS_MAC ? ['⌘', 'K'] : ['Ctrl', 'K'];

function mark(text, q) {
  if (!q) return text;
  const i = String(text).toLowerCase().indexOf(q.toLowerCase());
  if (i < 0) return text;
  return [text.slice(0, i), h('mark', null, text.slice(i, i + q.length)), text.slice(i + q.length)];
}

function option(c, q, current) {
  const n = c.now || {}, soc = batteryNow(n);
  const st = n.state || 'unknown';
  const where = n.place?.name || null;
  const meta = [carMeta(c), where].filter(Boolean).join(' · ');
  const o = h('div', {
    class: ['sw-opt', c.id === current && 'is-current', state.isSold(c) && 'is-sold'], role: 'option', id: `sw-${c.id}`, dataset: { state: st, car: c.id },
    'aria-selected': 'false', onclick: () => choose(c),
  },
  h('span', { class: ['dot', n.stale && 'is-stale'], 'aria-hidden': 'true' }),
  h('span', { class: 'sw-opt-main' },
    h('span', { class: 'sw-opt-name' }, h('span', { class: 'sw-opt-name-text' }, mark(c.name, q)), state.isSold(c) ? h('span', { class: 'tag tag--plain' }, 'Sold') : null, c.id === current ? h('span', { class: 'tag tag--plain' }, 'Open now') : null),
    h('span', { class: 'sw-opt-meta' }, mark(meta, q))),
  state.isSold(c) ? h('span', { class: 'sw-opt-side' }, h('span', null, c.sold_date ? `Sold on ${c.sold_date}` : 'Sold'), h('span', { class: 'age age--old' }, n.at_ms ? `last data ${ago(n.at_ms)}` : 'no data')) : h('span', { class: 'sw-opt-side' },
    h('span', null, `${stateLabel(st)}${soc != null ? ` · ${format(soc, 'percent')}` : ''}`),
    h('span', { class: ['age', n.stale ? 'age--stale' : 'age--old'] }, n.at_ms ? ago(n.at_ms) : 'no data yet')),
  h('span', { class: 'kbd enter', 'aria-hidden': 'true' }, 'Enter'));
  return o;
}

/** The cars listed are not those of what is typed (any more): none can be chosen by key until load() has painted. */
function outdated() {
  waiting = true;
  enter = false;
  rows = [];
  setActive(-1);
}

async function load() {
  const my = ++seq;
  asking?.abort();
  const ctl = new AbortController();
  asking = ctl;
  const q = input.value.trim();
  const limit = Math.max(8, Math.min(50, Math.floor((window.innerHeight * 0.6) / 56)));
  try {
    // how many cars are sold comes from the fleet's own count: the sold ones are often not among the first listed
    const [page, summary] = await Promise.all([api.page('cars', { search: q || null, sort: 'custom', limit }, { signal: ctl.signal }),
      q ? null : api.get('fleet/summary', null, { maxAgeMs: 30000 }).catch(() => null)]);
    if (my !== seq) return;
    lastPage = { page, q, soldAll: Number.isInteger(summary?.sold) ? summary.sold : null };
    waiting = false;
    paint();
    const first = enter && dlg.open ? rows[0] : null;
    enter = false;
    if (first) choose(first);
  } catch (e) {
    if (my !== seq || api.isAbort(e)) return;
    waiting = enter = false;
    replace(list, h('p', { class: 'sw-more' }, 'Could not load the cars. ', e.message));
  }
}

// a search lists sold cars too (marked Sold); without one they wait behind "Sold cars (n)", except the open car
function paint() {
  const { page, q, soldAll } = lastPage;
  const current = state.current().car || state.lastCar();
  const { sold } = state.splitSold(page.items);
  const soldOther = q ? [] : sold.filter((c) => c.id !== current);
  const main = q ? page.items : page.items.filter((c) => !soldOther.includes(c));
  rows = showSold ? [...main, ...soldOther] : main;
  // every sold car but the open one (which stays in the list above), also those further down than the cars loaded
  const soldN = q ? 0 : Math.max(soldOther.length, (soldAll ?? 0) - (sold.length - soldOther.length));
  const soldUnlisted = soldN - soldOther.length;
  const soldBtn = soldN ? h('button', { class: 'sw-sold-toggle', type: 'button', 'aria-expanded': String(showSold),
    onclick: () => { showSold = !showSold; paint(); focusSheet(dlg, input, list, byKeys); } }, icon('chev-d', showSold ? 'ico--sm sw-rot' : 'ico--sm'), `Sold cars (${soldN})`) : null;
  const soldMore = showSold && soldUnlisted > 0 ? h('p', { class: 'sw-more sw-sold-more' },
    soldOther.length ? `${soldUnlisted} more sold ${soldUnlisted === 1 ? 'car is' : 'cars are'} further down the list. ` : `${soldUnlisted === 1 ? 'It is' : 'They are'} further down the list than the cars shown here. `,
    'Type the name, or ', h('a', { href: state.buildUrl('fleet', { query: { sold: '1' } }), onclick: () => dlg.close() }, 'see the sold cars on Fleet'), '.') : null;
  replace(list,
    h('div', { class: 'sw-group-label' }, h('span', null, q ? 'Matching cars' : 'Your cars'), h('span', null, page.total != null ? `${page.total - soldN} in all` : page.next ? 'more below' : `${main.length}`)),
    main.length ? main.map((c) => option(c, q, current)) : h('p', { class: 'sw-more' }, q ? `No car matches "${q}". Search by name, model or VIN prefix.` : soldOther.length ? 'Every car is sold.' : 'No cars yet. A car appears when its CAN Bridge first uploads.'),
    soldBtn, showSold ? soldOther.map((c) => option(c, q, current)) : null, soldMore,
    page.next ? h('p', { class: 'sw-more' }, 'More cars match. Type more of the name, or ', h('a', { href: state.buildUrl('fleet', { query: q ? { search: q } : null }), onclick: () => dlg.close() }, 'see them all on Fleet'), '.') : null);
  if (waiting) rows = []; // (drawn again for the sold cars while another search is on its way)
  setActive(rows.length ? 0 : -1);
}

function setActive(i) {
  const opts = [...list.querySelectorAll('.sw-opt')];
  opts.forEach((o) => o.setAttribute('aria-selected', 'false'));
  if (!rows.length) i = -1;
  active = i;
  if (i < 0) input.removeAttribute('aria-activedescendant');
  if (i >= 0 && opts[i]) {
    opts[i].setAttribute('aria-selected', 'true');
    opts[i].scrollIntoView({ block: 'nearest' });
    input.setAttribute('aria-activedescendant', opts[i].id);
  }
}

function choose(car) {
  const page = wanted;
  dlg.close();
  state.rememberCar(car.id, { sold: state.isSold(car) });
  state.navigate(page ? state.linkTo(page, { car: car.id }) : state.linkForCar(car.id));
}

function build() {
  input = h('input', { type: 'search', placeholder: 'Find a car by name, model or VIN prefix', 'aria-label': 'Find a car', autocomplete: 'off', spellcheck: 'false', role: 'combobox', 'aria-controls': 'sw-list', 'aria-expanded': 'true' });
  input.addEventListener('input', () => { outdated(); clearTimeout(timer); timer = setTimeout(load, 160); });
  input.addEventListener('keydown', (e) => {
    if (e.key === 'ArrowDown') { e.preventDefault(); setActive(Math.min(rows.length - 1, active + 1)); }
    else if (e.key === 'ArrowUp') { e.preventDefault(); setActive(Math.max(0, active - 1)); }
    else if (e.key === 'Enter' && rows[active]) { e.preventDefault(); choose(rows[active]); }
    else if (e.key === 'Enter' && waiting) { e.preventDefault(); enter = true; }
  });
  list = h('div', { class: 'sw-list', id: 'sw-list', role: 'listbox', 'aria-label': 'Cars' });
  foot = h('div', { class: 'sw-foot' },
    h('span', { class: 'sw-keys' }, h('span', { class: 'kbd' }, '↑'), h('span', { class: 'kbd' }, '↓'), ' choose', h('span', { class: 'sw-sep' }, '·'), h('span', { class: 'kbd' }, 'Enter'), ' open this page for the car'),
    h('a', { class: 'sw-all', href: '/', onclick: () => dlg.close() }, icon('fleet', 'ico--sm'), 'All cars'));
  dlg = h('dialog', { class: 'switcher', 'aria-label': 'Switch car' },
    h('div', { class: 'sw-search' }, icon('car'), input,
      h('button', { class: 'btn btn--ghost btn--icon btn--sm', type: 'button', 'aria-label': 'Close the list of cars', onclick: () => dlg.close() }, icon('x'))),
    list, foot);
  dlg.addEventListener('click', (e) => { if (e.target === dlg) dlg.close(); });
  dlg.addEventListener('close', () => { clearTimeout(timer); asking?.abort(); enter = false; });
  document.body.append(dlg);
}

/* ---------- a link to a page of one car while no car is known
 * No car was opened in this browser yet, or the server has none: state.linkTo answers All cars for such a page, and a
 * click would load All cars again without a word. carLink(a, page) sets the link's address and, while that is so, makes
 * a click open the switcher instead: it lists the cars to open that page for, or says that there is no car yet. */
let wanted = null;   // the page the switcher was opened for (a chosen car opens it), else null: the page shown
const carLinks = new WeakSet();
export function carLink(a, page) {
  const href = state.linkTo(page);
  a.setAttribute('href', href);
  if (page !== 'fleet' && href === state.buildUrl('fleet')) { a.dataset.needsCar = page; a.setAttribute('aria-haspopup', 'dialog'); }
  else { delete a.dataset.needsCar; a.removeAttribute('aria-haspopup'); }
  if (carLinks.has(a)) return;
  carLinks.add(a);
  a.addEventListener('click', (e) => {
    const to = a.dataset.needsCar;
    if (!to || e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    e.preventDefault();
    openCarSwitcher(e);
    wanted = to;
  });
}

/** Whether a button was pressed by a key: its click then counts no presses (a screen reader's tap may look the same). */
export const pressedByKey = (e) => e?.type === 'click' && e.detail === 0;

/**
 * Show a sheet with a search box and a list, the focus on the box. Opened with a finger on a phone the list has it: the
 * box would bring the keyboard up over half of the choices. keys: opened by a key, so the box has it there too.
 */
export function focusSheet(sheet, box, choices, keys = false) {
  const byFinger = !keys && !!document.documentElement.dataset.phone && matchMedia('(pointer: coarse)').matches;
  // (before it opens: showModal() gives the focus to the first field unless another part asks for it)
  choices.toggleAttribute('autofocus', byFinger);
  if (byFinger) choices.tabIndex = -1; else choices.removeAttribute('tabindex');
  if (!sheet.open) sheet.showModal();
  if (byFinger) choices.focus({ preventScroll: true }); else box.focus();
}

let byKeys = false;
/** Open the car switcher. by: the click that asked for it, or { keys: true } when a key did. */
export function openCarSwitcher(by = null) {
  const keys = by?.keys === true || pressedByKey(by);
  if (!dlg) build();
  byKeys = keys;
  wanted = null;
  input.value = '';
  showSold = false;
  outdated();
  replace(list, h('p', { class: 'sw-more' }, 'Loading the cars …'));
  focusSheet(dlg, input, list, keys);
  load();
}

/* ---------- sold cars in a page's own car pickers (like the switcher above and Fleet)
 * soldParts(items, keep, { search, isSold, id }) -> { main, sold }: sold cars wait in `sold` unless their id is in
 * `keep` (the current or picked car) or a search is typed; `main` keeps the order given.
 * soldOptions(sold, mk) -> an <optgroup> "Sold cars (n)" of mk(car) options, or null, for a <select>.
 * soldToggle(n, open, onToggle) -> a "Sold cars (n)" button for a checkbox list, or null when n is 0. */
export function soldParts(items = [], keep = [], { search = false, isSold = state.isSold, id = (c) => c.id } = {}) {
  const ids = new Set([].concat(keep ?? []).filter((x) => x != null && x !== '').map(String));
  const main = [], sold = [];
  for (const c of items || []) (!search && isSold(c) && !ids.has(String(id(c))) ? sold : main).push(c);
  return { main, sold };
}
export function soldOptions(sold, mk) {
  return sold && sold.length ? h('optgroup', { label: `Sold cars (${sold.length})` }, sold.map(mk)) : null;
}
export function soldToggle(n, open, onToggle) {
  if (!n) return null;
  return h('button', { class: 'sw-sold-toggle pick-sold-toggle', type: 'button', 'aria-expanded': String(!!open), onclick: onToggle },
    icon('chev-d', open ? 'ico--sm sw-rot' : 'ico--sm'), `Sold cars (${n})`);
}
