// Charges (/cars/{car}/charges, or /charges?cars=all|ids for several cars): find charging sessions and
// understand charging habits and costs. One filter bar drives the list (GET .../charges, sorted and
// paged by the server, CSV) and its totals; the stats sections (GET .../charging-stats, /places and the
// per-car /dc-curve) follow the period, the cars, the places and the shortest charge; the fast-charging
// curve shows all of the car's DC sessions by default (the period's stand out), or the period's alone.
// AC or DC comes from the charge port's own signal; a session without one is Unknown, never DC. DC
// efficiency is added ÷ the energy used its import kept (the car's inlet reading, labelled imported) or
// the kWh its Supercharger invoice billed (labelled billed), when both are known, else unknown (the car
// does not see a fast charger's grid side), never a fake 100 %. Money
// is per currency and never added across currencies.
// Live: a charge that starts or ends ("rows" events) loads everything again.

import * as state from '../shared/state.js';
import { h, replace, setVars, cssVar, cover } from '../shared/dom.js';
import { downloadCsv, csvFilename, column } from '../shared/csv.js';
import { format, formatMoney, formatMoneyList, unitLabel, convert } from '../shared/units.js';
import { formatTime, formatDate, formatDuration, buckets, bucketKey, shownZone, getAccountZone, zoneOwner } from '../shared/time.js';
import { formatNumber } from '../shared/i18n.js';
import { icon } from '../core/icons.js';
import { spotText, costText, chargerLocation, chargePlace, CHARGER_TYPES, periodInWords } from '../core/fmt.js';
import { pageHead, panel, metric, csvButton } from '../core/page.js';
import { dataTable } from '../core/table.js';
import { emptyState } from '../core/states.js';
import { loadUPlot, mountPlot, timeAxis, valueAxis, colors, hexA } from '../core/chart.js';
import { createMap, mapFallback, boundsOf } from '../core/map.js';
import { nearNow } from '../shared/lazy.js';
import { placePopover } from '../core/popover.js';
import { isAdmin } from '../core/prefs.js';
import { flash } from '../core/flash.js';
import { setPrice, priceInForce } from '../shared/prices.js';

const PRICE_CLS = { btn: 'btn', primary: 'btn--primary', ghost: 'btn--ghost', input: 'input', select: 'select' };
import { rpx } from '../core/display.js';
import { srcTitle, sourceOptions, FILTER_WORDS } from '../core/source.js';
import { firstReads, chargeFilters, chargesBase, chargesQuery, chargeStatsQuery, chargePlacesRead, chargeFleetRead, notNegative, carsInView, carsWords, placesQuery, curveSpanOf, curveRead } from '../core/first-reads.js';
import { soldParts, soldToggle } from '../core/carswitch.js';
import { costSourceLabel, taxNoteWords } from '../shared/invoices.js';
import { seed, turned } from './provisional.js';
import { notLogged, NOT_LOGGED, NOT_LOGGED_GRID, windowCell, countText, costPart, chargesText } from './not-logged.js';
import { effWords, gridSummary, peakWord } from './charge-efficiency.js';

export const id = 'charges';
export const css = true;
// mount asks for the cars, then the list, then what the statistics need: the router sends prefetch()'s reads as it mounts
export const readsAhead = true;

const enc = encodeURIComponent;
const KIND = { ac: 'AC', dc: 'DC', unknown: 'Unknown' };
// a fast charge's grid energy where it was not measured: the kWh its Supercharger invoice billed
const INVOICE_GRID = 'Billed kWh, from the Supercharger invoice (a fast charger’s grid side is not measured)';
const invoiceGrid = (c) => h('span', { class: 'cell-text cell-num', title: INVOICE_GRID }, h('span', { class: 'main' }, format(c.energy_grid_kwh, 'energy')), h('span', { class: 'sub' }, 'invoice'));
// a DC charge's kept grid energy: its import's energy used (TeslaMate's, from the car's own charger power at the inlet)
const IMPORTED_GRID = 'Energy used as its import kept it: the car’s own reading at the inlet, not the fast charger’s grid side';
const importedGrid = (c) => h('span', { class: 'cell-text cell-num', title: IMPORTED_GRID }, h('span', { class: 'main' }, format(c.energy_grid_kwh, 'energy')), h('span', { class: 'sub' }, 'imported'));
// the kWh billed, entered with the charge's cost
const ENTERED_GRID = 'Billed kWh, as entered with the cost (the car did not measure the grid side)';
// a TeslaFi fast charge with no invoice: worked out from the charging power the car reported
const WORKED_GRID = 'Estimated from the charging power the car reported each minute; not the fast charger’s grid side';
const WORKED_AC = 'Estimated from the volts and amps, or the charging power, the car reported each minute';
const workedGrid = (c) => h('span', { class: 'cell-text cell-num', title: notLogged(c) ? NOT_LOGGED_GRID : c.kind === 'dc' ? WORKED_GRID : WORKED_AC }, h('span', { class: 'main' }, format(c.energy_grid_kwh, 'energy')), h('span', { class: 'sub' }, 'estimated'));
const enteredGrid = (c) => h('span', { class: 'cell-text cell-num', title: ENTERED_GRID }, h('span', { class: 'main' }, format(c.energy_grid_kwh, 'energy')), h('span', { class: 'sub' }, 'entered'));
const gridValue = (c) => (c.energy_grid_source === 'invoice' ? invoiceGrid(c) : c.energy_grid_source === 'typed' ? enteredGrid(c) : c.energy_grid_source === 'estimated' ? workedGrid(c) : c.energy_grid_source === 'imported' ? importedGrid(c) : null);
const KIND_HELP = {
  ac: 'AC: the car’s own charger turned mains power into DC. The grid energy is measured, so losses and efficiency are known.',
  dc: 'DC: a fast charger fed the pack directly. The car does not see its grid side: efficiency is added ÷ the energy used its import kept or the kWh billed (its invoice’s, or entered with the cost), when both are known.',
  unknown: 'Unknown: the charge port did not say AC or DC for this session (often imported history). It is never counted as DC.',
};
const COST_SOURCE = { tariff: 'place price', manual: 'typed by hand', free_supercharging: 'free Supercharging', teslamate: 'imported', tesla_invoice: 'Tesla invoice', teslafi: 'from TeslaFi', estimated: 'as your other charges here cost' };
const PLACE_KINDS = [['', 'Any kind of place'], ['home', 'Home'], ['work', 'Work'], ['charger', 'Public charger'], ['service', 'Service'], ['other', 'Other place'], ['none', 'Not a saved place']];
// device pixels per CSS pixel of a uPlot canvas
const pxr = (u) => (u.width ? u.ctx.canvas.width / u.width : globalThis.devicePixelRatio || 1);
// on a touch screen the first tap on a bar, dot or circle shows its figures and a second tap on the same one opens it
const tapAgain = () => { let last = null; return (e, key) => { if (e?.pointerType !== 'touch' || key === last) return true; last = key; return false; }; };
// a tap ends with a mouseleave in Chromium; ignore that one so a tapped cell keeps its readout
const keepTap = (el) => {
  let t = 0;
  el.addEventListener('pointerdown', (e) => { if (e.pointerType === 'touch') t = performance.now(); }, true);
  el.addEventListener('mouseleave', (e) => { if (performance.now() - t < 1000) e.stopImmediatePropagation(); }, true);
};
const iso = (ms) => (ms == null ? '' : new Date(ms).toISOString());
const pct = (v) => format(v, 'percent');
const placeLabel = (c) => chargerLocation(c?.place?.name || c?.label || c?.address?.short) || spotText(c) || '—';
const placeHref = (c) => (c?.place?.id ? state.buildUrl('places', { query: { place: c.place.id } })
  : c?.position?.lat != null ? state.buildUrl('places', { query: { lat: c.position.lat.toFixed(5), lon: c.position.lon.toFixed(5), new: 1 } }) : null);
// several currencies, one per line (never added together)
// with more than one currency each line names its currency code, since several share the $ sign
const stack = (items) => (items.length ? h('span', { class: 'money-stack' }, items.map(([t, cur]) => h('span', null, t, items.length > 1 && cur ? h('small', { class: 'cur' }, ` ${cur}`) : null))) : null);
const moneyStack = (list) => stack((list || []).filter((x) => x.amount != null).map((x) => [formatMoney(x.amount, x.currency), x.currency]));
const priceStack = (list) => stack((list || []).filter((x) => x.value != null).map((x) => [format({ amount: x.value, currency: x.currency }, 'price_energy'), x.currency]));

// a colour between two #rrggbb tokens
function mixHex(a, b, t) {
  const p = (c) => { const m = /^#([0-9a-f]{6})$/i.exec(String(c).trim()); return m ? parseInt(m[1], 16) : null; };
  const x = p(a), y = p(b);
  if (x == null || y == null) return t < 0.5 ? a : b;
  const ch = (n, s) => (n >> s) & 255;
  const m = (s) => Math.round(ch(x, s) + (ch(y, s) - ch(x, s)) * t);
  return `rgb(${m(16)}, ${m(8)}, ${m(0)})`;
}
// battery temperature to a colour: cold blue, mild teal, warm amber
const TEMP_STOPS = [10, 25, 40];
function tempColor(c, pal) {
  if (c == null) return pal.unknown;
  if (c <= TEMP_STOPS[0]) return pal.cold;
  if (c <= TEMP_STOPS[1]) return mixHex(pal.cold, pal.mild, (c - TEMP_STOPS[0]) / (TEMP_STOPS[1] - TEMP_STOPS[0]));
  if (c <= TEMP_STOPS[2]) return mixHex(pal.mild, pal.warm, (c - TEMP_STOPS[1]) / (TEMP_STOPS[2] - TEMP_STOPS[1]));
  return pal.warm;
}

// the car picker's all-time DC counts: asked at most this many cars at once
const DC_COUNTS_AT_ONCE = 4;
// (the filters of the address, the queries they make and the first reads are in core/first-reads.js)
export async function prefetch(ctx) {
  // (the chart library too: the places tables and the fast-charging curve wait for the chart drawn before them)
  await Promise.all([firstReads('charges', ctx), Promise.resolve().then(loadUPlot).catch(() => null)]);
}

export async function mount(ctx) {
  const { tz, period } = ctx;
  const fixedCar = ctx.car;
  const q = ctx.query;
  const now = () => ctx.api.now();

  // the places (for the place filter) are asked for together with the cars, not after them
  const placesP = chargePlacesRead(ctx).then((x) => x.items || [], () => []);

  /* ---------- which cars */
  // (for one car the page needs no list of cars; for several, a list that cannot be read is the page's error:
  // "no car yet" and bare ids would both be untrue)
  let fleet = [];
  try { fleet = (await chargeFleetRead(ctx)).items || []; } catch (e) { if (!fixedCar) { ctx.fail(e); return; } fleet = [fixedCar]; }
  if (!ctx.alive()) return;
  const carById = new Map(fleet.map((c) => [c.id, c]));
  if (fixedCar) carById.set(fixedCar.id, fixedCar);
  // (cars of the address that are not there, removed or hidden since, are left out: the server answers a
  // list that names one of them with 404)
  const view = fixedCar ? { chosen: [fixedCar.id], ids: [fixedCar.id], param: null } : carsInView(q.cars, fleet);
  const { chosen, ids: viewCars, param: carsParam } = view;
  const multi = !fixedCar;
  const carName = (cid) => carById.get(cid)?.name || cid;
  const carZone = (cid) => shownZone(carById.get(cid)?.time_zone || tz);
  const scopeName = fixedCar ? fixedCar.name : carsWords(view, fleet, formatNumber) || 'No car yet';
  const listPath = fixedCar ? `cars/${enc(fixedCar.id)}/charges` : 'charges';
  const statsPath = fixedCar ? `cars/${enc(fixedCar.id)}/charging-stats` : 'charging-stats';
  const fileBase = fixedCar ? fixedCar.name : scopeName;

  /* ---------- filters (in the address) */
  const f = chargeFilters(q);
  const base = () => chargesBase(ctx, carsParam);
  const listParams = () => chargesQuery(ctx, f, carsParam);
  const statsParams = () => chargeStatsQuery(ctx, f, carsParam);
  const queryOf = () => ({
    places: f.places || null, place_kind: f.place_kind || null, kind: f.kind || null, q: f.q || null, min_cost: f.min_cost || null,
    unpriced: f.min_cost && f.unpriced ? '1' : null, priced: f.priced || null, min_dur: f.min_dur || null, source: f.source || null, flags: f.flags || null,
  });

  const root = h('div', { class: 'charges-page', cover: ['shots.charges', 'shots.charging-stats'] });
  replace(ctx.view, root);
  if (multi && Array.isArray(chosen) && !viewCars.length) {
    root.append(pageHead({ title: 'Charges', sub: [period.label] }), panel({}, emptyState({ icon: 'bolt', title: fleet.length ? 'None of these cars is yours to see' : 'There is no car yet',
      text: fleet.length ? 'The cars in this address are unknown or hidden from your account. Pick other cars.' : 'There is no car on this server yet. A car appears when its CAN Bridge first uploads.',
      action: !fleet.length ? null : h('a', { class: 'btn', href: state.buildUrl('charges', { period: state.current().period, query: { ...queryOf(), cars: 'all' } }) }, 'Every car') })));
    ctx.ready();
    return;
  }

  // places for the place filter (the most visited first)
  const places = await placesP;
  if (!ctx.alive()) return;
  const twins = new Set(places.map((p) => p.name).filter((n, i, a) => a.indexOf(n) !== i));
  const placeSub = (p) => [p.counts?.charges != null ? chargesText(p.counts) : null,
    twins.has(p.name) && p.lat != null ? `${p.lat.toFixed(3)}, ${p.lon.toFixed(3)}` : null].filter(Boolean).join(' · ');

  /* ---------- a pick list in a popover (cars, places) */
  const pops = [];
  function pickList({ label, hint, items, selected, allText, noneText = allText, extra = null, onApply, instant = false, cover: cv, title }) {
    const sel = new Set(selected);
    let soldOpen = false;
    const text = h('span', { class: 'pick-text' });
    const btn = h('button', { class: 'btn pick-btn', type: 'button', 'aria-haspopup': 'dialog', 'aria-expanded': 'false', title, cover: cv },
      icon(label === 'Cars' ? 'car' : 'pin', 'ico--sm'), text, icon('chev-d', 'ico--sm'));
    const list = h('div', { class: 'pick-list', role: 'group', 'aria-label': label });
    const find = h('input', { class: 'input', type: 'search', placeholder: `Find ${label.toLowerCase()}`, 'aria-label': `Find ${label.toLowerCase()}` });
    const applyBtn = h('button', { class: 'btn btn--sm btn--primary', type: 'button' }, 'Show');
    const pop = h('div', { class: 'popover pick-pop', popover: 'auto', role: 'dialog', 'aria-label': label },
      h('p', { class: 'pick-hint' }, hint), items.length > 8 ? find : null, list,
      h('div', { class: 'pick-actions' },
        h('button', { class: 'btn btn--sm btn--ghost', type: 'button', onclick: () => { sel.clear(); paint(); if (instant) onApply([...sel]); } }, allText),
        extra ? h('button', { class: 'btn btn--sm btn--ghost', type: 'button', onclick: () => { pop.hidePopover(); extra.onApply(); } }, extra.text) : null,
        instant ? h('button', { class: 'btn btn--sm', type: 'button', onclick: () => pop.hidePopover() }, 'Done') : applyBtn));
    const paintText = () => {
      const names = items.filter((x) => sel.has(x.id)).map((x) => x.label);
      text.textContent = names.length ? (names.length > 2 ? `${formatNumber(names.length)} ${label.toLowerCase()}` : names.join(', ')) : noneText;
      btn.classList.toggle('is-on', names.length > 0);
    };
    const paint = () => {
      const needle = find.value.trim().toLowerCase();
      const shown = items.filter((x) => !needle || x.label.toLowerCase().includes(needle));
      // sold cars wait behind "Sold cars (n)" unless picked or searched for
      const { main, sold } = soldParts(shown, [...selected, ...sel], { search: !!needle });
      const row = (x) => h('label', { class: 'check' },
        h('input', { type: 'checkbox', checked: sel.has(x.id), onchange: (e) => { if (e.target.checked) sel.add(x.id); else sel.delete(x.id); paintText(); if (instant) onApply([...sel]); } }),
        h('span', null, x.label), x.sold ? h('span', { class: 'tag tag--plain' }, 'Sold') : null, x.sub ? h('span', { class: 'faint pick-sub' }, x.sub) : null);
      replace(list, shown.length ? [main.map(row), soldToggle(sold.length, soldOpen, () => { soldOpen = !soldOpen; paint(); }), soldOpen ? sold.map(row) : null]
        : h('p', { class: 'note' }, items.length ? `Nothing is called that.` : `There is nothing to pick yet.`));
      paintText();
    };
    find.addEventListener('input', paint);
    applyBtn.addEventListener('click', () => { pop.hidePopover(); onApply([...sel]); });
    btn.addEventListener('click', () => {
      if (pop.matches(':popover-open')) { pop.hidePopover(); return; }
      pop.showPopover(); placePopover(pop, btn, { align: 'start' });
    });
    pop.addEventListener('toggle', (e) => btn.setAttribute('aria-expanded', String(e.newState === 'open')));
    paint();
    pops.push(pop);
    btn.clearPicks = () => { sel.clear(); find.value = ''; paint(); };
    return btn;
  }
  ctx.onCleanup(() => { for (const p of pops) { if (p.matches(':popover-open')) p.hidePopover(); p.remove(); } });

  // cars: one opens /cars/{car}/charges, several or all open /charges?cars=
  const goCars = (ids) => {
    const period0 = state.current().period;
    const query = queryOf();
    const all = !ids.length || (fleet.length > 1 && ids.length === fleet.length);
    ctx.navigate(ids.length === 1 ? state.buildUrl('charges', { car: ids[0], period: period0, query })
      : state.buildUrl('charges', { period: period0, query: { ...query, cars: !ids.length ? 'current' : all ? 'all' : ids.join(',') } }));
  };
  const anySold = fleet.some((c) => state.isSold(c));
  const carBtn = pickList({
    noneText: chosen === 'all' && anySold ? 'Every car, sold too' : 'Every car',
    extra: anySold ? { text: 'Sold ones too', onApply: () => goCars(fleet.map((c) => c.id)) } : null,
    label: 'Cars', allText: 'Every car', items: fleet.map((c) => ({ id: c.id, label: c.name, sold: state.isSold(c), sub: [c.model, c.year].filter(Boolean).join(' · ') })),
    selected: Array.isArray(chosen) ? viewCars : [], onApply: goCars, cover: ['charges.filter.car', 'cs.filter.car'],
    hint: 'Tick one car, several, or none for every car not sold. Every figure, chart and list on this page then covers the cars you picked, in one view.',
    title: 'Which cars this page covers',
  });
  const placeBtn = pickList({
    label: 'Places', allText: 'Any place', items: [...places.map((p) => ({ id: p.id, label: p.name, sub: placeSub(p) })),
      // (a chosen one beyond the page of places read, or removed since: its filter is on, so it is in the list)
      ...(f.places ? f.places.split(',') : []).filter((x) => !places.some((p) => p.id === x)).map((x) => ({ id: x, label: 'The place in the link', sub: 'Not among the most visited ones listed here' }))],
    selected: f.places ? f.places.split(',') : [], instant: true, onApply: (ids) => { f.places = ids.join(','); apply(true); },
    cover: ['charges.filter.geofence', 'cs.filter.geofence'],
    hint: 'Keep only charges at the ticked saved places. A charge belongs to the place whose circle holds it (the nearest centre wins). This also narrows the statistics below.',
    title: 'Charges at saved places only',
  });

  const kindSel = h('select', { class: 'select', 'aria-label': 'Kind of place' }, PLACE_KINDS.map(([v, l]) => h('option', { value: v, selected: f.place_kind === v }, l)));
  const kindSeg = h('span', { class: 'seg', role: 'group', 'aria-label': 'AC or DC', cover: 'charges.filter.charge_type' },
    [['', 'AC and DC'], ['ac', 'AC'], ['dc', 'DC'], ['unknown', 'Unknown']].map(([v, l]) => h('button', {
      class: 'seg-btn', type: 'button', 'aria-pressed': String(f.kind === v), title: v ? KIND_HELP[v] : 'Every charge',
      onclick: (e) => { f.kind = v; for (const b of kindSeg.children) b.setAttribute('aria-pressed', String(b === e.currentTarget)); apply(true); },
    }, l)));
  const textIn = h('input', { class: 'input', type: 'search', value: f.q, placeholder: 'Place or address', 'aria-label': 'Text in the place or address',
    title: 'Keeps charges whose saved place name, address or town contains this text.' });
  const costIn = h('input', { class: 'input input--sm', type: 'number', min: '0', step: '0.01', value: f.min_cost, 'aria-label': 'Lowest cost' });
  // ("or without a price" is of an older address with a lowest cost: offered only there)
  const orNone = !f.priced && f.unpriced && f.min_cost !== '';
  const priceSel = h('select', { class: 'select', 'aria-label': 'Price' }, [['', 'Any price'], ['no', 'Without a price'], ['yes', 'With a price'], ...(orNone ? [['or-none', 'Or without a price']] : [])]
    .map(([v, l]) => h('option', { value: v, selected: (f.priced || (orNone ? 'or-none' : '')) === v }, l)));
  // (a charge without a price has no lowest cost)
  const paintCostIn = () => { costIn.disabled = priceSel.value === 'no'; if (costIn.disabled) costIn.value = ''; };
  paintCostIn();
  priceSel.addEventListener('change', paintCostIn);
  const durIn = h('input', { class: 'input input--sm', type: 'number', min: '0', step: '1', value: f.min_dur, 'aria-label': 'Shortest charging time (minutes)' });
  const sourceSel = h('select', { class: 'select', 'aria-label': 'Source' }, sourceOptions(f.source).map(([v, l]) => h('option', { value: v, selected: f.source === v }, l)));
  const flagSel = h('select', { class: 'select', 'aria-label': 'Missing data' }, [['', 'Every charge'], ['gap', 'With missing data'], ['in_progress', 'Under way'], ['gap,in_progress', 'Missing data or under way']].map(([v, l]) => h('option', { value: v, selected: f.flags === v }, l)));

  let timer = 0;
  function apply(nowNow = false) {
    clearTimeout(timer);
    timer = setTimeout(() => {
      Object.assign(f, { place_kind: kindSel.value, q: textIn.value.trim(), min_cost: notNegative(costIn.value), priced: ['yes', 'no'].includes(priceSel.value) ? priceSel.value : '', unpriced: priceSel.value === 'or-none', min_dur: notNegative(durIn.value), source: sourceSel.value, flags: flagSel.value });
      ctx.setQuery(queryOf());
      paintFilters();
      table.reload(listParams(), { asked: true });
      loadStats();
    }, nowNow ? 0 : 350);
  }
  ctx.onCleanup(() => clearTimeout(timer));
  for (const el of [kindSel, sourceSel, flagSel, priceSel]) el.addEventListener('change', () => apply(true));
  for (const el of [textIn, costIn, durIn]) el.addEventListener('input', () => apply());

  // every filter of the page off, in its field and in the address (the cars and the period stay)
  function clearFilters() {
    placeBtn.clearPicks();
    f.places = ''; f.kind = '';
    for (const b of kindSeg.children) b.setAttribute('aria-pressed', String(b === kindSeg.firstElementChild));
    for (const el of [kindSel, textIn, costIn, priceSel, durIn, sourceSel, flagSel]) el.value = '';
    paintCostIn();
    apply(true);
  }
  const clearButton = () => h('button', { class: 'btn btn--sm', type: 'button', onclick: clearFilters }, icon('reset', 'ico--sm'), 'Clear filters');
  const clearBtn = clearButton();
  const textBox = h('label', { class: 'field field--search', cover: 'charges.filter.location' }, icon('search'), textIn);
  const costBox = h('span', { class: 'filter', cover: 'charges.filter.min_cost' },
    h('label', { class: 'filter' }, h('span', null, 'Cost at least'), costIn, h('span', { class: 'faint' }, 'in its currency')), priceSel);
  const durBox = h('label', { class: 'filter', cover: ['charges.filter.min_duration', 'cs.filter.min_duration'], title: 'Charging time only; waiting while plugged in does not count. This also applies to the statistics below.' },
    h('span', null, 'Charging at least'), durIn, h('span', { class: 'faint' }, 'min'));
  // the filters used less often: in the bar on a wide screen, folded into "More filters" on a phone
  const moreCount = h('span', { class: 'chg-more-count' });
  const moreBody = h('div', { class: 'chg-more-body' });
  const moreBox = h('details', { class: 'chg-more' }, h('summary', { class: 'btn chg-more-sum' }, 'More filters', moreCount, icon('chev-d', 'ico--sm chg-more-chev')), moreBody);
  const filters = h('div', { class: 'filter-bar' });
  const tail = h('span', { class: 'filter-tail' });
  let folded = null;
  const layoutFilters = () => {
    const phone = !!document.documentElement.dataset.phone;
    if (phone === folded) return;
    folded = phone;
    if (phone) {
      tail.remove();
      moreBody.append(kindSel, costBox, durBox, sourceSel, flagSel);
      filters.append(carBtn, placeBtn, kindSeg, textBox, moreBox, clearBtn);
    } else {
      moreBox.remove();
      tail.append(sourceSel, flagSel, clearBtn);
      filters.append(carBtn, placeBtn, kindSel, kindSeg, textBox, costBox, durBox, tail);
    }
  };
  // how many of the folded filters are on, shown on the closed "More filters"
  function paintFilters() {
    const n = [f.place_kind, f.min_cost, f.priced, f.min_dur, f.source, f.flags].filter(Boolean).length;
    moreCount.textContent = n ? `· ${formatNumber(n)} on` : '';
    clearBtn.hidden = !n && !f.places && !f.kind && !f.q;
  }
  layoutFilters(); paintFilters();
  const phoneWatch = new MutationObserver(layoutFilters);
  phoneWatch.observe(document.documentElement, { attributes: true, attributeFilter: ['data-phone'] });
  ctx.onCleanup(() => phoneWatch.disconnect());
  function activeFilters() {
    const names = f.places ? f.places.split(',').map((x) => places.find((p) => p.id === x)?.name || 'the place in the link') : [];
    const kindOfPlace = PLACE_KINDS.find(([v]) => v === f.place_kind)?.[1] || f.place_kind;
    return [
      names.length && `${names.length === 1 ? 'place' : 'places'} ${names.join(', ')}`,
      f.place_kind && `kind of place: ${kindOfPlace}`,
      f.kind && `type ${KIND[f.kind] || f.kind}`,
      f.q && `text "${f.q}"`,
      f.min_cost && `cost at least ${formatNumber(+f.min_cost, { maximumFractionDigits: 2 })}${f.unpriced ? ', or without a price' : ''}`,
      f.priced && (f.priced === 'yes' ? 'with a price' : 'without a price'),
      f.min_dur && `charging at least ${formatNumber(+f.min_dur)} min`,
      f.source && (FILTER_WORDS[f.source] || f.source),
      f.flags && ({ gap: 'with missing data', in_progress: 'under way', 'gap,in_progress': 'missing data or under way' }[f.flags] || f.flags),
    ].filter(Boolean);
  }
  // the listed charges without a price, as a list of their own
  const unpricedText = (k) => {
    const text = `${formatNumber(k)} without a price`;
    return !k || f.priced === 'no' ? text : h('a', { class: 'link', title: 'List the charges without a price', href: state.buildUrl('charges', {
      car: fixedCar?.id ?? null, period: state.current().period, query: { ...queryOf(), cars: fixedCar ? null : q.cars || null, min_cost: null, unpriced: null, priced: 'no' } }) }, text);
  };

  /* ---------- summary tiles (the list's totals) */
  const summary = h('section', { class: 'panel charges-summary', 'aria-label': 'Totals of the listed charges' });
  const paintSummary = (t, failed = false) => {
    if (failed) { // the list could not be loaded: its totals are not known, which is not 0 sessions
      const gone = (label, cv = null) => metric(label, null, null, { cover: cv, why: 'Could not be loaded', explain: 'the list could not be loaded' });
      replace(summary, h('div', { class: 'charges-metrics' }, gone('Sessions'), gone('Energy added', 'charges.stat.energy_added'), gone('From the grid', 'charges.stat.energy_used'),
        gone('Cost', 'charges.stat.cost'), gone('Average charging time', 'charges.stat.avg_duration')));
      return;
    }
    t = t || {};
    const n = t.count ?? 0;
    const none = !n;
    const priced = n - (t.unpriced ?? 0);
    const sess = (k) => `${formatNumber(k)} ${k === 1 ? 'session' : 'sessions'}`;
    replace(summary, h('div', { class: 'charges-metrics' },
      metric('Sessions', n, 'count', { explain: none ? 'match the filters' : [`${formatNumber(priced)} priced, `, unpricedText(t.unpriced ?? 0), t.charges_not_logged ? `; ${countText(t.charges_not_logged)}` : null] }),
      metric('Energy added', none ? null : t.energy_added_kwh, 'energy', { cover: 'charges.stat.energy_added', why: 'No charge matches', explain: `into the pack, over ${sess(n)}` }),
      metric('From the grid', none || !t.energy_grid_known ? null : t.energy_grid_kwh, 'energy', {
        cover: 'charges.stat.energy_used', why: none ? 'No charge matches' : 'No charge with a meter reading or a billed kWh',
        explain: none ? 'measured' : gridSummary(t, n, sess, formatNumber) + `${t.dc_inlet_kwh ? `; DC at the inlet ${format(t.dc_inlet_kwh, 'energy')}` : ''}`,
      }),
      metric('Cost', none ? null : moneyStack(t.cost_by_currency), null, {
        cover: 'charges.stat.cost', why: none ? 'No charge matches' : 'No charge has a price',
        explain: none ? null : `${(t.cost_by_currency || []).length > 1 ? 'per currency, never added across; ' : ''}${[`${formatNumber(priced)} of ${sess(n)} priced`, costPart(t.cost_not_logged_by_currency)].filter(Boolean).join('; ')}`,
      }),
      metric('Average charging time', none ? null : t.avg_duration_ms, 'duration', { cover: 'charges.stat.avg_duration', why: none ? 'No charge matches' : 'Not known', explain: `per ${t.charges_not_logged ? 'logged ' : ''}session, time actually charging (not plugged-in waiting)` })));
  };

  /* ---------- the session list */
  // the pill alone; the fast charger's name and class in its title
  const chargerName = (c) => (c.fast_charger ? [c.fast_charger.type === 'supercharger' ? 'Supercharger' : c.fast_charger.brand || 'Fast charger', c.fast_charger.class].filter(Boolean).join(' ') : '');
  // a kind no input said, told from the charge's power, place or phases: "AC (inferred)", the reason in its title
  const kindWord = (c) => `${KIND[c.kind] || 'Unknown'}${c.kind && c.kind_inferred ? ' (inferred)' : ''}`;
  const kindCell = (c) => h('span', { class: ['kind-pill', `kind-pill--${c.kind || 'unknown'}`], title: notLogged(c) ? (KIND[c.kind] && c.kind !== 'unknown' ? 'As your other charges here' : 'Not logged, so it is not known whether it was AC or DC') : [chargerName(c), c.kind_inferred ? c.kind_note : KIND_HELP[c.kind || 'unknown']].filter(Boolean).join('. ') }, kindWord(c));
  // the cost, its price per kWh under it; unpriced is a quiet "—" (the edit pen shows on hover or focus only)
  const costCell = (c) => {
    // a charge under way the history has no row of yet: no cost to show or set yet
    if (c.flags?.provisional) return h('span', { class: 'faint', title: 'Under way: its cost is worked out once the car’s logs are worked on' }, '—');
    const edit = state.buildUrl('charge', { car: c.car, charge: c.id, query: { edit: 'cost' } });
    const txt = costText(c);
    // the hover title names where the cost came from (Place price, From Tesla invoice, ...)
    const from = c.cost ? costSourceLabel(c.cost.source) : '';
    const why = c.cost ? from || `Cost: ${COST_SOURCE[c.cost.source] || c.cost.source}` : notLogged(c) ? 'No cost: there is none to go by for this estimated charge' : c.place ? 'No price: the place has no price' : 'No price: not a saved place';
    const ppk = c.cost?.amount && c.price_per_kwh?.value != null
      ? `${format({ amount: c.price_per_kwh.value, currency: c.cost.currency }, 'price_energy')}` : '';
    const BASIS = { grid: ', per kWh of grid energy', billed: ', the invoice’s rate per kWh billed', billed_with_tax: ', the invoice’s rate per kWh billed, tax included', billed_total: ', worked out: the invoice total over the kWh billed', pack: ', per kWh added' };
    // (an entered cost is over the kWh billed as entered with it, never an invoice's)
    const basis = c.price_per_kwh?.value == null ? '' : c.cost?.source === 'manual' && c.price_per_kwh.basis.startsWith('billed') ? ', per kWh billed, as entered' : BASIS[c.price_per_kwh.basis] || BASIS.pack;
    // an invoice's cost with its tax, or before tax (its PDF not read)
    const tax = c.cost?.tax != null ? '; tax included' : c.cost?.tax_note ? `; before tax (${taxNoteWords(c.cost.tax_note)})` : '';
    return h('span', { class: 'cell-text cell-num', title: why + basis + tax, cover: 'inv.charges.cost-source' },
      isAdmin() ? h('a', { class: ['main', 'cost-link', !c.cost && 'is-missing'], href: edit, title: c.cost ? `${from ? `${from}. ` : ''}Change the cost of this charge` : 'Set a cost for this charge', 'aria-label': c.cost ? `${txt}, change the cost` : 'No price, set a cost' }, txt, icon('settings', 'ico--sm cost-pen'))
        : h('span', { class: ['main', !c.cost && 'faint'] }, txt),
      ppk ? h('span', { class: 'sub' }, ppk) : null);
  };
  // the kind of charger, as a tag; an admin's opens the charge's page where it is changed
  const chargerTag = (c) => {
    const word = CHARGER_TYPES[c.charger_type];
    if (!word) return h('span', { class: 'faint' }, '—');
    const cls = ['charger-tag', `charger-tag--${c.charger_type}`];
    const how = c.charger_type_set ? 'set by hand' : 'worked out automatically';
    return isAdmin() && !c.flags?.provisional && !notLogged(c)
      ? h('a', { class: cls, href: state.buildUrl('charge', { car: c.car, charge: c.id, query: { edit: 'charger' } }), title: `${word} (${how}). Change it`, 'aria-label': `${word}, change the kind of charger` }, word)
      : h('span', { class: cls, title: how }, word);
  };
  const effCell = (c) => {
    // a DC charge's says what it is over: the energy used its import kept, or the kWh its invoice billed
    const w = effWords(c);
    if (w.pct != null) {
      const bar = h('span', { class: 'eff-bar' }, h('i'));
      setVars(bar, { '--w': `${Math.max(4, Math.min(100, w.pct)).toFixed(1)}%` });
      return h('span', { class: 'eff', title: `${w.title}. ${c.losses_kwh != null ? `Lost: ${format(c.losses_kwh, 'energy')}` : ''}` }, bar,
        h('span', { class: 'eff-val' }, pct(w.pct), w.word ? h('small', { class: 'faint' }, ` ${w.word}`) : null));
    }
    return h('span', { class: 'faint nowrap', title: w.title }, w.text);
  };
  const columns = [
    multi ? { key: 'car', label: 'Car', cls: 'col-car', render: (c) => h('span', { class: 'car-name', title: carName(c.car) }, carName(c.car)), csv: (c) => carName(c.car) } : null,
    { key: 'start', label: 'Start', cls: 'col-start', sort: 'start', firstDir: 'desc', cover: ['charges.table.date', 'charges.link.view_details', 'charges.table.odometer'], title: 'Start, then end; the odometer in the date’s title', render: (c) => (notLogged(c) ? windowCell(c, shownZone(c.time_zone || tz), ctx.api.now(), state.buildUrl('charge', { car: c.car, charge: c.id })) : h('span', { class: 'cell-text' },
      // a charge under way the history has no row of yet (flags.provisional) has no page to open yet
      c.flags?.provisional ? h('span', { class: 'main', title: 'Under way: its page opens once the car’s logs are worked on' }, `${formatDate(c.start_ms, shownZone(c.time_zone || tz), { year: 'auto', now: ctx.api.now() })}, ${formatTime(c.start_ms, shownZone(c.time_zone || tz))}`)
        : h('a', { class: 'main', href: state.buildUrl('charge', { car: c.car, charge: c.id }), title: c.odometer_km != null ? `Odometer ${format(c.odometer_km, 'odometer')}` : null }, `${formatDate(c.start_ms, shownZone(c.time_zone || tz), { year: 'auto', now: ctx.api.now() })}, ${formatTime(c.start_ms, shownZone(c.time_zone || tz))}`),
      h('span', { class: 'sub start-sub' }, c.end_ms ? `to ${formatTime(c.end_ms, shownZone(c.time_zone || tz))}` : h('span', { class: 'tag tag--live' }, 'charging now'),
        c.has_gaps ? h('span', { class: 'flag-ico', title: `Data missing for ${formatDuration(c.flags?.gap_ms || 0)} inside this charge` }, icon('warn', 'ico--sm')) : null))),
      csv: (c) => iso(c.start_ms) },
    { key: 'charger', label: 'Charger', cls: 'col-charger', title: 'The kind of charger: from the invoice, the saved place or the name, or as set on the charge’s page', render: (c) => chargerTag(c), csv: (c) => CHARGER_TYPES[c.charger_type] || '' },
    { key: 'place', label: 'Place', cls: 'col-place col-grow', cover: ['charges.table.location', 'charges.link.geofence'], render: (c) => {
      const href = placeHref(c);
      return h('span', { class: 'cell-text' },
        href ? h('a', { class: 'main place-link', href, title: c.place ? `Edit the place ${c.place.name}` : `${placeLabel(c)}: save this spot as a place` }, h('span', { class: 'two-lines' }, chargePlace(placeLabel(c), c))) : h('span', { class: 'main', title: placeLabel(c) }, h('span', { class: 'two-lines' }, chargePlace(placeLabel(c), c))),
        c.place && c.address?.short && chargerLocation(c.address.short) !== placeLabel(c) ? h('span', { class: 'sub', title: c.address.short }, h('span', { class: 'two-lines' }, chargerLocation(c.address.short))) : null,
        // a narrow table and a phone's card have no Charger column: the tag goes beside or under the place
        h('span', { class: 'sub place-charger' }, chargerTag(c)));
    }, csv: (c) => placeLabel(c) },
    { key: 'kind', label: 'Type', cls: 'col-kind', cover: 'charges.table.type', title: 'From the charge port’s own signal, else inferred from the charge’s power, place or phases (marked inferred, why in the pill’s title); a fast charger’s name in the pill’s title', render: kindCell, csv: kindWord },
    { key: 'duration', label: 'Charging', num: true, sort: 'duration', cover: 'charges.table.duration', title: 'Time charging; the time plugged in in each value’s title', render: (c) => h('span', { class: 'cell-text cell-num', title: c.plugged_ms != null ? `Plugged in ${formatDuration(c.plugged_ms)}` : null },
      h('span', { class: 'main' }, formatDuration(c.charging_ms)),
      // a narrow table has no Type column: the pill goes under the time, on a phone's card with the average power
      h('span', { class: 'sub dur-kind' }, kindCell(c), c.power_avg_kw != null ? h('span', { class: 'kind-power', title: peakWord(c, format) || null }, format(c.power_avg_kw, 'power')) : null)),
      csv: (c) => (c.charging_ms == null ? null : Math.round(c.charging_ms / 60000)) },
    { key: 'added', label: 'Added', num: true, sort: 'energy', cover: ['charges.table.energy_added', 'charges.table.range_added', 'charges.table.charge_rate'], title: 'Energy into the pack, then the range as the car shows it (rated) that it added', render: (c) => h('span', { class: 'cell-text cell-num', title: c.range_per_hour_km != null ? `${format(c.range_per_hour_km, 'range_rate')} while charging` : null },
      h('span', { class: 'main', title: c.energy_note }, format(c.energy_added_kwh, 'energy')), c.range_added_km != null ? h('span', { class: 'sub added-range' }, `+${format(c.range_added_km, 'range')}`) : null,
      // a narrow table has no Battery column: the levels take the range's line
      h('span', { class: 'sub added-soc' }, `${pct(c.start_soc_pct)} → ${pct(c.end_soc_pct)}`)),
      csv: column('Energy added', 'energy_added_kwh', 'energy') },
    { key: 'grid', label: 'From grid', cls: 'col-grid', num: true, cover: 'charges.table.energy_used', title: 'AC: measured at the car’s charger input. DC: the kWh its Supercharger invoice billed or entered with its cost, or the energy used its import kept (marked so), else what the charger delivered at the inlet.', render: (c) => (gridValue(c) || (c.energy_grid_kwh != null ? format(c.energy_grid_kwh, 'energy')
      : c.dc_inlet_kwh != null ? h('span', { class: 'cell-text cell-num', title: 'Not measured: a fast charger’s grid side is unknown. This is what the charger delivered at the car’s inlet.' }, h('span', { class: 'main faint' }, format(c.dc_inlet_kwh, 'energy')), h('span', { class: 'sub' }, 'at the inlet')) : h('span', { class: 'faint', title: c.energy_grid_note }, '—'))),
      csv: column('Energy from grid', 'energy_grid_kwh', 'energy') },
    { key: 'eff', label: 'Efficiency', cls: 'col-eff', num: true, cover: 'charges.table.efficiency', title: 'Energy into the pack over energy from the grid. DC: added ÷ the energy used its import kept or the kWh billed, when both are known', render: effCell, csv: (c) => c.efficiency_pct },
    { key: 'cost', label: 'Cost', num: true, cls: 'col-cost', sort: 'cost', cover: ['charges.table.cost', 'charges.link.set_cost', 'charges.table.cost_per_kwh'], title: 'The cost, then its price per kWh: of the grid energy (AC) or of the energy added (DC)', render: costCell, csv: (c) => (c.cost ? `${c.cost.amount} ${c.cost.currency}` : '') },
    { key: 'power', label: 'Power', num: true, cls: 'col-power', sort: 'power_max', cover: 'charges.table.avg_power', title: 'Average while charging (waiting time left out); the peak in each value’s title', render: (c) => h('span', { class: 'nowrap', title: [c.power_avg_kw == null ? c.power_avg_note : null, peakWord(c, format)].filter(Boolean).join('. ') || null }, format(c.power_avg_kw, 'power')),
      csv: column('Average power', 'power_avg_kw', 'power') },
    { key: 'soc', label: 'Battery', cls: 'col-soc', sort: 'end_soc', cover: ['charges.table.start_soc', 'charges.table.end_soc', 'charges.table.temp'], title: 'Battery level at the start and the end; the temperatures in each value’s title', render: (c) => {
      const bar = h('span', { class: 'soc-bar', 'aria-hidden': 'true' }, h('i'));
      setVars(bar, { '--a': `${Math.max(0, Math.min(100, c.start_soc_pct ?? 0))}%`, '--b': `${Math.max(0, Math.min(100, c.end_soc_pct ?? c.start_soc_pct ?? 0))}%` });
      const temps = [c.outside_avg_c != null ? `outside ${format(c.outside_avg_c, 'temperature')}` : null, c.battery_avg_c != null ? `battery ${format(c.battery_avg_c, 'temperature')}` : null].filter(Boolean).join(', ');
      return h('span', { class: 'soc-cell', title: temps ? `Average temperatures: ${temps}` : null }, bar, h('span', { class: 'nowrap' }, `${pct(c.start_soc_pct)} → ${pct(c.end_soc_pct)}`));
    }, csv: (c) => `${c.start_soc_pct ?? ''} -> ${c.end_soc_pct ?? ''}` },
  ].filter(Boolean);
  const table = dataTable(ctx, {
    title: 'Charging sessions', icon: 'bolt', path: listPath, params: listParams(), limit: 25, columns, sort: { key: 'start', dir: 'desc' }, csvName: 'charges', cls: 'charges-table',
    cover: 'charges.table', noteCover: 'charges.text.list_help',
    note: 'The totals above count exactly the listed charges. Open a row for its curve, cost and where its data came from.',
    noteMore: 'Narrow the list with the period, cars, places, AC or DC, text, a lowest cost and a shortest charging time. Charging time leaves out time plugged in but not charging, so average power is not diluted. Energy added is measured at the pack (estimated for a charge with Tesla API data alone, or imported); open a row to see where its data came from. DC efficiency is added ÷ the energy used its import kept (the car’s own inlet reading, marked “imported”) or the kWh its Supercharger invoice billed (marked “billed”) or entered with its cost (marked “entered”), when both are known; a TeslaFi fast charge with none of these has it over the charging power the car reported (marked “estimated”). The CSV says where each grid figure came from (energy_grid_source: measured, imported, invoice, typed or estimated) and what each efficiency is over (efficiency_basis: car, imported, billed, typed or estimated). A charge marked “Estimated” was logged by no input: it is worked out from how far the battery rose while the car stood still, and its two times are the window it happened in. The CSV has every figure, also the temperatures and the odometer.',
    rowTitle: srcTitle,
    rowHref: (c) => (c.flags?.provisional ? null : state.buildUrl('charge', { car: c.car, charge: c.id })),
    onPage: (pg) => { if (pg.totals) paintSummary(pg.totals); },
    onError: () => paintSummary(null, true),
    empty: () => {
      const active = activeFilters();
      return emptyState({ icon: 'bolt', title: 'No charges', action: active.length ? clearButton() : null,
        text: active.length ? `No charge in ${periodInWords(period)} passes every filter that is on: ${active.join('; ')}.` : !viewCars.length ? 'There is no car on this server yet. A car appears when its CAN Bridge first uploads.' : `${scopeName} did not charge in this period. Pick a longer period.` });
    },
  });

  /* ---------- charges with missing data */
  const incomplete = dataTable(ctx, {
    title: 'Charges with missing data', icon: 'warn', path: listPath, params: { ...base(), flags: 'gap,in_progress' }, limit: 20, csvName: 'charges-missing-data', cls: 'missing-table',
    noteCover: 'charges.text.incomplete_help',
    note: 'Charges that overlap a gap in the logs (no log, dropped frames, a log that failed its check) or that are still under way. Their figures cover what was recorded. Late logs fill them in by themselves; an admin can rebuild the period from the stored logs. Nothing needs repairing by hand.',
    cover: 'charges.incomplete.table',
    side: isAdmin() ? h('button', { class: 'btn btn--sm', type: 'button', onclick: rebuild, title: 'Read the stored logs again for this period and rebuild charges, drives, states and stops' }, icon('reset', 'ico--sm'), 'Rebuild the period') : null,
    columns: [
      multi ? { key: 'car', label: 'Car', render: (c) => carName(c.car), csv: (c) => carName(c.car) } : null,
      // (the start opens the charge; its number is in the CSV)
      { key: 'start', label: 'Start', cover: ['charges.incomplete.col.id', 'charges.incomplete.col.start_date'], render: (c) => { const z = shownZone(c.time_zone || tz); const t = `${formatDate(c.start_ms, z, { year: 'auto', now: ctx.api.now() })}, ${formatTime(c.start_ms, z)}`; return c.flags?.provisional ? h('span', { class: 'main' }, t) : h('a', { class: 'main', href: state.buildUrl('charge', { car: c.car, charge: c.id }), title: 'Open this charge' }, t); }, csv: (c) => iso(c.start_ms) },
      { key: 'end', label: 'Last recorded', cover: 'charges.incomplete.col.end_date', render: (c) => (c.end_ms ? formatTime(c.end_ms, shownZone(c.time_zone || tz)) : 'still going'), csv: (c) => iso(c.end_ms) },
      { key: 'why', label: 'What is missing', render: (c) => (c.flags?.in_progress || c.end_ms == null ? 'Under way; it ends when the next logs arrive' : `No data for ${formatDuration(c.flags?.gap_ms || 0)} inside it; open it to see where`) },
      { key: 'added', label: 'Added', num: true, cover: 'charges.incomplete.col.energy_added', render: (c) => format(c.energy_added_kwh, 'energy'), csv: column('Energy added', 'energy_added_kwh', 'energy') },
      { key: 'grid', label: 'From grid', num: true, cover: 'charges.incomplete.col.energy_used', render: (c) => gridValue(c) || (c.energy_grid_kwh != null ? format(c.energy_grid_kwh, 'energy') : h('span', { class: 'faint', title: c.energy_grid_note }, c.kind === 'dc' && !c.energy_grid_note ? 'not measured (DC)' : '—')), csv: column('Energy from grid', 'energy_grid_kwh', 'energy') },
      { key: 'soc_a', label: 'Start %', num: true, cover: 'charges.incomplete.col.start_soc', render: (c) => pct(c.start_soc_pct), csv: (c) => c.start_soc_pct },
      { key: 'soc_b', label: 'End %', num: true, cover: 'charges.incomplete.col.end_soc', render: (c) => pct(c.end_soc_pct), csv: (c) => c.end_soc_pct },
      { key: 'duration', label: 'Charging', num: true, cover: 'charges.incomplete.col.duration', render: (c) => formatDuration(c.charging_ms), csv: (c) => (c.charging_ms == null ? null : Math.round(c.charging_ms / 60000)) },
    ].filter(Boolean),
    empty: () => emptyState({ icon: 'check', title: 'No charge is missing data', text: 'Every charge in this period has all its data, and none is under way.' }),
  });
  // each car is asked on its own: one that cannot be rebuilt does not stop the others. A long rebuild goes on after its
  // answer (status "running"), and after one that never came (a timeout): the page follows it by the car's health and
  // loads again when it is over
  let rebuilding = false;
  async function rebuild(e) {
    if (rebuilding) return;
    rebuilding = true;
    const btn = e.currentTarget;
    btn.disabled = true;
    try {
      // (every row of the list, not only those shown so far: a car further down has charges to mend too)
      const ids = fixedCar ? [fixedCar.id]
        : [...new Set((await ctx.api.list(listPath, { ...base(), flags: 'gap,in_progress' }, { limit: 500 }).all({ max: 5000 })).map((c) => c.car))];
      if (!ctx.alive()) return;
      if (!ids.length) { flash('No charge in this period is missing data, so there is nothing to rebuild.', { kind: 'info' }); return; }
      let logs = 0, done = 0;
      const running = [], failed = [], stopped = [];
      for (const cid of ids) {
        try {
          const r = await ctx.api.post(`cars/${enc(cid)}/rebuild`, ctx.params);
          if (r?.status === 'running') running.push(cid);
          else if (r?.status === 'cancelled') stopped.push(cid);
          else { done += 1; logs += r?.logs_read ?? 0; }
        } catch (err) {
          if (err.name === 'AbortError') continue; // (the page was left, and a note said why; the other cars are asked)
          if (err.code === 'timeout') running.push(cid); else failed.push(`${carName(cid)}: ${err.message}`);
        }
      }
      if (!ctx.alive()) return;
      if (failed.length) flash(`Could not rebuild ${failed.join('; ')}`, { kind: 'error' });
      if (stopped.length) flash(`Cancelled before it was done: ${stopped.map(carName).join(', ')}.`, { kind: 'info' });
      if (running.length) {
        flash(`The rebuild${multi ? ` of ${running.map(carName).join(', ')}` : ''} takes a while and goes on by itself. This page loads again when it is done.`, { kind: 'info' });
        for (const cid of running) if (!await rebuildOver(cid)) return;
        flash('The rebuild is over; the charges were loaded again.');
      } else if (done) flash(`Rebuilt from ${formatNumber(logs)} stored logs.`);
      if (done || running.length || stopped.length) ctx.reload();
    } catch (err) { if (err.name !== 'AbortError') flash(`Could not rebuild: ${err.message}`, { kind: 'error' }); }
    finally { rebuilding = false; btn.disabled = false; }
  }
  /** Waits until no rebuild of the car is left: true then, false when the page was left first. */
  async function rebuildOver(cid) {
    for (;;) {
      await new Promise((ok) => { setTimeout(ok, 3000); });
      if (!ctx.alive()) return false;
      // (a read that failed is asked again: the server may be busy with it)
      const hl = await ctx.api.get(`cars/${enc(cid)}/health`, null, { fresh: true }).catch(() => null);
      if (!ctx.alive()) return false;
      if (hl && !hl.rebuild_pending) return true;
    }
  }

  /* ---------- statistics panels */
  const scopeLine = h('p', { class: 'stats-scope note' });
  const totalsPanel = h('section', { class: 'panel panel-pad', 'aria-label': 'Costs and totals' });
  const splitPanel = h('section', { class: 'panel panel-pad split-panel', 'aria-label': 'AC and DC split' });
  const habitsPanel = h('section', { class: 'panel panel-pad habits', id: 'habits', 'aria-label': 'Charging habits' });
  const placesPanel = h('section', { class: 'panel panel-pad places-panel', 'aria-label': 'Charging places' });
  const curvePanel = h('section', { class: 'panel panel-pad curve-panel', 'aria-label': 'Fast-charging curve' });
  const head = (ic, title, ...side) => h('div', { class: 'panel-head' }, h('h2', { class: 'panel-title' }, icon(ic), title), h('span', { class: 'panel-side' }, side));
  const csvOf = (name, rows, cols, cv) => csvButton({ cover: cv, onClick: () => downloadCsv(csvFilename(fileBase, name), typeof rows === 'function' ? rows() : rows, cols) });

  let statsGen = 0;
  let chemistry = null; // cars -> 'lfp' | 'nca_nmc' | null, loaded once
  async function loadChemistry() {
    if (chemistry) return chemistry;
    chemistry = new Map();
    const ids = viewCars.slice(0, 12);
    await Promise.all(ids.map(async (cid) => {
      try { const s = await ctx.api.get(`cars/${enc(cid)}/settings`); const v = s?.battery_chemistry; chemistry.set(cid, v?.setting && v.setting !== 'auto' ? v.setting : v?.detected || null); } catch { chemistry.set(cid, null); }
    }));
    return chemistry;
  }

  async function loadStats() {
    const my = ++statsGen;
    const sp = statsParams();
    const left = [f.places ? 'the place filter' : null, f.min_dur ? `charges of at least ${f.min_dur} min` : null].filter(Boolean);
    scopeLine.textContent = !viewCars.length ? 'There is no car on this server yet. A car appears when its CAN Bridge first uploads.' : `Statistics for ${scopeName}, ${periodInWords(period)}${left.length ? `, with ${left.join(' and ')}` : ''}. Of the list filters, only the period, cars, places and shortest charging time apply here.`;
    let s, rows;
    try {
      [s, rows] = await Promise.all([
        ctx.api.get(statsPath, sp),
        ctx.api.list(listPath, sp, { limit: 500 }).all({ max: 5000 }),
        loadChemistry(),
      ]);
    } catch (e) {
      if (my !== statsGen || !ctx.alive()) return;
      const why = `The statistics could not be loaded: ${e.message}`;
      replace(totalsPanel, head('stats', 'Costs and totals'), h('p', { class: 'note warn' }, why));
      replace(splitPanel, head('plug', 'AC and DC'), h('p', { class: 'note warn' }, why));
      replace(habitsPanel, head('battery', 'Charging habits'), h('p', { class: 'note warn' }, why));
      // places and the curve do not need that answer: they load on their own
      await Promise.all([paintPlaces(sp), paintCurve([], my)]);
      return;
    }
    if (my !== statsGen || !ctx.alive()) return;
    // (an estimated charge has no times of its own: not in the habits, nor in the curve's sessions)
    rows = rows.filter((c) => !notLogged(c));
    paintTotals(s);
    paintSplit(s);
    await paintHabits(s, rows);
    if (my !== statsGen || !ctx.alive()) return;
    await Promise.all([paintPlaces(sp), paintCurve(rows, my)]);
  }

  /* costs and totals */
  function paintTotals(s) {
    const ppk = s.price_per_kwh || {};
    const c100 = s.cost_per_100km || {};
    const codesP = (list) => (list || []).filter((x) => x.value != null).map((x) => `${x.value} ${x.currency}/kWh`).join('; ');
    const codes = (list) => (list || []).map((x) => `${x.amount} ${x.currency}`).join('; ');
    const row = { count: s.count, not_logged: s.charges_not_logged ?? 0, energy_added_kwh: s.energy_added_kwh, total_cost: codes(s.cost_by_currency), cost_not_logged: codes(s.cost_not_logged_by_currency), supercharger_cost: codes(s.supercharger_cost),
      price_all: codesP(ppk.all), price_ac: codesP(ppk.ac), price_dc: codesP(ppk.dc), price_basis: ppk.basis, priced: ppk.priced, cost_per_100: (c100.value || []).map((x) => `${x.amount} ${x.currency}`).join('; '), cost_per_100_method: c100.method, distance_km: c100.distance_km };
    replace(totalsPanel,
      head('stats', 'Costs and totals', csvOf('charging-totals', [row], [column('Sessions', 'count'), column('Sessions estimated', 'not_logged'), column('Energy added', 'energy_added_kwh', 'energy'), column('Total cost', 'total_cost'), column('Cost of the estimated sessions', 'cost_not_logged'),
        column('Supercharger cost', 'supercharger_cost'), column('Price per kWh', 'price_all'), column('Price per kWh AC', 'price_ac'), column('Price per kWh DC', 'price_dc'),
        column('Price basis', 'price_basis'), column('Priced sessions', 'priced'), column('Cost per 100 km', 'cost_per_100'), column('Method', 'cost_per_100_method'), column('Distance driven', 'distance_km', 'distance')])),
      h('div', { class: 'totals-grid' },
        metric('Sessions', s.count ?? 0, 'count', { cover: 'cs.stat.count', explain: s.charges_not_logged ? `${countText(s.charges_not_logged)}; ${formatNumber(ppk.priced ?? 0)} of the logged ones with a price` : `${formatNumber(ppk.priced ?? 0)} with a price` }),
        metric('Energy added', s.count ? s.energy_added_kwh : null, 'energy', { cover: 'cs.stat.energy_added', why: 'No charge', explain: 'into the pack' }),
        metric('Total cost', moneyStack(s.cost_by_currency), null, { cover: 'cs.stat.total_cost', why: 'No charge has a price', explain: [(s.cost_by_currency || []).length > 1 ? 'per currency, never added across' : s.cost_by_currency?.length ? 'of the charges with a price' : null, costPart(s.cost_not_logged_by_currency)].filter(Boolean).join('; ') || null }),
        metric('Supercharger cost', moneyStack(s.supercharger_cost), null, { cover: 'cs.stat.supercharger_cost', why: 'No priced Supercharger session', explain: 'charges priced by a Supercharger invoice' }),
        metric('Price per kWh', priceStack(ppk.all), null, { cover: 'cs.stat.cost_per_kwh', why: 'No priced charge', explain: 'all priced sessions: cost over the kWh billed (by an invoice, or as entered), the grid energy (AC) or the energy added' }),
        metric('AC price per kWh', priceStack(ppk.ac), null, { cover: 'cs.stat.cost_per_kwh_ac', why: 'No priced AC charge', explain: 'cost over the kWh billed as entered, else the grid energy, measured' }),
        metric('DC price per kWh', priceStack(ppk.dc), null, { cover: 'cs.stat.cost_per_kwh_dc', why: 'No priced DC charge', explain: 'cost over the kWh billed (by an invoice, or as entered), else the energy added' }),
        metric(`Cost per 100 ${unitLabel('distance')}`, stack((c100.value || []).map((x) => [formatMoney(convert(x.amount, 'money_per_distance'), x.currency), x.currency])), null, { cover: 'cs.stat.cost_per_100', why: c100.distance_km ? 'No charge has a price' : 'No driving in the period',
          explain: `${c100.method || 'charging cost over distance driven'}${c100.distance_km != null ? ` (${format(c100.distance_km, 'distance')})` : ''}` })),
      h('p', { class: 'note' }, 'Unpriced charges are left out of the prices, not counted as free. Prices come from each place’s tariff, a cost typed on the charge, or imported history; a free Supercharging period counts as zero.'));
  }

  /* AC and DC split */
  function paintSplit(s) {
    const bk = s.by_kind || {};
    // (Unknown only where a charge was)
    const kinds = ['ac', 'dc', ...(bk.unknown?.kwh || bk.unknown?.ms ? ['unknown'] : [])];
    const sum = (k) => kinds.reduce((a, x) => a + (bk[x]?.[k] || 0), 0);
    const bar = (k, kind, cv, label) => {
      const total = sum(k);
      const el = h('div', { class: 'split', cover: cv },
        h('div', { class: 'split-head' }, h('span', { class: 'list-title' }, label), h('b', null, k === 'kwh' ? format(total, 'energy') : formatDuration(total))),
        h('div', { class: 'split-bar', role: 'img', 'aria-label': `${label}: ${kinds.map((x) => `${KIND[x]} ${total ? Math.round(((bk[x]?.[k] || 0) / total) * 100) : 0}%`).join(', ')}` },
          // (a kind with nothing has no part: an empty one would leave a gap at the bar's end)
          kinds.filter((x) => (bk[x]?.[k] || 0) > 0).map((x) => { const i = h('i', { class: `split-${x}` }); setVars(i, { '--w': `${(bk[x][k] / total) * 100}%` }); return i; })),
        h('ul', { class: 'split-legend' }, kinds.map((x) => h('li', null, h('span', { class: ['swatch', `split-${x}`] }),
          h('span', null, KIND[x]), h('b', null, k === 'kwh' ? format(bk[x]?.kwh || 0, 'energy') : formatDuration(bk[x]?.ms || 0)),
          h('span', { class: 'faint' }, total ? `${formatNumber(((bk[x]?.[k] || 0) / total) * 100, { maximumFractionDigits: 0 })}%` : '—')))));
      return el;
    };
    replace(splitPanel,
      head('plug', 'AC and DC', csvOf('charging-ac-dc', kinds.map((x) => ({ kind: KIND[x], kwh: bk[x]?.kwh || 0, min: Math.round((bk[x]?.ms || 0) / 60000) })),
        [column('Type', 'kind'), column('Energy added', 'kwh', 'energy'), column('Charging time (min)', 'min')])),
      bar('kwh', 'energy', 'cs.chart.ac_dc_energy', 'Energy added'),
      bar('ms', 'time', 'cs.chart.ac_dc_duration', 'Time charging'),
      h('p', { class: 'note' }, 'From the charge port’s own AC or DC signal. Sessions without one are Unknown, not DC.', s.charges_not_logged ? ' Estimated charges are in the energy, not in the time, which is not known for them.' : null));
  }

  /* charging habits */
  let heatSide = q.heat === 'end' ? 'end' : 'start';
  async function paintHabits(s, rowsIn) {
    const rows = rowsIn.filter((c) => c.start_soc_pct != null).sort((a, b) => a.start_ms - b.start_ms);
    const lfpSet = new Set(viewCars.filter((cid) => chemistry.get(cid) === 'lfp'));
    const allLfp = viewCars.length > 0 && viewCars.every((cid) => lfpSet.has(cid));
    const someLfp = lfpSet.size > 0 && !allLfp;
    const upper = allLfp ? 100 : 80;
    const guideText = allLfp ? '20% to 100%: an LFP pack is happy to charge full' : someLfp ? `20% to 80% (NCA or NMC packs); ${[...lfpSet].map(carName).join(', ')} ${lfpSet.size === 1 ? 'has' : 'have'} an LFP pack, which may go to 100%` : '20% to 80%, the usual daily band for an NCA or NMC pack';

    // the battery-level map over time: columns are days, weeks or months; rows are 10 % bands
    const from = ctx.params.from_ms ?? (rows[0]?.start_ms ?? now());
    const to = Math.min(ctx.params.to_ms ?? now(), now() + 60000);
    const spanDays = (to - from) / 86400000;
    const unit = spanDays <= 62 ? 'day' : spanDays <= 730 ? 'week' : 'month';
    let cols = [];
    try { cols = buckets(from, to, unit, tz, { max: 3000 }); } catch { cols = []; }
    const colIndex = new Map(cols.map((b, i) => [b.key, i]));
    // (a charge that stopped at its 80 % limit is in the band up to 80 %, not in the one above it)
    const bandOf = (v, side) => Math.max(0, Math.min(9, side === 'end' ? Math.ceil(v / 10) - 1 : Math.floor(v / 10)));
    const grid = (side) => {
      const g = Array.from({ length: 10 }, () => new Array(cols.length).fill(0));
      for (const c of rows) {
        const v = side === 'start' ? c.start_soc_pct : c.end_soc_pct;
        const t = side === 'start' ? c.start_ms : c.end_ms ?? c.start_ms;
        if (v == null) continue;
        const i = colIndex.get(bucketKey(t, unit, tz));
        if (i != null) g[bandOf(v, side)][i]++;
      }
      return g;
    };
    const socMap = h('div', { class: 'socmap', role: 'img', 'data-snap-cells': '' });
    const socAxis = h('div', { class: 'socmap-axis', 'aria-hidden': 'true' });
    const socRead = h('span', { class: 'chart-read' });
    const hl = h('i', { class: 'socmap-hl', hidden: true });
    let curGrid = null;
    const colLabel = (b) => (unit === 'month' ? formatDate(b.start_ms + 86400000, tz, { weekday: false, year: 'auto' }).replace(/\s?\d{1,2},?/, '') : formatDate(b.start_ms + 3600000, tz, { weekday: false, year: false }));
    const sessionsWord = () => `${formatNumber(rows.length)} ${rows.length === 1 ? 'session' : 'sessions'}`;
    const idleRead = () => replace(socRead, rows.length ? `${sessionsWord()}; stronger colour = more sessions` : 'no session in the period');
    function paintSocMap() {
      curGrid = grid(heatSide);
      const max = Math.max(1, ...curGrid.flat());
      setVars(socMap, { '--n': String(Math.max(1, cols.length)) });
      socMap.setAttribute('aria-label', `Battery level at the ${heatSide} of each session, by ${unit}`);
      const cells = [];
      for (let r = 9; r >= 0; r--) {
        cells.push(h('span', { class: 'socmap-y' }, `${r * 10}–${r * 10 + 10}%`));
        for (let i = 0; i < cols.length; i++) {
          const n = curGrid[r][i];
          cells.push(h('i', { class: ['socmap-cell', n && 'has', heatSide === 'end' && 'is-end', r * 10 >= upper && 'over', r < 2 && 'under'], dataset: { col: i }, vars: { '--a': (n / max).toFixed(3) } }));
        }
      }
      hl.hidden = true;
      replace(socMap, cells, hl);
      const step = Math.max(1, Math.ceil(cols.length / (document.documentElement.dataset.phone === 'tall' ? 4 : 8)));
      setVars(socAxis, { '--n': String(Math.max(1, cols.length)) });
      // (a last label with little room to its right is left out: it would be cut)
      replace(socAxis, h('span'), cols.map((b, i) => (i % step === 0 && (!i || cols.length - i >= step / 2) ? h('span', { class: 'socmap-x', vars: { '--col': String(i + 2), '--span': String(Math.min(step, cols.length - i)) } }, colLabel(b)) : null)));
      idleRead();
    }
    const showCol = (i, fromChart = false) => {
      if (i == null || !cols[i]) { hl.hidden = true; idleRead(); return; }
      hl.hidden = false;
      setVars(hl, { '--col': String(i + 2) });
      const n = curGrid.reduce((a, r) => a + r[i], 0);
      const b = cols[i];
      replace(socRead, `${unit === 'day' ? formatDate(b.start_ms + 3600000, tz, { year: false }) : `${unit === 'week' ? 'Week of ' : ''}${formatDate(b.start_ms + 3600000, tz, { weekday: false, year: false })}`} · `,
        h('b', null, `${formatNumber(n)} ${n === 1 ? 'session' : 'sessions'}`), n ? ` ${heatSide === 'start' ? 'started' : 'ended'} at ${curGrid.map((r, k) => (r[i] ? `${k * 10}–${k * 10 + 10}%` : null)).filter(Boolean).reverse().join(', ')}` : '');
      if (!fromChart && delta?.u) {
        const u = delta.u;
        const mid = (b.start_ms + b.end_ms) / 2000;
        // the session nearest the middle of this column, so both charts point at the same moment
        let best = -1, bd = Infinity;
        u.data[0].forEach((x, k) => { const d = Math.abs(x - mid); if (d < bd) { bd = d; best = k; } });
        if (best >= 0 && u.data[0][best] * 1000 >= b.start_ms && u.data[0][best] * 1000 < b.end_ms) u.setCursor({ left: u.valToPos(u.data[0][best], 'x'), top: u.valToPos(50, 'y') });
      }
    };
    socMap.addEventListener('mousemove', (e) => { const c = e.target.closest('.socmap-cell'); if (c) showCol(+c.dataset.col); });
    keepTap(socMap);
    socMap.addEventListener('mouseleave', () => { showCol(null); delta?.u?.setCursor({ left: -10, top: -10 }); });

    const sideSeg = h('span', { class: 'seg', role: 'group', 'aria-label': 'Start or end level' },
      [['start', 'Where sessions start'], ['end', 'Where they end']].map(([v, l]) => h('button', { class: 'seg-btn', type: 'button', 'aria-pressed': String(heatSide === v),
        onclick: (e) => { heatSide = v; ctx.setQuery({ heat: v === 'end' ? 'end' : null }); for (const b of sideSeg.children) b.setAttribute('aria-pressed', String(b === e.currentTarget)); paintSocMap(); paintWeek(); } }, l)));

    // the start-to-end band of every session
    const deltaEl = h('div', { class: 'delta-chart' });
    const deltaRead = h('span', { class: 'chart-read' });
    const idleDelta = () => replace(deltaRead, rows.length ? `${sessionsWord()}; shaded: ${guideText}` : 'no session in the period');
    idleDelta();
    let delta = null;

    // when in the week sessions start or end (the car's local time)
    const week = h('div', { class: 'weekmap', role: 'img', 'data-snap-cells': '' });
    const weekIdle = `Sessions by the hour they start (or end), in ${getAccountZone() ? zoneOwner() : 'each car’s own time'}.`;
    const weekRead = h('p', { class: 'note week-read', 'aria-live': 'polite' }, weekIdle);
    // a cell's figures show below the grid when pointed at or tapped
    week.addEventListener('mousemove', (e) => { const c = e.target.closest('.weekmap-cell'); if (c) replace(weekRead, h('b', null, c.dataset.read)); });
    week.addEventListener('mouseleave', () => replace(weekRead, weekIdle));
    keepTap(week);
    const DAYS = ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'];
    function paintWeek() {
      const g = s.heatmap?.[heatSide] || [];
      const max = Math.max(1, ...g.flat());
      week.setAttribute('aria-label', `When sessions ${heatSide}, by weekday and hour`);
      const cells = [h('span')];
      // one label per three hours, over the three columns it names
      for (let hr = 0; hr < 24; hr += 3) cells.push(h('span', { class: 'weekmap-x' }, formatTime(Date.UTC(2026, 0, 5, hr), 'UTC').replace(':00', '')));
      for (let d = 0; d < 7; d++) {
        cells.push(h('span', { class: 'weekmap-y' }, DAYS[d]));
        for (let hr = 0; hr < 24; hr++) {
          const n = g[d]?.[hr] || 0;
          cells.push(h('i', { class: ['weekmap-cell', n && 'has', heatSide === 'end' && 'is-end'], dataset: { read: `${DAYS[d]} ${String(hr).padStart(2, '0')}:00–${String(hr + 1).padStart(2, '0')}:00: ${n} ${n === 1 ? 'session' : 'sessions'}` }, vars: { '--a': (n / max).toFixed(3) } }));
        }
      }
      replace(week, cells);
    }

    // start and end bands, with a bar per band
    const bandList = (list, side) => {
      const max = Math.max(1, ...(list || []).map((b) => b.count));
      return h('ul', { class: 'hbars band-list' }, (list || []).slice().reverse().map((b) => {
        const lo = parseInt(b.band, 10);
        const tone = side === 'end' ? (lo >= upper ? 'is-high' : null) : (lo < 10 ? 'is-danger' : lo < 20 ? 'is-high' : null);
        const bar = h('i'); setVars(bar, { '--w': `${(b.count / max) * 100}%` });
        return h('li', { class: tone }, h('span', { class: 'hbar-label' }, `${b.band.replace('-', '–')}%`), h('span', { class: 'hbar' }, bar), h('span', { class: 'hbar-val' }, `${formatNumber(b.count)} ${b.count === 1 ? 'session' : 'sessions'}`));
      }));
    };
    const bandCols = [column('Band (%)', 'band'), column('Sessions', 'count')];
    const runsTable = dataTable(ctx, {
      title: 'Back-to-back charging', icon: 'reset', rows: s.runs || [], csvName: 'charging-runs', cls: 'runs-table', label: 'Runs of back-to-back charges',
      note: 'Two or more charges, each starting within a day of the one before: top-ups that belong together. They are listed here so one long charge split in parts is not read as a habit.',
      sort: { key: 'start', dir: 'desc' },
      columns: [
        multi ? { key: 'car', label: 'Car', sort: true, value: (r) => carName(r.car), render: (r) => carName(r.car), csv: (r) => carName(r.car) } : null,
        { key: 'start', label: 'Start', title: 'When the first of them started', sort: true, value: (r) => r.start_ms, render: (r) => `${formatDate(r.start_ms, carZone(r.car), { year: 'auto', now: ctx.api.now() })}, ${formatTime(r.start_ms, carZone(r.car))}`, csv: { label: 'First start', value: (r) => iso(r.start_ms) } },
        { key: 'charges', label: 'Charges', num: true, sort: true, render: (r) => formatNumber(r.charges) },
        { key: 'min_start_soc_pct', label: 'Lowest start', num: true, sort: true, render: (r) => pct(r.min_start_soc_pct) },
        { key: 'max_end_soc_pct', label: 'Highest end', num: true, sort: true, render: (r) => pct(r.max_end_soc_pct) },
      ].filter(Boolean),
      empty: () => emptyState({ icon: 'check', title: 'No back-to-back charges', text: 'Every charge in this period stands on its own.' }),
    });

    replace(habitsPanel,
      h('div', { class: 'panel-head' }, h('h2', { class: 'panel-title' }, icon('battery'), 'Charging habits'),
        h('span', { class: 'panel-side' }, sideSeg,
          h('span', { class: 'faint', cover: ['cs.filter.heatmap_window', 'cs.filter.charge_delta_window'], title: 'These charts follow the page’s period, the one in the top bar.' }, `Follows the period: ${period.label}`))),
      h('div', { class: 'habit-figures' },
        metric('Ended above 80%', s.share_above_80_pct, 'percent', { why: 'No charge', explain: allLfp ? 'of the sessions; fine for an LFP pack' : 'of the sessions; keep it for trips with an NCA or NMC pack' }),
        metric('Started below 20%', s.share_below_20_pct, 'percent', { why: 'No charge', explain: 'of the sessions' }),
        metric('Daily band', allLfp ? '20–100%' : '20–80%', null, { explain: guideText, cls: 'band-metric' })),
      h('div', { class: 'habit-block', cover: ['cs.chart.heatmap', 'cs.control.shared_crosshair'] },
        h('div', { class: 'chart-head' }, h('span', { class: 'chart-title' }, `Battery level at the start or end of each session (pick above), by ${unit}`),
          h('span', { class: 'chart-side' }, socRead, csvOf(`charging-levels-by-${unit}`, () => cols.map((b, i) => { const o = { period: b.key }; for (let r = 0; r < 10; r++) o[`${r * 10}-${r * 10 + 10}`] = curGrid[r][i]; return o; }),
            [column(unit[0].toUpperCase() + unit.slice(1), 'period'), ...Array.from({ length: 10 }, (_, r) => column(`${heatSide} ${r * 10}-${r * 10 + 10}%`, `${r * 10}-${r * 10 + 10}`))]))),
        socMap, socAxis),
      h('div', { class: 'habit-block', cover: ['cs.chart.charge_delta', 'cs.chart.charge_delta.band'] },
        h('div', { class: 'chart-head' }, h('span', { class: 'chart-title' }, 'Each session, from its start level to its end level'),
          h('span', { class: 'chart-side' }, deltaRead, csvOf('charging-start-end', rows, [column('Car', (c) => carName(c.car)), column('Charge', 'id'), column('Start', (c) => iso(c.start_ms)),
            column('Type', (c) => KIND[c.kind] || 'Unknown'), column('Start level', 'start_soc_pct', 'percent'), column('End level', 'end_soc_pct', 'percent')]))),
        h('div', { class: 'legend' }, ['ac', 'dc', 'unknown'].map((k) => h('span', { class: 'legend-chip legend-chip--static' }, h('i', { class: ['legend-swatch', `split-${k}`] }), KIND[k])),
          h('span', { class: 'legend-chip legend-chip--static' }, h('i', { class: 'legend-swatch legend-band' }), 'daily band')),
        deltaEl,
        h('p', { class: 'note' }, 'Point at either chart (tap on a touch screen): the other one points at the same moment. Click a bar, or tap it again, to open that charge.', s.charges_not_logged ? ' Estimated charges are left out of the habits: when they ran is not known.' : null)),
      h('div', { class: 'habit-lists' },
        h('div', { cover: ['cs.table.discharge_stats', 'cs.table.discharge_stats.soc', 'cs.table.discharge_stats.count'] },
          h('div', { class: 'list-head' }, h('h3', { class: 'list-title' }, 'Level when plugging in'), csvOf('charging-start-bands', s.start_bands || [], bandCols)),
          bandList(s.start_bands, 'start'),
          h('p', { class: 'note', cover: 'cs.text.discharge_stats_help' }, 'How low the battery is when charging starts. Every session counts once, at its starting level; back-to-back top-ups are listed below as well, so you can see which starts were really low. Below 10% is red, below 20% amber.')),
        h('div', { cover: ['cs.table.charge_stats', 'cs.table.charge_stats.soc', 'cs.table.charge_stats.count'] },
          h('div', { class: 'list-head' }, h('h3', { class: 'list-title' }, 'Level when charging stops'), csvOf('charging-end-bands', s.end_bands || [], bandCols)),
          bandList(s.end_bands, 'end'),
          h('p', { class: 'note' }, allLfp ? 'Where sessions end. An LFP pack may go to 100%.' : `Where sessions end. Amber bands are above the daily band (${upper}%).`)),
        h('div', null,
          h('div', { class: 'list-head' }, h('h3', { class: 'list-title' }, 'When in the week'), csvOf(`charging-${heatSide}-week-hours`, () => (s.heatmap?.[heatSide] || []).map((r, d) => ({ day: DAYS[d], ...Object.fromEntries(r.map((n, hr) => [`h${hr}`, n])) })),
            [column('Day', 'day'), ...Array.from({ length: 24 }, (_, hr) => column(`${String(hr).padStart(2, '0')}:00`, `h${hr}`))])),
          week,
          weekRead)),
      runsTable.el);
    paintSocMap();
    paintWeek();

    // the delta chart (uPlot): x = start time, a bar from the start to the end level per session
    await loadUPlot();
    if (!ctx.alive()) return;
    deltaEl.hidden = !rows.length;
    if (!rows.length) return;
    const xs = rows.map((c) => c.start_ms / 1000);
    const lo = rows.map((c) => c.start_soc_pct);
    const hi = rows.map((c) => c.end_soc_pct ?? c.start_soc_pct);
    const spanMs = (to - from);
    const make = (width, height) => {
      const pal = { ac: cssVar('--c-charge'), dc: cssVar('--c-power'), unknown: cssVar('--st-unknown'), band: cssVar('--live') };
      return {
        // (at the right: room for half of the last date under the chart)
        width, height, padding: [rpx(10), rpx(26), 0, 0], legend: { show: false },
        cursor: { sync: { key: 'charges-habits', setSeries: false }, y: false, points: { show: false }, drag: { x: false, y: false } },
        scales: { x: { time: true, range: () => [from / 1000, to / 1000] }, y: { range: () => [0, 100] } },
        axes: [timeAxis(tz, { spanMs }), { ...valueAxis({ size: 44 }), values: (u, v) => v.map((n) => `${n}%`), splits: () => [0, 20, 40, 60, 80, 100] }],
        series: [{}, { stroke: 'transparent', width: 0, points: { show: false } }, { stroke: 'transparent', width: 0, points: { show: false } }],
        hooks: {
          drawAxes: [(u) => {
            const g = u.ctx; const { left, width: w } = u.bbox;
            const y20 = u.valToPos(20, 'y', true), yU = u.valToPos(upper, 'y', true);
            g.save();
            g.fillStyle = hexA(pal.band, 0.08); g.fillRect(left, yU, w, y20 - yU);
            g.strokeStyle = hexA(pal.band, 0.55); g.lineWidth = Math.max(1, rpx(1) * pxr(u)); g.setLineDash([rpx(4) * pxr(u), rpx(4) * pxr(u)]);
            for (const y of someLfp ? [y20, yU, u.valToPos(100, 'y', true)] : [y20, yU]) { g.beginPath(); g.moveTo(left, y); g.lineTo(left + w, y); g.stroke(); }
            g.restore();
          }],
          draw: [(u) => {
            const g = u.ctx;
            // (no wider than the room to the nearest session: two in a row stay two bars)
            const at = xs.map((v) => u.valToPos(v, 'x'));
            const room = at.map(() => Infinity);
            at.map((_, i) => i).sort((a, b) => at[a] - at[b]).forEach((i, k, order) => {
              if (!k) return;
              const before = order[k - 1], d = at[i] - at[before];
              room[i] = Math.min(room[i], d); room[before] = Math.min(room[before], d);
            });
            const most = Math.min(rpx(9), (u.bbox.width / pxr(u) / Math.max(1, rows.length)) * 0.6);
            g.save();
            rows.forEach((r, i) => {
              const x = u.valToPos(xs[i], 'x', true), bw = Math.max(rpx(2.5), Math.min(most, room[i] * 0.8)) * pxr(u);
              const y1 = u.valToPos(lo[i], 'y', true), y2 = u.valToPos(hi[i], 'y', true);
              g.fillStyle = hexA(pal[r.kind] || pal.unknown, u.cursor.idx === i ? 1 : 0.78);
              g.fillRect(x - bw / 2, Math.min(y1, y2), bw, Math.max(rpx(2) * pxr(u), Math.abs(y1 - y2)));
            });
            g.restore();
          }],
          setCursor: [(u) => {
            const i = u.cursor.idx;
            if (i == null || u.cursor.left < 0) { idleDelta(); return; }
            const r = rows[i];
            replace(deltaRead, `${multi ? `${carName(r.car)} · ` : ''}${formatDate(r.start_ms, shownZone(r.time_zone || tz), { year: false })}, ${formatTime(r.start_ms, shownZone(r.time_zone || tz))} · `, h('b', null, `${pct(r.start_soc_pct)} → ${pct(r.end_soc_pct)}`), ` · ${KIND[r.kind] || 'Unknown'} · ${placeLabel(r)}`);
            const k = colIndex.get(bucketKey(r.start_ms, unit, tz));
            showCol(k ?? null, true);
            u.redraw(false, false);
          }],
        },
      };
    };
    delta = mountPlot(deltaEl, make, [xs, lo, hi], ctx, (u) => {
      u.over.classList.add('is-clickable');
      const again = tapAgain();
      u.over.addEventListener('click', (e) => { const i = u.cursor.idx; if (i != null && rows[i] && again(e, i)) ctx.navigate(state.buildUrl('charge', { car: rows[i].car, charge: rows[i].id })); });
      u.over.addEventListener('mouseleave', () => showCol(null, true));
    });
  }

  /* charging places: a map and two paged tables */
  async function paintPlaces(sp) {
    const pp = placesQuery(sp, fixedCar ? fixedCar.id : sp.cars);
    const placeCell = (p) => (p.place ? h('a', { class: 'main place-link', href: state.buildUrl('places', { query: { place: p.place } }), title: `Edit the place ${p.label}` }, h('span', { class: 'two-lines' }, p.label))
      : h('a', { class: 'main place-link', href: state.buildUrl('places', { query: { lat: p.lat.toFixed(5), lon: p.lon.toFixed(5), new: 1 } }), title: `${p.label}: save this spot as a place` }, h('span', { class: 'two-lines' }, p.label)));
    const placeCol = (cv) => ({ key: 'label', label: 'Place', cover: cv, render: (p) => h('span', { class: 'cell-text' }, placeCell(p),
      multi && p.cars?.length ? h('span', { class: 'sub' }, p.cars.map(carName).join(', ')) : null, invoicePrice(p)), csv: (p) => p.label });
    // a place priced from its Supercharger invoices says so under its name
    const invoicePrice = (p) => {
      const f = priceInForce(p);
      return f?.source === 'invoice' ? h('span', { class: 'sub from-invoice', title: 'The place\'s price is worked out from its Supercharger invoices; a price typed on the place wins over it' }, `${f.line} from invoice`) : null;
    };
    // estimated charges are in a place's figures: how many of its sessions they are, and their part of its cost
    const sessionsCol = { key: 'sessions', label: 'Sessions', num: true, render: (p) => (!p.charges_not_logged ? formatNumber(p.sessions)
      : h('span', { class: 'cell-text cell-num places-est', title: NOT_LOGGED }, h('span', null, formatNumber(p.sessions)), h('span', { class: 'sub' }, countText(p.charges_not_logged)))) };
    const estCost = (p) => {
      const part = (p.cost_not_logged_by_currency || []).filter((x) => x.amount);
      return part.length ? h('span', { class: 'sub', title: costPart(part) }, `${formatMoneyList(part)} estimated`) : null;
    };
    const spotRead = (p) => [h('b', null, p.label), ` · ${format(p.energy_added_kwh, 'energy')} · ${formatNumber(p.sessions)} ${p.sessions === 1 ? 'session' : 'sessions'}${p.charges_not_logged ? ` (${countText(p.charges_not_logged)})` : ''}`];
    // an admin sets a place's price from here (the place price editor); a spot that is no saved place is saved first
    const setPriceCol = { key: 'set_price', label: '', csv: false, render: (p) => (isAdmin() ? h('button', {
      class: 'btn btn--sm btn--ghost set-price', type: 'button', title: p.place ? `Set the price at ${p.label}` : 'Save this spot as a place, then set its price',
      onclick: async () => {
        try {
          const saved = await setPrice({ client: ctx.api, placeId: p.place, spot: p.place ? null : { name: p.label, lat: p.lat, lon: p.lon }, cls: PRICE_CLS });
          if (saved && ctx.alive()) { flash(`Prices at ${saved.name} saved.`); paintPlaces(sp); }
        } catch (e) { if (ctx.alive()) flash(`Could not set the price: ${e.message}`, { kind: 'error' }); }
      },
    }, icon('settings', 'ico--sm'), p.place ? 'Set price' : 'Save and set price') : null) };
    const byEnergy = dataTable(ctx, {
      title: 'By energy', icon: 'bolt', path: 'charging-stats/places', params: { ...pp, sort: 'energy' }, limit: 10, csvName: 'charging-places-energy', cls: 'places-table', cover: 'cs.table.top_energy',
      columns: [placeCol('cs.table.top_energy.location'), sessionsCol, { key: 'energy', label: 'Added', num: true, cover: 'cs.table.top_energy.charged', render: (p) => format(p.energy_added_kwh, 'energy') }, setPriceCol],
      empty: () => emptyState({ icon: 'pin', title: 'No charging place', text: 'No charge in this period.' }),
    });
    const byCost = dataTable(ctx, {
      title: 'By cost', icon: 'stats', path: 'charging-stats/places', params: { ...pp, sort: 'cost' }, limit: 10, csvName: 'charging-places-cost', cls: 'places-table', cover: 'cs.table.top_cost',
      columns: [placeCol('cs.table.top_cost.location'), sessionsCol,
        { key: 'cost', label: 'Cost', num: true, cover: 'cs.table.top_cost.cost', title: 'The cost, then its price per kWh', render: (p) => (p.cost_by_currency?.length ? h('span', { class: 'cell-text cell-num' }, moneyStack(p.cost_by_currency),
          p.price_per_kwh != null && p.cost_by_currency.length === 1 ? h('span', { class: 'sub' }, format({ amount: p.price_per_kwh, currency: p.cost_by_currency[0].currency }, 'price_energy')) : null, estCost(p))
          : h('span', { class: 'faint', title: 'No price' }, '—')) },
        setPriceCol],
      empty: () => emptyState({ icon: 'pin', title: 'No charging place', text: 'No charge in this period.' }),
    });
    const mapEl = h('div', { class: 'map places-map' });
    const mapRead = h('span', { class: 'chart-read' });
    let pts = [];
    const mapBox = h('div', { class: 'places-map-wrap', cover: 'cs.map.energy_by_location' },
      h('div', { class: 'chart-head' }, h('span', { class: 'chart-title' }, 'Energy by place'), h('span', { class: 'chart-side' }, mapRead,
        csvOf('charging-places-map', () => pts, [column('Place', 'label'), column('Place id', 'place'), column('Latitude', 'lat'), column('Longitude', 'lon'), column('Sessions', 'sessions'), column('Sessions estimated', (p) => p.charges_not_logged ?? 0), column('Energy added', 'energy_added_kwh', 'energy')]))),
      mapEl, h('p', { class: 'note' }, 'Grouped by saved place, else by position, never by address text, so one spot is never split in two. Bigger circles took more energy; click one for its charges.'));
    replace(placesPanel, head('pin', 'Charging places'), h('div', { class: 'places-grid' }, mapBox, h('div', { class: 'places-tables' }, byEnergy.el, byCost.el)));
    try { pts = (await ctx.api.page('charging-stats/places', { ...pp, sort: 'energy' }, { limit: 200 })).items || []; } catch { pts = []; }
    if (!ctx.alive()) return;
    const mapCount = () => (pts.length ? `${formatNumber(pts.length)} ${pts.length === 1 ? 'place' : 'places'}${pts.length >= 200 ? ' (the 200 with most energy)' : ''}` : 'no place');
    replace(mapRead, mapCount());
    const mapping = (async () => {
      if (!pts.length) { mapEl.append(h('div', { class: 'map-fallback' }, 'No charge in this period, so there is nothing to map.')); return; }
      let m;
      try { m = await createMap(mapEl, ctx, { bounds: boundsOf(pts.map((p) => [p.lon, p.lat])), zoom: 10, lazy: true }); } catch { replace(mapEl, mapFallback()); return; }
      if (!m) return;
      await m.ready;
      const max = Math.max(1, ...pts.map((p) => p.energy_added_kwh || 0));
      m.map.addSource('cplaces', { type: 'geojson', data: { type: 'FeatureCollection', features: pts.map((p, i) => ({ type: 'Feature', id: i, properties: { i, r: 4 + 14 * Math.sqrt((p.energy_added_kwh || 0) / max) }, geometry: { type: 'Point', coordinates: [p.lon, p.lat] } })) } });
      m.addLayer({ id: 'cplaces', type: 'circle', source: 'cplaces', paint: { 'circle-color': cssVar('--c-charge'), 'circle-opacity': 0.55, 'circle-stroke-color': cssVar('--c-charge') } },
        { 'circle-radius': () => ['*', ['get', 'r'], rpx(1)], 'circle-stroke-width': () => rpx(1.5) });
      m.map.on('mousemove', 'cplaces', (e) => {
        m.map.getCanvas().classList.add('is-clickable');
        const p = pts[e.features?.[0]?.properties?.i];
        if (p) replace(mapRead, ...spotRead(p));
      });
      m.map.on('mouseleave', 'cplaces', () => { m.map.getCanvas().classList.remove('is-clickable'); replace(mapRead, mapCount()); });
      const again = tapAgain();
      m.map.on('click', 'cplaces', (e) => {
        const p = pts[e.features?.[0]?.properties?.i];
        if (!p) return;
        replace(mapRead, ...spotRead(p));
        if (!again(e.originalEvent, p)) return;
        if (p.place) { f.places = p.place; ctx.setQuery(queryOf()); ctx.reload(); } else ctx.navigate(state.buildUrl('places', { query: { lat: p.lat.toFixed(5), lon: p.lon.toFixed(5), new: 1 } }));
      });
      m.frame(() => { if (pts.length === 1) m.map.jumpTo({ center: [pts[0].lon, pts[0].lat], zoom: 13 }); else m.fit(boundsOf(pts.map((p) => [p.lon, p.lat])), { padding: rpx(36), duration: 0, maxZoom: 14 }); });
    })();
    // a map below the fold is made when it comes near (core/map.js): ready waits for it only when it is near now
    await Promise.all([byEnergy.ready, byCost.ready, nearNow(mapEl) ? mapping : null]);
  }

  /* fast-charging curve (one car at a time; all of its DC sessions, or the period's) */
  // the car the address or the picker chose (else the one with the most DC sessions over the curve's span)
  let curvePicked = q.curve_car && viewCars.includes(q.curve_car) ? q.curve_car : null;
  let curveCar = null;
  let curveSpan = curveSpanOf(q);
  // the period's edges (none with "All time"): the sessions in it stand out on the all-time curve
  const pFrom = ctx.params.from_ms != null ? +ctx.params.from_ms : null, pTo = ctx.params.to_ms != null ? +ctx.params.to_ms : null;
  const periodBound = pFrom != null || pTo != null;
  const inPeriod = (ms) => (pFrom == null || ms >= pFrom) && (pTo == null || ms < pTo);
  // each car's DC sessions over all time at the chosen places (the list's count, read once per choice of places):
  // the car picker's counts and its first car follow the curve's span (null: not known)
  let allTimeDc = null, allTimeDcPlaces = null;
  const allTimeDcCounts = () => {
    // (the places changed since they were read: read again for the places chosen now)
    if (allTimeDcPlaces !== (f.places || '')) { allTimeDc = null; allTimeDcPlaces = f.places || ''; }
    return allTimeDcRead();
  };
  const allTimeDcRead = () => (allTimeDc ||= (async () => {
    // (the places this read is kept for: a change of places while it runs never mixes in the next choice's counts)
    const places = allTimeDcPlaces || null;
    const m = new Map(viewCars.map((cid) => [cid, null])); // in the picker's order (the first of a tie wins)
    // a few at a time: up to 256 cars, each asking the server for all of its history
    const todo = [...viewCars];
    const next = async () => {
      for (let cid = todo.shift(); cid != null; cid = todo.shift()) {
        if (!ctx.alive()) return;
        try { m.set(cid, (await ctx.api.page(`cars/${enc(cid)}/charges`, { kind: 'dc', places, not_logged: 'no' }, { limit: 1 }))?.totals?.count ?? null); } catch { m.set(cid, null); }
      }
    };
    await Promise.all(Array.from({ length: Math.min(DC_COUNTS_AT_ONCE, todo.length) }, next));
    return m;
  })());
  async function paintCurve(rows, my) {
    const allTime = curveSpan === 'all';
    const picking = multi && viewCars.length > 1;
    let dcCount = new Map(viewCars.map((cid) => [cid, 0]));
    if (picking && allTime) dcCount = await allTimeDcCounts();
    else for (const c of rows) if (c.kind === 'dc') dcCount.set(c.car, (dcCount.get(c.car) || 0) + 1);
    if (my !== statsGen || !ctx.alive()) return;
    curveCar = fixedCar ? fixedCar.id : curvePicked && viewCars.includes(curvePicked) ? curvePicked
      : ([...dcCount.entries()].filter(([, n]) => n > 0).sort((a, b) => b[1] - a[1])[0]?.[0] || viewCars[0]);
    // a server with no car yet: no car to ask a curve for
    if (!curveCar) { replace(curvePanel, head('bolt', 'Fast-charging curve'), h('div', { class: 'map-fallback' }, 'No car yet, so no fast-charging curve.')); return; }
    const carSel = picking ? h('select', { class: 'select select--sm', 'aria-label': `Car for the curve (DC sessions ${allTime ? 'all time' : 'in the period'})` },
      viewCars.map((cid) => h('option', { value: cid, selected: cid === curveCar }, dcCount.get(cid) == null ? carName(cid) : `${carName(cid)} (${formatNumber(dcCount.get(cid))} DC)`))) : null;
    carSel?.addEventListener('change', () => { curvePicked = carSel.value; ctx.setQuery({ curve_car: curvePicked }); paintCurve(rows, statsGen); });
    // the places filter leaves out the car's DC sessions elsewhere: the card says so
    const at = f.places ? ' at the chosen places' : '';
    const spanSeg = h('span', { class: 'seg curve-span', role: 'group', 'aria-label': 'Sessions on the curve' },
      [['all', 'All sessions', 'Every DC session of the car, whatever the period'], ['period', 'This period', `Only the DC sessions of the period (${periodInWords(period)})`]].map(([v, l, t]) => h('button', {
        class: 'seg-btn', type: 'button', 'aria-pressed': String(curveSpan === v), title: t,
        onclick: () => { if (curveSpan === v) return; curveSpan = v; ctx.setQuery({ curve_span: v === 'period' ? 'period' : null }); paintCurve(rows, statsGen); } }, l)));
    // on the all-time curve the sessions of a bounded period stand out (the others fainter)
    const marked = allTime && periodBound;
    const plotEl = h('div', { class: 'curve-chart' });
    const read = h('span', { class: 'chart-read' });
    const title = h('span', { class: 'chart-title' }, `Power against battery level, every DC session${at}${allTime ? ', all time' : `, ${periodInWords(period)}`}${multi ? ` of ${carName(curveCar)}` : ''}`);
    let data = { median: [], sessions: [] };
    const pal = () => ({ cold: cssVar('--c-power'), mild: cssVar('--live'), warm: cssVar('--warm'), unknown: cssVar('--st-unknown') });
    const legend = h('div', { class: 'curve-legend' },
      h('span', { class: 'legend-chip legend-chip--static' }, h('i', { class: 'legend-swatch legend-median' }), `median of every session${at}${allTime ? ', all time' : ''}`),
      marked ? h('span', { class: 'legend-chip legend-chip--static curve-mark' }, h('i', { class: 'curve-dot' }), `${period.label}: solid`, h('i', { class: 'curve-dot curve-dot--faint' }), 'before or after: faint') : null,
      h('span', { class: 'temp-scale' }, h('span', null, `battery ${format(TEMP_STOPS[0], 'temperature', { digits: 0 })}`), h('i', { class: 'temp-ramp' }), h('span', null, format(TEMP_STOPS[2], 'temperature', { digits: 0 }))));
    const csvCols = [column('Row', 'kind'), column('Charge', 'charge'), column('Place', 'label'), column('Start', 'start'),
      ...(marked ? [column('In the period', 'in_period')] : []),
      column('Battery level', 'soc_pct', 'percent'), column('Power', 'power_kw', 'power'), column('Battery temperature', 'battery_c', 'temperature')];
    replace(curvePanel,
      head('bolt', 'Fast-charging curve', spanSeg, carSel, csvOf(allTime ? 'dc-curve-all-time' : 'dc-curve', () => [
        ...data.median.map((p) => ({ kind: 'median', charge: '', label: '', start: '', in_period: '', ...p, battery_c: null })),
        ...data.sessions.flatMap((s) => s.points.map((p) => ({ kind: 'session', charge: s.charge, label: s.label, start: iso(s.start_ms), in_period: inPeriod(s.start_ms) ? 'yes' : 'no', ...p }))),
      ], csvCols, 'cs.chart.dc_curve_sessions')),
      h('div', { class: 'chart-head' }, title, h('span', { class: 'chart-side' }, read)),
      legend, h('div', { class: 'curve-wrap', cover: 'cs.chart.dc_curve_median' }, plotEl),
      h('p', { class: 'note' }, `One dot per battery percent of each session, coloured by battery temperature (a cold pack charges slower). The line is this car’s median power at each percent over every one of these sessions${allTime ? ', all time' : ''}${at}.${marked ? ' The sessions of the period are solid, the others faint.' : ''} Point at a dot (or tap it) to see its session’s date and power.`));
    try { data = await curveRead(ctx, curveCar, f, curveSpan); } catch (e) { replace(plotEl, h('p', { class: 'note warn' }, `The curve could not be loaded: ${e.message}`)); return; }
    if (my !== statsGen || !ctx.alive()) return;
    const sessions = data.sessions || [];
    const total = data.total ?? sessions.length;
    const tzc = shownZone(data.time_zone || tz);
    const word = (n) => `${formatNumber(n)} DC ${n === 1 ? 'session' : 'sessions'}`;
    const since = allTime && data.since_ms != null ? ` since ${formatDate(data.since_ms, tzc)}` : '';
    // the period's sessions: the server counts them all (some may be past the dots sent), the dots show its newest
    const shownIn = marked ? sessions.filter((s) => inPeriod(s.start_ms)).length : null;
    const inTotal = marked ? (data.in_period_total ?? shownIn) : null;
    if (allTime && total) title.append(` · ${word(total)}${since}`);
    // past the newest 200 the dots are capped (the median is not): say which are drawn
    const capNote = total > sessions.length
      ? ` · dots for ${formatNumber(sessions.length)} of them: the newest${marked && inTotal ? (shownIn < inTotal ? ` and the period’s newest ${formatNumber(shownIn)}` : ' and every one of the period') : ''}`
      : '';
    const idle = () => replace(read, sessions.length
      ? `${word(total)}${inTotal != null ? ` (${formatNumber(inTotal)} in the period)` : ''}${capNote}${data.median?.length ? `; median peak ${format(Math.max(...data.median.map((p) => p.power_kw)), 'power')}` : ''}`
      : `no DC session${at}`);
    idle();
    if (!sessions.length) {
      const name = carName(curveCar);
      replace(plotEl, h('div', { class: 'map-fallback' }, f.places ? `No DC session of ${name} at the chosen places${allTime ? '' : ' in this period'}.`
        : allTime ? `${name} has no fast charge (DC) recorded yet.` : `${name} did not fast-charge in this period.`));
      return;
    }
    await loadUPlot();
    if (!ctx.alive()) return;
    const maxP = Math.max(10, ...sessions.flatMap((s) => s.points.map((p) => p.power_kw || 0)));
    let dots = [], hover = null;
    const make = (width, height) => {
      const c = colors();
      const p = pal();
      const med = cssVar('--text');
      return {
        // (at the right: room for half of "100 %" under the chart)
        width, height, padding: [rpx(10), rpx(26), 0, 0], legend: { show: false },
        cursor: { x: false, y: false, points: { show: false }, drag: { x: false, y: false } },
        scales: { x: { time: false, range: () => [0, 100] }, y: { range: () => [0, maxP * 1.08] } },
        axes: [{ ...valueAxis({ size: 26 }), values: (u, v) => v.map((n) => `${n}%`), space: rpx(60) }, { ...valueAxis({ size: 58 }), values: (u, v) => v.map((n) => `${formatNumber(n)} kW`) }],
        series: [{}, { stroke: med, width: rpx(2.5), points: { show: medX.length < 2, size: rpx(6), stroke: med, fill: med }, spanGaps: false }],
        hooks: {
          drawAxes: [(u) => {
            const g = u.ctx; const pr = pxr(u); const r = rpx(3.4) * pr; // (wider than the line: one session's dots are its median too)
            dots = [];
            g.save();
            // the faint sessions first, so the period's are drawn over them
            const order = marked ? [...sessions.filter((s) => !inPeriod(s.start_ms)), ...sessions.filter((s) => inPeriod(s.start_ms))] : sessions;
            for (const s of order) {
              const on = hover && hover.s === s;
              const faint = marked && !inPeriod(s.start_ms);
              if (on) {
                g.strokeStyle = hexA(c.text, 0.8); g.lineWidth = rpx(1.5) * pr; g.beginPath();
                s.points.forEach((pt, k) => { const x = u.valToPos(pt.soc_pct, 'x', true), y = u.valToPos(pt.power_kw, 'y', true); if (k) g.lineTo(x, y); else g.moveTo(x, y); });
                g.stroke();
              }
              for (const pt of s.points) {
                const x = u.valToPos(pt.soc_pct, 'x', true), y = u.valToPos(pt.power_kw, 'y', true);
                g.globalAlpha = on ? 1 : faint ? 0.32 : 0.7; g.fillStyle = tempColor(pt.battery_c, p);
                g.beginPath(); g.arc(x, y, on ? r * 1.4 : faint ? r * 0.8 : r, 0, Math.PI * 2); g.fill(); g.globalAlpha = 1;
                dots.push({ x: x / pr, y: y / pr, s, pt });
              }
            }
            g.restore();
          }],
        },
      };
    };
    const medX = (data.median || []).map((p) => p.soc_pct);
    const medY = (data.median || []).map((p) => p.power_kw);
    const plot = mountPlot(plotEl, make, [medX, medY], ctx, (u) => {
      u.over.addEventListener('mousemove', (e) => {
        const x = e.offsetX + u.bbox.left / pxr(u), y = e.offsetY + u.bbox.top / pxr(u);
        let best = null, bd = rpx(10) ** 2;
        for (const d of dots) { const dd = (d.x - x) ** 2 + (d.y - y) ** 2; if (dd < bd) { bd = dd; best = d; } }
        const changed = (best?.s || null) !== (hover?.s || null);
        hover = best;
        // the session's date (with its year: the curve spans years) and its power at that percent; nothing opens
        if (best) replace(read, `${best.s.label} · ${formatDate(best.s.start_ms, tzc)}, ${formatTime(best.s.start_ms, tzc)} · `, h('b', null, `${pct(best.pt.soc_pct)}: ${format(best.pt.power_kw, 'power')}`), ` · battery ${format(best.pt.battery_c, 'temperature')}`);
        else idle();
        if (changed) u.redraw(false, false);
      });
      u.over.addEventListener('mouseleave', () => { if (hover) { hover = null; u.redraw(false, false); } idle(); });
    });
    return plot;
  }

  // a charge started or ended: load everything again, a moment after the first word of it (so a burst loads once,
  // and words that keep coming, every second during a rebuild, never put the load off)
  let rowsTimer = 0;
  // the page is built again off screen and swapped in whole: the statistics redraw panel by panel, maps and charts included
  const refreshSoon = () => {
    if (rowsTimer) return;
    rowsTimer = setTimeout(() => { rowsTimer = 0; if (ctx.alive()) ctx.refresh(); }, 2000);
  };
  ctx.events('rows', (ev) => {
    if (ev.data?.car && !viewCars.includes(ev.data.car)) return;
    if (ev.data?.kinds && !ev.data.kinds.includes('charges')) return;
    refreshSoon();
  });
  // a car began or stopped charging by its live values (before the history has a row of it): the list shows a
  // charge under way from those values (flags.provisional), so the page loads again then, and only then (another
  // change of state, parked to asleep, loads nothing). The states start from the fleet read of this load (a load
  // makes the page again, and a `now` event carries the state only when it changed).
  const liveStates = new Map();
  for (const c of fleet) if (viewCars.includes(c.id)) seed(liveStates, c.id, c.now?.state);
  ctx.events('now', (ev) => {
    const car = ev.data?.car;
    if (viewCars.includes(car) && turned(liveStates, car, ev.data.now?.state, 'charging')) refreshSoon();
  });
  ctx.onCleanup(() => clearTimeout(rowsTimer));

  replace(root,
    cover(pageHead({ eyebrow: scopeName, title: 'Charges', sub: [period.label, multi && !getAccountZone() ? `days in ${tz.replace(/_/g, ' ')} time; each charge in its car’s time` : `times in ${tz.replace(/_/g, ' ')}`] }), ['charges.filter.time_range', 'cs.filter.time_range']), // the period is the top bar's picker
    filters, summary, table.el, incomplete.el,
    h('div', { class: 'stats-head' }, h('h2', { class: 'section-title' }, 'Charging statistics'), scopeLine),
    h('div', { class: 'stats-grid' }, totalsPanel, splitPanel), habitsPanel, placesPanel, curvePanel, ...pops);
  paintSummary(null);

  try { await Promise.all([table.ready, incomplete.ready, loadStats()]); } catch (e) { ctx.fail(e); return; }
  ctx.ready();
}
