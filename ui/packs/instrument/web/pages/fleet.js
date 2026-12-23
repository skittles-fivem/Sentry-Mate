// Fleet (/): every car at once, the ones that need a look, and the counts per state. Works for any
// number of cars: the list is searched, sorted and paged by the server (GET /api/v1/cars). Updates by
// itself when a car is added, renamed or changes state (live events). Each person can pin cars; pinned
// cars come first in "Your order" (preferences pinned_cars).

import { shownZone, formatDayKey } from '../shared/time.js';
import { invalidate } from '../shared/api.js';
import * as state from '../shared/state.js';
import { h, replace, setVars } from '../shared/dom.js';
import { format, getUnits, possible } from '../shared/units.js';
import { formatNumber } from '../shared/i18n.js';
import { icon } from '../core/icons.js';
import { pageHead, panel, panelLink } from '../core/page.js';
import { dataTable } from '../core/table.js';
import { emptyState } from '../core/states.js';
import { statePill, STATES, ago, agoEl, carMeta, when, dur, batteryNow, zoneTail } from '../core/fmt.js';
import { getPrefs, savePrefs, onPrefs, isAdmin } from '../core/prefs.js';
import { flash } from '../core/flash.js';
import { srcMark } from '../core/source.js';
import { FLEET_FIRST_DIR as FIRST_DIR, FLEET_PAGE, fleetFilters, fleetQuery, fleetTopReads } from '../core/first-reads.js';

export const id = 'fleet';
export const css = true;
export const title = () => 'All cars';

// the list and the counts follow the cars at most this often
const REFRESH_MS = 10000;
// an answer just checked is taken again for this long (shared/api.js WARM_MS); when this page was last left, and when
// its first answers were last read ahead (by the router, core/first-reads.js)
const KEPT_MS = 10000;
let leftAt = -Infinity, aheadAt = -Infinity;
export const prefetch = () => { aheadAt = performance.now(); };

const SORTS = [['custom', 'Your order'], ['last_activity', 'Last activity'], ['name', 'Name'], ['soc', 'Battery']];
const TYRE = { fl: 'Front left', fr: 'Front right', rl: 'Rear left', rr: 'Rear right' };
const DOOR = { fl: 'Front left door', fr: 'Front right door', rl: 'Rear left door', rr: 'Rear right door', trunk: 'Trunk', frunk: 'Frunk', liftgate: 'Liftgate' };

// what an attention item says, and the page that shows its cause
function attention(a, car) {
  const d = a.detail || {};
  const c = { car: a.car };
  switch (a.code) {
    case 'stopped_mid_drive': return { text: 'Data stopped in the middle of a drive.', href: state.linkTo('drives', c), go: 'Drives' };
    case 'stopped_mid_charge': return { text: 'Data stopped in the middle of a charge.', href: state.linkTo('charges', c), go: 'Charges' };
    case 'upload_silence': {
      // raised on the age of the newest log's data (since_ms); when the last upload came (detail.last_upload_ms) is
      // another time: a bridge that sends old logs first uploaded minutes ago and still has nothing new
      const span = (t) => ago(t).replace(/ ago$/, '');
      const text = a.since_ms == null ? 'No upload for a long time. The CAN Bridge may be off or out of range.'
        : d.last_upload_ms != null && d.last_upload_ms - a.since_ms > 3600000 ? `No new data for ${span(a.since_ms)}; the last upload came ${ago(d.last_upload_ms)}, with older logs.`
          : `No upload for ${span(a.since_ms)}. The CAN Bridge may be off or out of range.`;
      return { text, href: state.linkTo('health', c), go: 'Data health' };
    }
    case 'trust_failed': return { text: `A log failed its check${d.reason ? ` (${String(d.reason).replace(/_/g, ' ')})` : ''}; its time shows as unknown.`, href: state.linkTo('health', c), go: 'Data health' };
    case 'gps_inputs_disagree': return { text: 'One input’s GPS positions are out of step with the others’; its positions are not used there.', href: state.linkTo('health', c), go: 'Data health' };
    case 'logs_missing': return { text: 'Some logs are missing on the server; the car was asked to send them again.', href: state.linkTo('health', c), go: 'Data health' };
    case 'low_battery': return { text: `Battery low: ${format(batteryNow(d), 'percent')}.`, href: state.linkTo('car', c), go: 'Overview' };
    case 'tyre_low': return { text: `${TYRE[d.tyre] || 'A'} tyre at ${format(d.pressure_kpa, 'pressure')}, ${format(d.recommended_kpa, 'pressure')} recommended.`, href: `${state.linkTo('car', c)}#tyres`, go: 'Show the tyres' };
    case 'door_open_asleep': return { text: `${DOOR[d.door] || 'A door'} open while the car sleeps.`, href: `${state.linkTo('car', c)}#doors`, go: 'Show the doors' };
    default: return { text: a.code.replace(/_/g, ' '), href: state.linkTo('car', c), go: 'Overview' };
  }
}

// set-up causes, said plainly, with the fix
const FIX = {
  no_token: ['No upload token yet', 'Make one in Settings: Cars and enter it in the CAN Bridge app. A car appears when its first log arrives.'],
  token_unused: ['A token was made but never used', 'No CAN Bridge has uploaded with it yet. Check the server address and the token in the CAN Bridge app.'],
  key_waiting: ['A CAN Bridge key is waiting', 'A CAN Bridge is uploading with a key that is not tied to a car yet. Assign it to a car in Settings: Cars.'],
  logs_waiting_trust: ['Logs are waiting for trust', 'Some logs wait until their signing key is trusted. Trust the key in Settings: Cars.'],
  gps_inputs_disagree: ['Positions from one input are out of step', 'One input’s GPS positions are far from the others’ at the same moments; its positions are not used there. The car’s Data health page says which input.'],
  logs_missing: ['Logs missing on the server', 'The server lost some logs and asked the car to send them again. They come in by themselves; the car’s Data health page says how many.'],
  import_running: ['An import is still running', 'Its cars appear when the import finishes. Follow it on the Import page.'],
};

export async function mount(ctx) {
  const prefs = getPrefs() || {};
  let pinned = [...(prefs.pinned_cars || [])];
  const q = ctx.query;
  // the order: the Order menu picks what to sort by, a column header too (and flips the direction)
  const { search, ...first } = fleetFilters(q, prefs);
  let { sort, dir, state: stateFilter } = first;
  const COL_OF = { name: 'name', soc: 'soc', last_activity: 'age' };
  const SORT_OF = { name: 'name', soc: 'soc', age: 'last_activity' };
  const headSort = () => (COL_OF[sort] ? { key: COL_OF[sort], dir } : null);

  const sub = h('p', { class: 'page-sub' });
  const headStats = h('dl', { class: 'head-stats' });
  const board = h('div', { class: 'fleet-board', role: 'group', 'aria-label': 'Cars by state' });
  const attn = h('div');
  const empty = h('section', { class: 'panel', hidden: true, cover: ['cars.empty.title', 'cars.empty.hint'] });
  // sold cars: left out of the list (and of the tiles and counts, by the server) until "Sold cars (n)" shows them;
  // a search finds them as well
  let showSold = q.sold === '1';
  const soldBtn = h('button', { class: 'btn btn--sm sold-toggle', type: 'button', hidden: true, onclick: () => { showSold = !showSold; ctx.setQuery({ sold: showSold ? '1' : null }); paintSold(); } });
  let soldN = 0;
  function paintSold() {
    soldBtn.hidden = !soldN;
    soldBtn.setAttribute('aria-pressed', String(showSold));
    replace(soldBtn, icon(showSold ? 'check' : 'flag', 'ico--sm'), `Sold cars (${formatNumber(soldN)})`);
    soldBtn.title = showSold ? 'Hide the sold cars again' : 'Show the sold cars in the list, marked Sold';
    table.el.classList.toggle('hide-sold', soldHidden());
    table.recount();
  }
  const soldHidden = () => !showSold && !searchIn.value.trim();
  // the range in the person's choice, as the Overview's gauge: ideal where it is chosen and the car gives one
  const rangeOf = (n) => (getUnits().range === 'ideal' && n?.ideal_range_km != null ? n.ideal_range_km : n?.range_km);
  const isSold = state.isSold;
  const soldCell = (c) => h('span', { class: 'faint' }, '—');

  // the list
  const params = () => fleetQuery({ search: searchIn.value, state: stateFilter, sort, dir });
  const searchIn = h('input', { class: 'input', type: 'search', placeholder: 'Name, model or VIN prefix', value: search, 'aria-label': 'Search cars' });
  const stateSel = h('select', { class: 'select', 'aria-label': 'State' },
    h('option', { value: '' }, 'All states'), Object.entries(STATES).map(([k, v]) => h('option', { value: k, selected: k === stateFilter }, v.label)));
  const sortSel = h('select', { class: 'select', 'aria-label': 'Order', cover: ['cars.list.order', 'faq.reorder-cars', 'web.settings.general.car-order'] },
    SORTS.map(([v, l]) => h('option', { value: v, selected: v === sort }, `Order: ${l}`)));
  const orderNote = h('span', { class: 'toolbar-note' });
  const ORDER_NOTE = {
    custom: 'Pinned cars first, in pin order; then by last activity. Pins are yours, other people keep their own.',
    last_activity: 'Newest activity first.', name: 'A to Z by name.', soc: 'Highest battery first.',
  };
  const setOrderNote = () => {
    const flipped = sort !== 'custom' && dir !== FIRST_DIR[sort];
    orderNote.textContent = flipped ? { last_activity: 'Oldest activity first.', name: 'Z to A by name.', soc: 'Lowest battery first.' }[sort] : ORDER_NOTE[sort];
  };
  setOrderNote();

  const pinBtn = (c) => {
    const i = pinned.indexOf(c.id);
    const on = i >= 0;
    const move = (d) => async () => {
      const next = [...pinned];
      const at = next.indexOf(c.id), j = at + d; // (its place now: another tab may have changed the pins since)
      if (at < 0 || j < 0 || j >= next.length) return;
      [next[at], next[j]] = [next[j], next[at]];
      await setPinned(next, null);
    };
    return h('span', { class: 'pin-cell' },
      h('button', { class: ['btn btn--ghost btn--icon btn--sm pin-btn', on && 'is-on'], type: 'button', 'aria-pressed': String(on), title: on ? 'Unpin: list it by last activity' : 'Pin: list it first in Your order',
        'aria-label': `${on ? 'Unpin' : 'Pin'} ${c.name || 'this car'}`, onclick: () => setPinned([...pinned.filter((x) => x !== c.id), ...(on ? [] : [c.id])], on ? `${c.name} unpinned.` : `${c.name} pinned: it comes first in Your order.`) }, icon('flag', 'ico--sm'), h('span', { class: 'pin-word' }, on ? 'Pinned' : 'Pin')),
      on && sort === 'custom' ? h('button', { class: 'btn btn--ghost btn--icon btn--sm', type: 'button', disabled: i === 0, 'aria-label': `Move ${c.name} up`, title: 'Move up', onclick: move(-1) }, icon('chev-l', 'ico--sm rot-90')) : null,
      on && sort === 'custom' ? h('button', { class: 'btn btn--ghost btn--icon btn--sm', type: 'button', disabled: i === pinned.length - 1, 'aria-label': `Move ${c.name} down`, title: 'Move down', onclick: move(1) }, icon('chev-r', 'ico--sm rot-90')) : null);
  };
  let saving = 0;
  // the pins of another tab or device: a pin made here is added to them, not put in their place (while a change of
  // this page is being saved its own list stands; what the server has then is looked at once it is in)
  function takePins() {
    const now = getPrefs()?.pinned_cars || [];
    if (saving || !ctx.alive() || now.join() === pinned.join()) return;
    pinned = [...now];
    invalidate('cars?'); // (an answer checked a moment ago has the order before)
    table.reload(params());
  }
  async function setPinned(next, note) {
    const before = pinned;
    pinned = next;
    saving++;
    try {
      await savePrefs({ pinned_cars: next });
      if (note) flash(note);
      table.reload(params());
    } catch (e) {
      pinned = before;
      flash(`Could not change the order: ${e.message}`, { kind: 'error' });
    } finally { saving--; }
    takePins();
  }

  // "since Nov 16, 2026, 14:00 PST": a line breaks between the day and the time, never inside one
  const sinceWords = (ms, tz) => {
    const w = when(ms, tz), i = w.lastIndexOf(', '), day = w.slice(0, i + 1), time = `${w.slice(i < 0 ? 0 : i + 2)}${zoneTail(ms, tz, shownZone(ctx.tz))}`;
    return ['since ', day ? [h('span', null, day), ' '] : null, h('span', null, time)];
  };
  // a car installing an update: a small blue tag beside its state, as the Overview's
  const updatingBeside = (pill, u) => (u ? h('span', { class: 'state-pills' }, pill, ' ',
    h('span', { class: 'pill pill--updating', title: `The car is installing ${u.version ? `the update ${u.version}` : 'a software update'} (last heard ${ago(u.at_ms)}).` }, h('span', { class: 'dot', 'aria-hidden': 'true' }), 'Updating')) : pill);
  const columns = [
    { key: 'name', label: 'Car', sort: 'name', firstDir: 'asc', render: (c) => h('span', { class: 'car-cell' },
      h('span', { class: 'car-name-row' }, h('a', { class: 'car-name main', href: state.linkTo('car', { car: c.id }) }, c.name || `Unnamed ${c.model || 'car'}`), isSold(c) ? h('span', { class: 'tag tag--plain' }, 'Sold') : null),
      h('span', { class: 'car-meta' }, carMeta(c), ' ', c.vin_prefix ? h('span', { class: 'key-chip', title: 'VIN prefix (the serial number is never stored)' }, c.vin_prefix) : null,
        !c.name && isAdmin() ? [' · ', h('a', { class: 'link', href: state.buildUrl('settings-cars', { car: c.id }) }, 'Name it')] : null),
      srcMark(c, { short: true, cls: 'car-src' })) },
    { key: 'state', label: 'State', render: (c) => isSold(c) ? h('span', { class: 'cell-since' }, h('b', { class: 'sold-word' }, 'Sold'), h('span', null, c.sold_date ? `on ${formatDayKey(c.sold_date)}` : 'date not given')) : h('span', { class: 'cell-since' },
      updatingBeside(statePill(c.now?.state, { stale: c.now?.stale }), c.now?.updating),
      h('span', null, c.now?.since_ms ? sinceWords(c.now.since_ms, shownZone(c.time_zone)) : 'no data yet')) },
    { key: 'soc', label: 'Battery', sort: 'soc', firstDir: 'desc', title: 'Battery % as the car shows it (what can be used now) and estimated range, last known value', render: (c) => {
      if (isSold(c)) return soldCell(c);
      const soc = batteryNow(c.now);
      const bar = h('span', { class: ['bar', soc != null && soc < 20 && 'bar--low', c.now?.stale && 'bar--muted'] }, h('i'));
      setVars(bar, { '--w': `${Math.max(0, Math.min(100, soc ?? 0))}%` });
      return h('span', { class: 'cell-batt' }, bar, h('span', { class: 'cell-batt-text' }, h('b', null, format(soc, 'percent')), h('span', null, format(possible(rangeOf(c.now), 0), 'range'))));
    } },
    { key: 'place', label: 'Place', render: (c) => {
      if (isSold(c)) return soldCell(c);
      const n = c.now || {};
      const what = n.state === 'charging' && n.charge_power_kw != null ? `Charging at ${format(n.charge_power_kw, 'power')}` : n.plugged ? 'Plugged in' : n.state === 'driving' ? 'On the road' : null;
      return h('span', { class: 'cell-place' }, h('b', null, n.place?.name || (n.state === 'driving' ? 'Driving' : 'No saved place')), what ? h('span', null, what) : null);
    } },
    { key: 'age', label: 'Data', sort: 'last_activity', firstDir: 'desc', title: 'When the newest value was recorded. Logs arrive about a minute after the car records them; stale means no newer data for over an hour (an upload of older logs does not count).', render: (c) => {
      const n = c.now || {};
      if (isSold(c)) return h('span', { class: 'cell-since' }, h('span', { class: 'age age--old' }, n.at_ms ? agoEl(n.at_ms, shownZone(c.time_zone)) : 'no data'), h('span', null, 'history kept'));
      return h('span', { class: 'cell-since' },
        h('span', { class: ['age', n.stale ? 'age--stale' : n.state === 'driving' || n.state === 'charging' ? 'age--fresh' : 'age--old'] }, n.stale ? icon('clock') : null, n.at_ms ? agoEl(n.at_ms, shownZone(c.time_zone)) : 'no data'),
        n.stale ? h('span', null, 'last known state') : null);
    } },
    { key: 'pin', label: 'Order', cls: 'col-pin', csv: false, render: pinBtn },
  ];
  const noMatch = () => emptyState({ icon: 'search', title: 'No car matches', text: `Nothing matches${searchIn.value.trim() ? ` "${searchIn.value.trim()}"` : ''}${stateFilter ? ` in the state ${STATES[stateFilter].label.toLowerCase()}` : ''}. Clear the search or pick All states.` });
  const table = dataTable(ctx, {
    title: 'Cars', icon: 'car', path: 'cars', params: params(), columns, limit: FLEET_PAGE, csvName: 'cars', sort: headSort(), keepSort: false,
    onSort: (sNow) => {
      sort = SORT_OF[sNow.key]; dir = sNow.dir;
      sortSel.value = sort;
      setOrderNote();
      ctx.setQuery({ sort, dir: dir === FIRST_DIR[sort] ? null : dir });
    },
    cover: ['cars.list.cards', 'cars.list.live_refresh', 'faq.null-panels'],
    rowHref: (c) => state.linkTo('car', { car: c.id }),
    rowClass: (c) => (isSold(c) ? 'is-sold' : null),
    isHidden: (c) => isSold(c) && soldHidden(),
    hiddenTotal: () => (soldHidden() ? soldN : 0),
    allHidden: () => (stateFilter ? noMatch() : emptyState({ icon: 'flag', title: 'Every car here is sold', text: 'Press "Sold cars" above the list to see them.' })),
    empty: () => (searchIn.value.trim() || stateFilter ? noMatch()
      : emptyState({ icon: 'car', title: 'No cars yet', text: 'The reason and the fix are shown above.' })),
  });
  table.el.classList.add('fleet-table');
  ctx.onCleanup(onPrefs(takePins));
  paintSold();

  let timer = 0;
  const apply = () => {
    if (sortSel.value !== sort) { sort = sortSel.value; dir = FIRST_DIR[sort]; table.setSortKey(headSort()); }
    stateFilter = stateSel.value;
    setOrderNote();
    ctx.setQuery({ search: searchIn.value.trim() || null, state: stateFilter || null, sort, dir: dir === FIRST_DIR[sort] ? null : dir });
    paintSold();
    table.reload(params(), { asked: true });
    paintBoard(lastSummary);
  };
  searchIn.addEventListener('input', () => { clearTimeout(timer); timer = setTimeout(apply, 250); });
  stateSel.addEventListener('change', apply);
  sortSel.addEventListener('change', apply);
  ctx.onCleanup(() => clearTimeout(timer));

  replace(ctx.view,
    pageHead({ title: 'All cars', cls: 'page-head--fleet', actions: headStats }),
    board, attn, empty,
    h('div', { class: 'toolbar' },
      h('label', { class: 'field field--search' }, icon('search'), searchIn),
      stateSel, sortSel, orderNote, h('span', { class: 'grow' }), soldBtn),
    table.el);
  ctx.view.querySelector('.page-head-text').append(sub);

  let lastSummary = null;
  function paintBoard(s) {
    if (!s) return;
    const tile = (key, label, ic, value, subText, { stale = false } = {}) => {
      const pressed = !stale && stateFilter === key;
      const attrs = { class: ['state-tile', stale && 'state-tile--stale'], dataset: { state: stale ? null : key } };
      const kids = [h('span', { class: 'state-tile-label' }, icon(ic), h('span', { class: 'state-tile-name' }, label)), h('span', { class: 'state-tile-value' }, formatNumber(value)), h('span', { class: 'state-tile-sub' }, subText)];
      if (stale) return h('div', { ...attrs, title: 'Cars with no newer data for over an hour. Their last known state is shown and counted under it as well.' }, kids);
      return h('button', { ...attrs, type: 'button', 'aria-pressed': String(pressed), title: pressed ? 'Show every state' : `Show only ${label.toLowerCase()} cars`,
        onclick: () => { stateSel.value = pressed ? '' : key; apply(); } }, kids);
    };
    const n = s.cars || 0, b = s.by_state || {};
    const share = (v) => (n ? `${Math.round((v / n) * 100)}% of cars` : '—');
    replace(board,
      tile('driving', 'Driving', 'steer', b.driving || 0, share(b.driving || 0)),
      tile('charging', 'Charging', 'bolt', b.charging || 0, share(b.charging || 0)),
      tile('parked', 'Parked', 'park', b.parked || 0, 'not moving'),
      tile('asleep', 'Asleep', 'moon', b.asleep || 0, 'sleeping'),
      tile('unknown', 'Unknown', 'question', b.unknown || 0, 'no log for now'),
      tile('stale', 'Stale', 'clock', s.stale || 0, 'no upload for over 1\u00a0h', { stale: true }));
  }

  // namesFresh: after a 'fleet' event (car added, removed or renamed) the names are asked again, not cached
  async function loadTop(namesFresh = false) {
    const [counts, look, setUp] = fleetTopReads(ctx);
    // a failed read is said in the panel, never shown as fewer cars that need a look
    const [s, at, setup] = await Promise.all([counts, look.catch((e) => ({ items: [], next: null, failed: e })), setUp.catch(() => null)]);
    if (!ctx.alive()) return;
    lastSummary = s;
    paintBoard(s);
    soldN = s.sold || 0;
    paintSold();
    const cars = s.cars || 0;
    replace(sub,
      h('span', null, `${formatNumber(cars)} ${cars === 1 ? 'car' : 'cars'}`),
      h('span', { class: 'sep', 'aria-hidden': 'true' }), h('span', null, `${formatNumber(s.by_state?.driving || 0)} driving now`),
      s.sold ? [h('span', { class: 'sep', 'aria-hidden': 'true' }), h('span', null, `${formatNumber(s.sold)} sold, not counted`)] : null,
      s.stale ? [h('span', { class: 'sep', 'aria-hidden': 'true' }), h('span', { class: 'sub-warn' }, icon('clock', 'ico--sm'), `${formatNumber(s.stale)} stale, last known state shown`)] : null,
      h('span', { class: 'sep', 'aria-hidden': 'true' }), h('span', null, 'Updates by itself'));
    // attention: the cars that need a look, with the cause and the page that shows it, then set-up fixes
    const fixes = (setup?.fixes || []).filter((f) => FIX[f.cause]);
    // the count is the rows of the panel below ("8+" when more car items wait in the list)
    replace(headStats,
      h('div', { class: 'head-stat' }, h('dt', null, 'Need a look'), h('dd', { title: at.failed ? 'The cars that need a look could not be loaded' : null }, at.failed ? '?' : formatNumber(at.items.length + fixes.length), at.next ? '+' : '')),
      h('div', { class: 'head-stat' }, h('dt', null, 'Charging now'), h('dd', null, formatNumber(s.by_state?.charging || 0))));

    if (at.items.length || fixes.length || at.failed) {
      // an item brings its car's name; one that does not (a kept answer from before it did) has it looked up
      const names = new Map(at.items.filter((a) => a.name != null).map((a) => [a.car, a.name || 'Unnamed car']));
      await Promise.all([...new Set(at.items.map((a) => a.car))].filter((cid) => !names.has(cid)).map(async (cid) => {
        try { names.set(cid, (await ctx.api.get(`cars/${encodeURIComponent(cid)}`, null, namesFresh ? {} : { maxAgeMs: 60000 })).name); } catch { names.set(cid, null); }   // said as not loaded below, not by its id
      }));
      if (!ctx.alive()) return;
      replace(attn, panel({ title: 'Need a look', icon: 'warn', cls: 'attn-panel', side: at.next ? h('span', { class: 'faint' }, 'More below in the list') : null },
        at.failed ? h('p', { class: 'note warn', role: 'status' }, `The cars that need a look could not be loaded: ${at.failed.message}`) : null,
        h('ul', { class: 'attn-list' },
          at.items.map((a) => {
            const t = attention(a);
            return h('li', { class: 'attn-row' },
              h('a', { class: 'attn-car', href: state.linkTo('car', { car: a.car }) }, names.get(a.car) || 'A car whose name could not be loaded'),
              h('span', { class: 'attn-text' }, t.text),
              h('span', { class: 'attn-when faint' }, a.since_ms ? ago(a.since_ms) : ''),
              h('a', { class: 'panel-link', href: t.href }, t.go, icon('chev-r', 'ico--sm')));
          }),
          fixes.map((f) => h('li', { class: 'attn-row' },
            h('span', { class: 'attn-car' }, 'Set-up'),
            h('span', { class: 'attn-text' }, `${FIX[f.cause][0]}. ${FIX[f.cause][1]}`),
            h('span', { class: 'attn-when' }),
            h('a', { class: 'panel-link', href: f.link || '/settings/cars' }, f.cause === 'import_running' ? 'Import' : 'Settings: Cars', icon('chev-r', 'ico--sm')))))));
    } else replace(attn);

    // no car: say exactly why, and link the fix
    empty.hidden = cars > 0 || !!s.sold;
    const causes = (setup?.fixes || []).filter((f) => FIX[f.cause]);
    replace(empty, h('div', { class: 'empty' },
      h('div', { class: 'empty-icon' }, icon('car')),
      h('h3', null, 'No car to show yet'),
      h('p', null, isAdmin() ? 'A car appears here when its CAN Bridge (SMO) uploads its first log, or when a car of a Tesla account is matched to a new car here.' : 'Your account may not see any car yet. Ask an admin to add one to your account.'),
      isAdmin() ? h('p', { class: 'note' }, setup?.tesla_accounts
        ? [`${formatNumber(setup.tesla_accounts)} Tesla ${setup.tesla_accounts === 1 ? 'account is' : 'accounts are'} added: match its cars to start reading them. `, h('a', { class: 'link', href: `${state.buildUrl('settings-integrations')}#tesla` }, 'Tesla account')]
        : ['Another way in: add a Tesla account, and the server reads its cars from the Tesla API as well (optional; off until you add one). ', h('a', { class: 'link', href: `${state.buildUrl('settings-integrations')}#tesla` }, 'Add a Tesla account')]) : null,
      causes.length ? h('ul', { class: 'empty-causes' }, causes.map((f) => h('li', null, h('b', null, FIX[f.cause][0]), ': ', FIX[f.cause][1], ' ', h('a', { class: 'link', href: f.link || '/settings/cars' }, 'Fix it')))) : null,
      isAdmin() && !causes.length ? h('a', { class: 'btn', href: state.buildUrl('settings-cars') }, icon('settings'), 'Settings: Cars') : null));
  }

  // live: counts and attention follow the cars; the list reloads while only its first page is open
  // a 'fleet' event (car added, removed or renamed) runs within 300 ms even when a 'now' refresh waits
  // (heard from before the first load on: the stream sends a change once. A refresh waits for that load to be in)
  let pending = 0, fleetSeen = false;
  const refreshIn = (ms) => {
    pending = setTimeout(async () => {
      try { await loaded; } catch { return; }
      pending = 0;
      const fleet = fleetSeen; fleetSeen = false;
      // (an answer checked a moment ago may be from before the change: asked again)
      invalidate('fleet/');
      invalidate('cars?');
      try { await loadTop(fleet); } catch { /* the next event tries again */ }
      if (!ctx.alive()) return;
      // quiet: the rows stay on screen until the new first page is in (no grey blink every 10 s)
      if (fleet || table.rows().length <= FLEET_PAGE) table.reload(params(), { quiet: true });
    }, ms);
  };
  // looked at again after a pause (shared/api.js): what came meanwhile was heard by nobody, so all is read at once
  let paused = false;
  ctx.api.events((ev) => {
    if (!ctx.alive()) return;
    const isFleet = ev.type === 'fleet';
    if (pending && !(isFleet && !fleetSeen)) return;
    if (isFleet) { fleetSeen = true; clearTimeout(pending); }
    refreshIn(isFleet ? 300 : REFRESH_MS);
  }, { types: ['fleet', 'now'], onStatus: (s) => {
    if (s.state === 'paused') paused = true;
    if (s.state !== 'open' || !paused || !ctx.alive()) return;
    paused = false; fleetSeen = true;
    clearTimeout(pending);
    refreshIn(300);
  } });
  // opened again moments after it was left, or on answers read ahead: they may be the ones from then, and what changed in
  // between was sent while nobody listened here
  if (performance.now() - Math.max(leftAt, aheadAt) < KEPT_MS) refreshIn(REFRESH_MS);
  ctx.onCleanup(() => clearTimeout(pending));
  // (as its requests are cancelled: a live refresh cleans the old page up only once the new one is on screen, and the new
  // one has to know that a change the old one heard, and had not read yet, may be missing in what it reads)
  ctx.api.signal.addEventListener('abort', () => { leftAt = performance.now(); }, { once: true });

  const loaded = Promise.all([loadTop(), table.ready]);
  try { await loaded; } catch (e) { ctx.fail(e); return; }
  ctx.ready();
}
