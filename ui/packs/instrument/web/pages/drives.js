// Drives (/cars/{car}/drives): find and compare drives, and see driving patterns. One filter bar holds
// both: the period feeds everything; place, text, distance, speed, source and flags
// feed the list (GET /cars/{car}/drives, sorted and paged by the server, CSV) and its summary; the places
// left out feed only the patterns (GET /cars/{car}/drive-stats). Each change reloads only what it feeds.
// The place pick lists hold this car's places, counted by this car (GET /places?car=), every page.
// Energy is measured at the pack; drives with Tesla API data alone and imported ones are marked ≈ (estimated). Where
// a drive's data came from (sources, source_label) is the row's hover title, never shown in the row; the drive's own
// page shows it. Ticked drives open as one trip.
// Live: a drive that starts or ends ("rows" events) loads the lists and patterns again.

import * as state from '../shared/state.js';
import { h, replace, holdScroll, setVars, quantity, cover } from '../shared/dom.js';
import { downloadCsv, csvFilename, column } from '../shared/csv.js';
import { shareText } from '../shared/storage.js';
import { format, toMetric, unitLabel, convert } from '../shared/units.js';
import { formatTime, formatDate, formatDuration, formatDayKey, isoWeek, getAccountZone, dayRange } from '../shared/time.js';
import { formatNumber } from '../shared/i18n.js';
import { icon } from '../core/icons.js';
import { placeText, noPlaces, NO_PLACE, placeDetail } from '../core/fmt.js';
import { pageHead, metric, tag, csvButton } from '../core/page.js';
import { dataTable } from '../core/table.js';
import { emptyState } from '../core/states.js';
import { barChart } from '../core/chart.js';
import { morphChildren, keepEl } from '../core/morph.js';
import { openCarSwitcher } from '../core/carswitch.js';
import { placePopover } from '../core/popover.js';
import { isAdmin } from '../core/prefs.js';
import { flash } from '../core/flash.js';
import { srcTitle, sourceOptions, isImported, FILTER_WORDS } from '../core/source.js';
import { CONSUMPTION_MIN_KM, noConsumptionWhy } from './consumption.js';
import { firstReads, driveFilters, drivesQuery, drivePlacesRead, patternsRead } from '../core/first-reads.js';

export const id = 'drives';
export const css = true;
// mount asks for the places before the lists: the router sends prefetch()'s reads as it mounts
export const readsAhead = true;

const placeLabel = (p) => placeText(p) || NO_PLACE;
const placeHref = (p) => (p?.place?.id ? state.buildUrl('places', { query: { place: p.place.id } })
  : p?.lat != null ? state.buildUrl('places', { query: { lat: p.lat.toFixed(5), lon: p.lon.toFixed(5), new: 1 } }) : null);
const placeCell = (p, cover) => {
  const href = placeHref(p);
  return href ? h('a', { class: 'tl-place-link', href, title: p.place ? `Edit the place ${p.place.name}` : 'Make this spot a place' }, placeLabel(p)) : h('span', null, placeLabel(p));
};

/** One end of a drive: its place, with the address behind the name when it says something more. */
const endLine = (p, arrow = null) => h('span', { class: 'route two-lines' }, arrow ? h('span', { class: 'tl-arrow' }, arrow) : null, placeCell(p),
  placeDetail(p) ? h('span', { class: 'faint' }, `, ${placeDetail(p)}`) : null); // (a comma stays with the name: no line starts or ends with a loose mark)
/** Both ends in full, for the cell's title. */
const routeTitle = (d) => ['From', 'To'].map((w, i) => { const p = i ? d.end : d.start; return p && (!i || d.end_ms != null) ? `${w} ${[placeLabel(p), placeDetail(p)].filter(Boolean).join(', ')}` : null; }).filter(Boolean).join('\n');
/** Whether the drive's own logs lost frames: null then (how many is not known), 0 when none; an import never says. */
const framesLost = (d) => !!d.flags && !d.flags.provisional && !isImported(d) && d.flags.lost_frames !== undefined && d.flags.lost_frames !== 0;

// the filters, their API query and the first reads are in core/first-reads.js
export const prefetch = (ctx) => firstReads('drives', ctx);

export async function mount(ctx) {
  const { car, tz, period } = ctx;
  const cid = car.id;
  const path = `cars/${encodeURIComponent(cid)}/drives`;
  const q = ctx.query;
  const f = driveFilters(q);
  const apiParams = () => drivesQuery(ctx, f);

  const root = h('div', { class: 'drives-page', cover: ['shots.drives', 'shots.drive-stats'] });
  replace(ctx.view, root);

  // places for the filters: every page of /places, with this car's counts, the places it drove to or from
  // most first. Places it never drove to are left out (a filter on them finds nothing), unless one is chosen.
  let allPlaces = [];
  let placesErr = null;   // said under the filters: the pick lists are empty because the read failed, not because there is no place
  try { allPlaces = await drivePlacesRead(ctx); } catch (e) { placesErr = e; allPlaces = []; }
  if (!ctx.alive()) return;
  const chosen = new Set([...(f.places ? f.places.split(',') : []), ...(f.exclude ? f.exclude.split(',') : [])]);
  const places = allPlaces.filter((p) => (p.counts?.drives || 0) > 0 || chosen.has(p.id));
  const unused = allPlaces.length - places.length;
  const placeById = new Map(allPlaces.map((p) => [p.id, p]));
  // two places may share a name: the position tells them apart
  const twins = new Set(places.map((p) => p.name).filter((n, i, a) => a.indexOf(n) !== i));
  const drivesBy = (p) => { const n = p.counts?.drives || 0; return `${formatNumber(n)} ${n === 1 ? 'drive' : 'drives'} by ${car.name}`; };
  const placeSub = (p) => [drivesBy(p), twins.has(p.name) && p.lat != null ? `${p.lat.toFixed(3)}, ${p.lon.toFixed(3)}` : null].filter(Boolean).join(' · ');
  const placeOpts = (sel) => (places.length ? h('optgroup', { label: `Where ${car.name} drove, most drives first` },
    places.map((p) => h('option', { value: p.id, selected: sel.split(',').includes(p.id) }, `${p.name} (${placeSub(p)})`))) : null);

  /* ---------- filters */
  const placeSel = h('select', { class: 'select', 'aria-label': 'Place' }, h('option', { value: '' }, 'Any place'), placeOpts(f.places));
  const sideSel = h('select', { class: 'select', 'aria-label': 'Where the place is', title: 'Match the place at the start, the end, or either' },
    [['any', 'start or end'], ['start', 'start'], ['end', 'end']].map(([v, l]) => h('option', { value: v, selected: f.place_side === v }, `at the ${l}`)));
  const textIn = h('input', { class: 'input', type: 'search', value: f.q, placeholder: 'Start or destination', 'aria-label': 'Text in the start or destination (place name or address)' });
  const distIn = h('input', { class: 'input input--sm', type: 'number', min: '0', step: '0.1', value: f.min_distance, 'aria-label': `Shortest drive (${unitLabel('distance')})` });
  const speedIn = h('input', { class: 'input input--sm', type: 'number', min: '0', step: '1', value: f.min_speed, 'aria-label': `Lowest average speed (${unitLabel('speed')})` });
  const sourceSel = h('select', { class: 'select', 'aria-label': 'Source' }, sourceOptions(f.source).map(([v, l]) => h('option', { value: v, selected: f.source === v }, l)));
  const flagSel = h('select', { class: 'select', 'aria-label': 'Flags' }, [['', 'Every drive'], ['gap', 'With a gap'], ['in_progress', 'In progress'], ['reduced_range', 'Cold battery']].map(([v, l]) => h('option', { value: v, selected: f.flags === v }, l)));
  // the visible line under the filter bar: what the text box matches and what the figures count
  const effHint = h('span', { cover: 'drives.setting.efficiency_method' }, 'Consumption, efficiency and the summary count all the energy the drive took, hills too. Efficiency is the rated consumption against it (100% = as rated).');
  const filterHint = h('p', { class: 'note filters-hint', cover: ['drives.filter.location.hint'] },
    h('span', null, 'The text box keeps drives whose start or destination contains the text, in the place name or the address. '), effHint,
    placesErr ? h('span', { class: 'warn', role: 'status' }, ` The places could not be loaded (${placesErr.message}), so the place filters are empty: load the page again to use them.`) : null);
  // places to leave out of the patterns: a pick list of the known places (home, work, ...)
  const excluded = new Set(f.exclude ? f.exclude.split(',') : []);
  const exclText = h('span', { class: 'excl-text' });
  const exclBtn = h('button', { class: 'btn excl-btn', type: 'button', 'aria-haspopup': 'dialog', 'aria-expanded': 'false',
    title: 'Leave places such as home or work out of the patterns and the top destinations. The list of drives is not changed.' },
  icon('pin', 'ico--sm'), exclText, icon('chev-d', 'ico--sm'));
  const exclList = h('div', { class: 'excl-list', role: 'group', 'aria-label': 'Places to leave out' });
  const exclFind = h('input', { class: 'input', type: 'search', placeholder: 'Find a place', 'aria-label': 'Find a place to leave out' });
  const exclPop = h('div', { class: 'popover excl-pop', popover: 'auto', role: 'dialog', 'aria-label': 'Leave places out of the patterns' },
    h('p', { class: 'excl-hint', cover: 'ds.filter.exclude_locations.hint' }, 'Drives that start or end at a ticked place are left out of the driving patterns below, so home or work does not top the destinations. The list of drives keeps them.'),
    places.length > 8 ? exclFind : null, exclList,
    unused ? h('p', { class: 'note excl-unused' }, `${formatNumber(unused)} other ${unused === 1 ? 'place is' : 'places are'} not listed: ${car.name} never drove to or from ${unused === 1 ? 'it' : 'them'}.`) : null,
    h('div', { class: 'excl-actions' }, h('button', { class: 'btn btn--sm btn--ghost', type: 'button', onclick: () => { excluded.clear(); paintExcl(); applyExclude(); } }, 'Leave nothing out'),
      h('button', { class: 'btn btn--sm', type: 'button', onclick: () => exclPop.hidePopover() }, 'Done')));
  const paintExclText = () => {
    const names = [...excluded].map((id) => placeById.get(id)?.name).filter(Boolean);
    exclText.textContent = names.length ? `Patterns without ${names.length > 2 ? `${names.length} places` : names.join(', ')}` : 'Patterns: every place';
    exclBtn.classList.toggle('is-on', names.length > 0);
  };
  const paintExcl = () => {
    const needle = exclFind.value.trim().toLowerCase();
    const shown = places.filter((p) => !needle || p.name.toLowerCase().includes(needle));
    replace(exclList, shown.length ? shown.map((p) => h('label', { class: 'check' },
      h('input', { type: 'checkbox', checked: excluded.has(p.id), onchange: (e) => { if (e.target.checked) excluded.add(p.id); else excluded.delete(p.id); paintExclText(); applyExclude(); } }),
      h('span', null, p.name), h('span', { class: 'faint excl-sub' }, placeSub(p)))) : h('p', { class: 'note' }, places.length ? 'No place has that name.' : `${car.name} has not driven to or from a saved place yet. Add places on the Places page to leave them out here.`));
    paintExclText();
  };
  exclFind.addEventListener('input', paintExcl);
  exclBtn.addEventListener('click', () => {
    if (exclPop.matches(':popover-open')) { exclPop.hidePopover(); return; }
    exclPop.showPopover(); placePopover(exclPop, exclBtn, { align: 'start' });
  });
  exclPop.addEventListener('toggle', (e) => exclBtn.setAttribute('aria-expanded', String(e.newState === 'open')));
  paintExcl();

  const syncQuery = () => ctx.setQuery({ places: f.places || null, place_side: f.places && f.place_side !== 'any' ? f.place_side : null, q: f.q || null, min_distance: f.min_distance || null, min_speed: f.min_speed || null, source: f.source || null, flags: f.flags || null, efficiency: null, exclude: f.exclude || null });
  // a number a drive can have, or no filter (the server refuses one below 0)
  const amount = (el) => (el.value !== '' && Number(el.value) >= 0 ? el.value : '');
  // the list filters reload the list and its summary (not the patterns); the picks are of the old list
  let timer = 0;
  const apply = (now = false) => {
    clearTimeout(timer);
    timer = setTimeout(() => {
      const next = { places: placeSel.value, place_side: sideSel.value, q: textIn.value.trim(), min_distance: amount(distIn), min_speed: amount(speedIn), source: sourceSel.value, flags: flagSel.value };
      if (Object.keys(next).every((k) => next[k] === f[k])) return;
      Object.assign(f, next);
      syncQuery(); paintMoreCount();
      reloadList();
    }, now ? 0 : 350);
  };
  // places left out change only the patterns: the list and its picks stay
  const applyExclude = () => {
    f.exclude = [...excluded].join(',');
    syncQuery(); paintMoreCount();
    loadPatterns();
  };
  function reloadList() {
    clearPicks();
    paintSummary(null, 'loading');
    return table.reload(apiParams(), { asked: true });
  }
  function clearFilters() {
    placeSel.value = ''; sideSel.value = 'any'; textIn.value = ''; distIn.value = ''; speedIn.value = ''; sourceSel.value = ''; flagSel.value = '';
    apply(true);
  }
  // the bar's own: the places left out of the patterns too, so nothing on the page is narrowed any more
  const clearBtn = h('button', { class: 'btn btn--sm', type: 'button', onclick: () => {
    if (excluded.size) { excluded.clear(); paintExcl(); applyExclude(); }
    clearFilters();
  } }, icon('reset', 'ico--sm'), 'Clear filters');
  ctx.onCleanup(() => { clearTimeout(timer); if (exclPop.matches(':popover-open')) exclPop.hidePopover(); exclPop.remove(); });
  for (const el of [placeSel, sideSel, sourceSel, flagSel]) el.addEventListener('change', () => apply(true));
  for (const el of [textIn, distIn, speedIn]) el.addEventListener('input', () => apply());

  // the filters used less often: in the bar on a wide screen, folded into "More filters" on a phone
  const moreFilters = [
    h('label', { class: 'filter filter--num', cover: 'drives.filter.min_distance' }, h('span', null, 'At least'), distIn, h('span', { class: 'faint' }, unitLabel('distance'))),
    h('label', { class: 'filter filter--num', cover: 'drives.filter.min_speed' }, h('span', null, 'Average at least'), speedIn, h('span', { class: 'faint' }, unitLabel('speed'))),
    sourceSel, flagSel,
    h('span', { class: 'filter filter-excl', cover: ['ds.filter.exclude_locations', 'ds.filter.exclude_locations.hint'] }, exclBtn),
  ];
  const moreCount = h('span', { class: 'drv-more-count' });
  const moreBody = h('div', { class: 'drv-more-body' });
  const moreBox = h('details', { class: 'drv-more' }, h('summary', { class: 'btn drv-more-sum' }, 'More filters', moreCount, icon('chev-d', 'ico--sm drv-more-chev')), moreBody);
  const filters = h('div', { class: 'filter-bar drives-filters' },
    h('span', { class: 'filter filter-place', cover: 'drives.filter.geofence' }, icon('pin', 'ico--sm'), placeSel, sideSel),
    h('label', { class: 'field field--search', cover: 'drives.filter.location' }, icon('search'), textIn),
    moreFilters, filterHint);
  const tail = h('span', { class: 'filter-tail' });
  // how many of the folded filters are on, shown on the closed "More filters"
  const paintMoreCount = () => {
    const n = [f.min_distance, f.min_speed, f.source, f.flags, f.exclude].filter(Boolean).length;
    moreCount.textContent = n ? `${formatNumber(n)} on` : '';
    clearBtn.hidden = !n && !f.places && !f.q;
  };
  const layoutFilters = () => {
    if (document.documentElement.dataset.phone) { tail.remove(); moreBody.append(...moreFilters, filterHint); filters.append(moreBox, clearBtn); return; }
    moreBox.remove();
    tail.append(...moreFilters.slice(-2), clearBtn);
    filters.append(...moreFilters.slice(0, -2), tail, filterHint);
  };
  layoutFilters(); paintMoreCount();
  const phoneWatch = new MutationObserver(() => { layoutFilters(); placePicks(); });
  phoneWatch.observe(document.documentElement, { attributes: true, attributeFilter: ['data-phone'] });
  ctx.onCleanup(() => phoneWatch.disconnect());

  /* ---------- summary */
  const summary = h('section', { class: 'panel drives-summary', 'aria-label': 'Summary of the listed drives' });
  const dailyEl = h('div', { class: 'daily-chart-plot' });
  const dailyRead = h('span');
  let perDay = [];
  const dailyCsv = csvButton({ onClick: () => downloadCsv(csvFilename(car.name, 'drives-per-day'), perDay,
    [column('Day', 'date'), column('Drives', 'count'), column('Distance', 'distance_km', 'distance'), column('Energy', 'energy_kwh', 'energy')]) });
  // the summary follows the list: loading while it loads, a dash and "could not be loaded" when it fails
  const paintSummary = (s, st = null) => {
    s = s || {};
    const none = !s.count;
    const why = st === 'loading' ? 'Loading' : st === 'error' ? 'Could not be loaded' : 'No drive matches';
    const blank = st != null || none;
    const measured = (s.count ?? 0) - (s.without_energy ?? 0);
    const noEnergy = !blank && measured <= 0;   // drives, and none knows its energy: unknown, not 0
    morphChildren(summary, [
      h('div', { class: 'drives-metrics' },
        metric('Drives', st ? null : s.count ?? 0, 'count', { why, explain: st === 'error' ? 'the list could not be loaded' : st ? 'loading the list' : none ? 'match the filters' : s.without_energy ? `${formatNumber(measured)} with energy, ${formatNumber(s.without_energy)} without` : 'all with energy' }),
        metric('Distance', blank ? null : s.distance_km, 'distance', { cover: 'drives.summary.distance', why, explain: 'sum of the listed drives' }),
        metric('Driving time', blank ? null : s.duration_ms, 'duration', { cover: 'drives.summary.duration', why, explain: 'from start to end of each drive' }),
        metric('Energy', blank || noEnergy ? null : s.energy_kwh, 'energy', { cover: 'drives.summary.energy', why: noEnergy ? 'No drive here recorded its energy' : why, explain: s.energy_estimated_kwh ? `${format(s.energy_measured_kwh, 'energy')} measured at the pack, ${format(s.energy_estimated_kwh, 'energy')} estimated (Tesla API alone or imported)` : 'measured at the pack, regen taken off' }),
        metric('Consumption', blank ? null : s.wh_per_km, 'efficiency', { cover: 'drives.summary.consumption', why: noEnergy ? 'No drive here recorded its energy' : why,
          explain: `energy over distance${s.without_energy ? ', drives with energy only' : ''}` }))]);
  };

  /* ---------- the list */
  const effBar = (d) => {
    const v = d.efficiency_pct;
    if (v == null) return h('span', { class: 'faint', title: d.wh_per_km == null ? noConsumptionWhy(d) : 'The car’s rated consumption is not known' }, '—');
    const bar = h('span', { class: ['eff-bar', v >= 90 && 'is-better'] }, h('i'));
    setVars(bar, { '--w': `${Math.max(4, Math.min(100, v / 2)).toFixed(1)}%` }); // (half the bar is as rated, the whole twice as good)
    return h('span', { class: 'eff' }, bar, h('span', { class: 'eff-val' }, format(v, 'percent')));
  };
  const outsideCls = (d) => ['temp-cell', d.outside_avg_c != null && (d.outside_avg_c < 5 ? 'is-cold' : d.outside_avg_c > 25 ? 'is-warm' : null)];
  // pick drives to see them together as a trip (the period from the first start to the last end)
  const picked = new Map();
  const pickText = h('span', { class: 'pick-text', 'aria-live': 'polite' });
  const pickTrip = h('a', { class: 'btn btn--sm btn--primary', href: '#' }, icon('flag', 'ico--sm'), 'Open as a trip');
  const pickBar = h('span', { class: 'pick-bar', hidden: true }, pickText, pickTrip,
    h('button', { class: 'btn btn--sm btn--ghost', type: 'button', onclick: () => { clearPicks(); } }, 'Clear'));
  // over the list on a wide screen; on a phone fixed above the tabs, in view whatever row was ticked (outside the page's
  // own boxes, which a fixed bar would be held in)
  const pickSlot = h('span', { class: 'pick-slot' });
  function placePicks() {
    const phone = !!document.documentElement.dataset.phone;
    pickBar.classList.toggle('pick-bar--dock', phone);
    (phone ? document.body : pickSlot).append(pickBar);
  }
  placePicks();
  ctx.onCleanup(() => pickBar.remove());
  function paintPicks() {
    const ds = [...picked.values()];
    pickBar.hidden = !ds.length;
    root.classList.toggle('has-picks', ds.length > 0);
    if (!ds.length) return;
    const from = Math.min(...ds.map((d) => d.start_ms));
    const ends = ds.map((d) => d.end_ms);
    const to = ends.some((e) => e == null) ? null : Math.ceil(Math.max(...ends) / 60000) * 60000;
    const km = ds.reduce((a, d) => a + (d.distance_km || 0), 0);
    pickText.textContent = `${formatNumber(ds.length)} picked · ${format(km, 'distance')}`;
    pickTrip.setAttribute('href', state.buildUrl('trip', { car: cid, period: { from, to } }));
    pickTrip.title = `The trip page for ${formatDate(from, tz, { year: 'auto', now: ctx.api.now() })}, ${formatTime(from, tz)} to ${to ? `${formatDate(to, tz, { year: 'auto', now: ctx.api.now() })}, ${formatTime(to, tz)}` : 'now'}, with everything in between`;
  }
  function clearPicks() {
    picked.clear();
    for (const b of table?.el.querySelectorAll('.pick input') || []) b.checked = false;
    paintPicks();
  }
  const columns = [
    { key: 'pick', label: '', cls: 'col-pick', csv: false, title: 'Pick drives to open them together as one trip', render: (d) => h('label', { class: 'pick', title: 'Pick this drive for a trip' },
      h('input', { type: 'checkbox', checked: picked.has(d.id), 'aria-label': `Pick the drive of ${formatDate(d.start_ms, tz, { year: 'auto', now: ctx.api.now() })}, ${formatTime(d.start_ms, tz)}`,
        onchange: (e) => { if (e.target.checked) picked.set(d.id, d); else picked.delete(d.id); paintPicks(); } })) },
    // the end under the start, with the flags: a cold battery, missing data, still driving
    { key: 'start', label: 'Start', cls: 'col-start', sort: 'start', firstDir: 'desc', cover: ['drives.table.date', 'drives.table.reduced_range'], title: 'Start, then end. A thermometer marks a cold battery, a warning sign missing data.', render: (d) => h('span', { class: 'cell-text' },
      // a drive under way the history has no row of yet (flags.provisional) has no page to open yet
      d.flags?.provisional ? h('span', { class: 'main', title: 'Under way: its page opens once the car’s logs are worked on' }, `${formatDate(d.start_ms, tz, { year: 'auto', now: ctx.api.now() })}, ${formatTime(d.start_ms, tz)}`)
        : h('a', { class: 'main', href: state.buildUrl('drive', { car: cid, drive: d.id }) }, `${formatDate(d.start_ms, tz, { year: 'auto', now: ctx.api.now() })}, ${formatTime(d.start_ms, tz)}`),
      h('span', { class: 'sub start-sub' }, d.end_ms && !d.flags?.in_progress ? `to ${formatTime(d.end_ms, tz)}` : h('span', { class: 'tag tag--live' }, 'driving now'),
        d.flags?.reduced_range ? h('span', { class: 'flag-ico', title: 'Cold battery: part of the charge was locked, so range and consumption read high' }, icon('thermo', 'ico--sm')) : null,
        d.flags?.gap_ms || framesLost(d) ? h('span', { class: 'flag-ico', title: d.flags.gap_ms ? `Data missing for ${formatDuration(d.flags.gap_ms)}` : 'Some frames were lost, but no long stretch' }, icon('warn', 'ico--sm')) : null)),
      csv: (d) => new Date(d.start_ms).toISOString() },
    // the start, and the destination on a line of its own: a long start never hides it
    { key: 'route', label: 'Route', cls: 'col-route col-grow', cover: ['drives.table.start', 'drives.table.destination', 'drives.table.link.geofence_start', 'drives.table.link.geofence_end'], render: (d) => h('span', { class: 'cell-text', title: noPlaces(d) ? 'No position is known for where this drive began or ended' : routeTitle(d) },
      noPlaces(d) ? h('span', { class: 'route' }, NO_PLACE)
        : [endLine(d.start), d.end && d.end_ms != null ? endLine(d.end, '→ ') : h('span', { class: 'route' }, h('span', { class: 'tl-arrow' }, '→ '), d.end_ms == null ? 'driving now' : '…')]),
      csv: (d) => (noPlaces(d) ? '' : `${placeText(d.start) || ''} → ${placeText(d.end) || ''}`) },
    { key: 'duration', label: 'Time', cls: 'col-time', num: true, sort: 'duration', cover: 'drives.table.duration', render: (d) => formatDuration(d.duration_ms) },
    // a narrow table and a phone's card have no Time column: the time goes under the distance
    { key: 'distance', label: 'Distance', num: true, sort: 'distance', cover: 'drives.table.distance', render: (d) => h('span', { class: 'cell-text cell-num' },
      h('span', { class: 'main' }, format(d.distance_km, 'distance')), h('span', { class: 'sub dist-time' }, formatDuration(d.duration_ms))) },
    { key: 'soc', label: 'Battery', num: true, cover: ['drives.table.soc_start', 'drives.table.soc_end'], render: (d) => h('span', { class: 'cell-text cell-num', title: d.outside_avg_c != null ? `Outside ${format(d.outside_avg_c, 'temperature')}` : null },
      h('span', null, `${format(d.start_soc_pct, 'percent')} → ${format(d.end_soc_pct, 'percent')}`),
      // a phone's card has no Outside cell: the temperature goes under the battery
      d.outside_avg_c != null ? h('span', { class: ['sub', 'soc-out', ...outsideCls(d)] }, `out ${format(d.outside_avg_c, 'temperature')}`) : null) },
    { key: 'outside', label: 'Outside', cls: 'col-outside', num: true, cover: 'drives.table.outside_temp', render: (d) => h('span', { class: outsideCls(d) }, format(d.outside_avg_c, 'temperature')) },
    { key: 'speed_max', label: 'Speed', cls: 'col-speed', num: true, sort: 'speed_max', cover: ['drives.table.speed_avg', 'drives.table.speed_max'], title: 'Average speed, then the top speed (the order sorts by the top speed)', render: (d) => h('span', { class: 'cell-text cell-num' },
      h('span', { class: 'main' }, format(d.speed_avg_kph, 'speed')), h('span', { class: 'sub' }, d.speed_max_kph != null ? `top ${format(d.speed_max_kph, 'speed')}` : '')) },
    { key: 'energy', label: 'Energy', num: true, sort: 'energy', cover: ['drives.table.energy', 'drives.table.power_max'], title: 'Energy from the pack, regen taken off; the peak power in each value’s title', render: (d) => h('span', { class: 'nowrap', title: d.power_max_kw != null ? `Peak power ${format(d.power_max_kw, 'power')}` : null }, d.energy_basis === 'estimated' ? h('span', { class: 'est-mark', title: 'Estimated: from the Tesla API\'s power readings (or an import), not measured at the pack' }, '≈ ') : null, format(d.energy_kwh, 'energy')) },
    { key: 'wh', label: 'Consumption', num: true, sort: 'wh_per_km', cover: 'drives.table.consumption', render: (d) => (d.wh_per_km == null ? h('span', { class: 'faint', title: noConsumptionWhy(d) }, '—') : format(d.wh_per_km, 'efficiency')) },
    { key: 'eff', label: 'Efficiency', num: true, cover: 'drives.table.efficiency', title: 'Rated consumption against this drive\'s consumption (100% = as rated)', render: effBar, csv: (d) => d.efficiency_pct },
  ];
  const table = dataTable(ctx, {
    title: 'Drives', icon: 'route', path, params: apiParams(), limit: 25, columns, sort: { key: 'start', dir: 'desc' }, csvName: 'drives', cls: 'drives-table',
    cover: ['drives.table', 'drives.table.link.details', 'drives.empty_states'], side: pickSlot,
    note: 'Energy is measured at the pack, regen taken off (≈ marks an estimate). Tick drives to open them together as a trip.',
    noteMore: `Drives whose energy is an estimate (Tesla API data alone, or imported) are marked ≈; open a row to see where its data came from (SMO, the Tesla API, an import) and its details. Efficiency is the rated consumption against the drive's own; a drive under ${format(CONSUMPTION_MIN_KM, 'distance')} is too short for either and shows "—". A thermometer by the end time marks a cold battery (part of the charge was locked, so range and consumption read high), a warning sign missing data. The CSV has every figure.`,
    rowTitle: srcTitle,
    rowHref: (d) => (d.flags?.provisional ? null : state.buildUrl('drive', { car: cid, drive: d.id })),
    reuseRows: true, // reloads every 2 s while a rebuild runs: a drive that did not change keeps its row
    onPage: (pg) => {
      if (pg.summary) paintSummary(pg.summary);
      // a picked drive as it is now: one under way has gone on, or ended, since it was ticked
      let seen = false;
      for (const d of pg.items || []) if (picked.has(d.id)) { picked.set(d.id, d); seen = true; }
      if (seen) paintPicks();
    },
    onError: () => paintSummary(null, 'error'),
    empty: () => {
      const active = activeFilters();
      return emptyState({ icon: 'route', title: 'No drives',
        text: active.length ? `No drive in the chosen period (${period.label}) passes every filter that is on: ${active.join('; ')}.` : `${car.name} did not drive in the chosen period (${period.label}). Pick a longer period.`,
        action: active.length ? h('button', { class: 'btn btn--sm', type: 'button', onclick: clearFilters }, icon('reset', 'ico--sm'), 'Clear filters') : null });
    },
  });

  // every list filter that is on, in words
  function activeFilters() {
    const side = { start: 'at the start', end: 'at the end', any: 'at the start or end' }[f.place_side] || 'at the start or end';
    const names = f.places ? f.places.split(',').map((id) => placeById.get(id)?.name || id).join(', ') : '';
    return [
      f.places && `place ${names} ${side}`,
      f.q && `text "${f.q}"`,
      f.min_distance && `at least ${format(toMetric(+f.min_distance, 'distance'), 'distance')}`,
      f.min_speed && `average at least ${format(toMetric(+f.min_speed, 'speed'), 'speed')}`,
      f.source && (FILTER_WORDS[f.source] || f.source),
      f.flags && ({ gap: 'with a gap', in_progress: 'in progress', reduced_range: 'cold battery' }[f.flags] || f.flags),
    ].filter(Boolean);
  }

  /* ---------- drives with missing data */
  const missingParams = () => ({ ...ctx.params, flags: 'gap,in_progress' });
  const incomplete = dataTable(ctx, {
    title: 'Drives with missing data', icon: 'warn', path, params: missingParams(), limit: 20, csvName: 'drives-missing-data', cls: 'missing-table',
    note: 'Drives that overlap a gap in the logs, or are still under way. Late logs fill them in by themselves; an admin can also rebuild the period from the stored logs. Nothing needs repairing by hand.',
    noteCover: 'drives.incomplete.note',
    // (the start opens the drive; its number is in the CSV)
    cover: ['drives.incomplete.table', 'drives.incomplete.id', 'drives.incomplete.start', 'drives.incomplete.end', 'drives.incomplete.distance', 'drives.incomplete.duration'],
    side: isAdmin() ? h('button', { class: 'btn btn--sm rebuild-btn', type: 'button', onclick: rebuild, title: 'Read the stored logs again for this period and rebuild drives, charges, states and stops' }, icon('reset', 'ico--sm'), 'Rebuild the period') : null,
    columns: [
      { key: 'start', label: 'Start', render: (d) => { const t = `${formatDate(d.start_ms, tz, { year: 'auto', now: ctx.api.now() })}, ${formatTime(d.start_ms, tz)}`; return d.flags?.provisional ? h('span', { class: 'main' }, t) : h('a', { class: 'main', href: state.buildUrl('drive', { car: cid, drive: d.id }), title: 'Open this drive' }, t); }, csv: (d) => new Date(d.start_ms).toISOString() },
      { key: 'end', label: 'Last recorded', render: (d) => (d.end_ms ? formatTime(d.end_ms, tz) : 'still going'), csv: (d) => (d.end_ms ? new Date(d.end_ms).toISOString() : '') },
      { key: 'why', label: 'What is missing', render: (d) => (d.flags?.in_progress ? 'Under way; it ends when the next logs arrive'
        : d.flags?.gap_ms ? `No data for ${formatDuration(d.flags.gap_ms)} inside it${framesLost(d) ? ', and frames were lost' : ''}` : 'Some frames were lost, but no long stretch') },
      { key: 'distance', label: 'Distance', num: true, render: (d) => format(d.distance_km, 'distance') },
      { key: 'duration', label: 'Time', num: true, render: (d) => formatDuration(d.duration_ms) },
    ],
    reuseRows: true, // reloads with the list above on every `rows` event
    empty: () => emptyState({ icon: 'check', title: 'No drive is missing data', text: 'Every drive in this period has all its data.' }),
  });
  // a long rebuild goes on after its answer (status "running"), and after one that never came (a timeout): the page
  // follows it by the car's health and loads the lists again when it is over
  let rebuilding = false;
  async function rebuild(e) {
    if (rebuilding) return;
    rebuilding = true;
    const btn = e.currentTarget;
    btn.disabled = true;
    try {
      let r;
      try { r = await ctx.api.post(`cars/${encodeURIComponent(cid)}/rebuild`, ctx.params); }
      catch (err) { if (err.code !== 'timeout') throw err; r = { status: 'running' }; }
      if (r?.status === 'running') {
        flash('The rebuild takes a while and goes on by itself. This page loads the drives again when it is done.', { kind: 'info' });
        if (!await rebuildOver()) return;
        flash('The rebuild is over; the drives were loaded again.');
      } else if (r?.status === 'cancelled') flash('The rebuild was cancelled before it was done.', { kind: 'info' });
      else flash(`Rebuilt from ${formatNumber(r?.logs_read ?? 0)} stored logs.`);
      if (ctx.alive()) ctx.reload();
    } catch (err) { if (err.name !== 'AbortError') flash(`Could not rebuild: ${err.message}`, { kind: 'error' }); }
    finally { rebuilding = false; btn.disabled = false; }
  }
  /** Waits until no rebuild of the car is left: true then, false when the page was left first. */
  async function rebuildOver() {
    for (;;) {
      await new Promise((ok) => { setTimeout(ok, 3000); });
      if (!ctx.alive()) return false;
      // (a read that failed is asked again: the server may be busy with it)
      const hl = await ctx.api.get(`cars/${encodeURIComponent(cid)}/health`, null, { fresh: true }).catch(() => null);
      if (!ctx.alive()) return false;
      if (hl && !hl.rebuild_pending) return true;
    }
  }

  /* ---------- driving patterns */
  let now = null;
  // a day's bar opens the drives of that day; a finger's first tap shows its figures, a second one on the same day opens it
  let dayAt = null, dayTapped = null, byTouch = false;
  // (not every browser says it of a click; a mouse says so as it moves, before the chart hears it)
  for (const type of ['pointerdown', 'pointermove']) dailyEl.addEventListener(type, (e) => { byTouch = e.pointerType === 'touch'; }, true);
  // what the bar pointed at is of, and what a press on it does: a finger is told once it tapped the day, not as it slides
  function paintDay(i) {
    const d = perDay[i];
    if (!d) return;
    replace(dailyRead, `${formatDate(Date.parse(`${d.date}T12:00:00Z`), 'UTC', { year: false })} · `, h('b', null, format(d.distance_km, 'distance')), ` · ${d.count} ${d.count === 1 ? 'drive' : 'drives'}`,
      !byTouch ? ' · click to open' : d.date === dayTapped ? ' · tap again to open' : '');
  }
  dailyEl.addEventListener('click', (e) => {
    const day = dayAt == null || !e.target.closest('.u-over') ? null : perDay[dayAt]?.date;
    if (!day) return;
    if (byTouch && day !== dayTapped) { dayTapped = day; paintDay(dayAt); return; }
    ctx.navigate(state.buildUrl('drives', { car: cid, period: dayRange(day, day, tz), query: { exclude: f.exclude || null } }));
  });
  let patternsAsk = 0;   // the newest question: an older one's late answer is for other places left out
  const patterns = h('section', { class: 'panel panel-pad patterns', 'aria-label': 'Driving patterns', cover: 'ds.empty_states' });
  async function loadPatterns() {
    const ask = ++patternsAsk;
    const old = () => ask !== patternsAsk || !ctx.alive();
    let s;
    try { s = await patternsRead(ctx, f); } catch (e) { if (!old()) replace(patterns, h('p', { class: 'note' }, `Patterns could not be loaded: ${e.message}`)); return; }
    if (old()) return;
    // per_day is every day of the car from the later of the period start and its first data to the end (or now)
    const days = s.per_day || [];
    const nDays = Math.max(1, s.days ?? days.length);
    // the energy is over the drives that know theirs; unknown, not 0, when there are drives and none does
    const without = s.without_energy ?? 0;
    const noEnergy = s.count > 0 && without >= s.count;
    const whyEnergy = noEnergy ? 'No drive here recorded its energy' : 'No drive';
    const energyWhat = noEnergy ? 'no drive here recorded its energy' : without ? `; ${formatNumber(without)} ${without === 1 ? 'drive' : 'drives'} without energy` : '';
    // the small bars: per day up to 62 days, per ISO week up to 434 days, else per month
    const unit = days.length > 434 ? 'month' : days.length > 62 ? 'week' : 'day';
    const groups = [];
    for (const d of days) {
      const [y, m, dd] = d.date.split('-').map(Number);
      const wk = unit === 'week' ? isoWeek(y, m, dd) : null;
      const key = unit === 'day' ? d.date : unit === 'month' ? d.date.slice(0, 7) : `${wk.year}-W${wk.week}`;
      let g = groups[groups.length - 1];
      if (!g || g.key !== key) { g = { key, count: 0, distance_km: 0, energy_kwh: 0 }; groups.push(g); }
      g.count += d.count || 0; g.distance_km += d.distance_km || 0; g.energy_kwh += d.energy_kwh || 0;
    }
    const sparkSpan = days.length ? `${formatDayKey(days[0].date, { weekday: false })} to ${formatDayKey(days[days.length - 1].date, { weekday: false })}` : '';
    const spark = (key) => {
      const max = Math.max(1e-9, ...groups.map((d) => d[key] || 0));
      return setVars(h('span', { class: 'spark', 'aria-hidden': 'true' }, groups.map((d) => { const i = h('i'); setVars(i, { '--h': `${((d[key] || 0) / max) * 100}%` }); return i; })), { '--n': groups.length });
    };
    const sparkWhat = (what) => (days.length ? `bars: ${what} per ${unit}, ${sparkSpan}` : 'no days in the period');
    const endMs = Math.min(ctx.params.to_ms ?? ctx.api.now(), ctx.api.now());
    const endDay = formatDate(endMs - 1, tz, { weekday: false });
    const top = (x) => (x?.kph != null ? h('a', { class: 'link', href: state.buildUrl('drive', { car: cid, drive: x.drive }) }, quantity(x.kph, 'speed')) : null);
    const bands = (s.speed_bands || []).filter((b) => b.to_kph > 0 && b.seconds > 0);
    const maxBand = Math.max(1e-9, ...bands.map((b) => b.share_pct || 0));
    // a drive still going has no destination: never a row here
    const dests = (s.top_destinations || []).filter((d) => d.place || !['Driving now', 'Data stopped here'].includes(d.label));
    const maxDest = Math.max(1, ...dests.map((d) => d.count));
    const left = [...excluded].map((id) => placeById.get(id)?.name).filter(Boolean);
    const bandLabel = (b) => (b.to_kph == null ? `${format(b.from_kph, 'speed', { digits: 0 })} and over`
      : `${formatNumber(convert(b.from_kph, 'speed'), { maximumFractionDigits: 0 })}–${format(b.to_kph, 'speed', { digits: 0 })}`);
    perDay = days;
    // the buttons read what the last drawing had, as a drawing again keeps the buttons that look the same
    now = { s: noEnergy ? { ...s, energy_kwh: null } : s, nDays, bands, dests };
    const csvSmall = (name, rows, cols) => csvButton({ onClick: () => downloadCsv(csvFilename(car.name, name), rows(), cols) });
    // Drawn again on every `rows` event (every second while a rebuild runs): morphChildren changes only the texts and
    // attributes that differ (the figures of a drive still going), so the panel keeps its elements, its height and its
    // chart, and the whole-pixel snap has nothing to measure over the panel. The chart, its reading and its CSV are
    // drawn once and kept (keepEl).
    // a kept part that is not in the panel now (after an error took its place) goes in whole, as on the first drawing
    const keep = (el, name) => { if (!patterns.contains(el)) el.remove(); return keepEl(el, name); };
    holdScroll(patterns);
    morphChildren(patterns, [
      h('div', { class: 'panel-head' }, h('h2', { class: 'panel-title' }, icon('stats'), 'Driving patterns'),
        h('span', { class: 'faint patterns-scope' }, left.length ? `${period.label}, without drives to or from ${left.join(', ')} (the 30 and 7 day top speeds count every drive; the list filters do not apply here)` : `${period.label}, every drive (the list filters do not apply here)`),
        csvSmall('drive-patterns', () => [{ ...now.s, ...{ distance_per_day_km: now.s.count ? (now.s.distance_km || 0) / now.nDays : null, energy_per_day_kwh: now.s.count && now.s.energy_kwh != null ? now.s.energy_kwh / now.nDays : null } }], [
          column('Drives', 'count'), column('Distance', 'distance_km', 'distance'), column('Energy', 'energy_kwh', 'energy'), column('Median drive', 'median_distance_km', 'distance'),
          column('Distance per day', 'distance_per_day_km', 'distance'), column('Energy per day', 'energy_per_day_kwh', 'energy'),
          column('Top speed in the period', (r) => r.max_speed?.period?.kph, 'speed'), column('Top speed, last 30 days', (r) => r.max_speed?.last_30d?.kph, 'speed'), column('Top speed, last 7 days', (r) => r.max_speed?.last_7d?.kph, 'speed'),
          column('Projected per month', (r) => r.projection?.per_month_km, 'distance'), column('Projected per year', (r) => r.projection?.per_year_km, 'distance'), column('Projection basis (days)', (r) => r.projection?.basis_days), column('Drives without energy', 'without_energy')])),
      s.count ? null : h('p', { class: 'note warn patterns-empty' }, left.length ? `No drive in the chosen period (${period.label}) once ${left.join(', ')} ${left.length === 1 ? 'is' : 'are'} left out. Leave fewer places out to see patterns.` : `${car.name} did not drive in the chosen period (${period.label}), so there are no patterns. Pick a longer period.`,
        left.length ? [' ', h('button', { class: 'btn btn--sm', type: 'button', onclick: () => { excluded.clear(); paintExcl(); applyExclude(); } }, 'Leave nothing out')] : null),
      h('div', { class: 'pattern-grid' },
        h('div', { class: 'metric', cover: 'ds.stat.drive_count' }, h('span', { class: 'metric-label' }, 'Drives'), h('span', { class: 'metric-value' }, formatNumber(s.count || 0)), spark('count'), h('span', { class: 'explain' }, sparkWhat('drives'))),
        h('div', { class: 'metric', cover: 'ds.stat.distance_total' }, h('span', { class: 'metric-label' }, 'Distance'), h('span', { class: 'metric-value' }, s.count ? quantity(s.distance_km, 'distance') : '—'), spark('distance_km'), h('span', { class: 'explain' }, sparkWhat('distance'))),
        h('div', { class: 'metric', cover: 'ds.stat.energy_total' }, h('span', { class: 'metric-label' }, 'Energy'), h('span', { class: 'metric-value' }, s.count && !noEnergy ? quantity(s.energy_kwh, 'energy') : '—'), spark('energy_kwh'), h('span', { class: 'explain' }, noEnergy ? energyWhat : `${sparkWhat('energy at the pack')}${energyWhat}`)),
        metric('Typical drive', s.median_distance_km, 'distance', { cover: 'ds.stat.median_distance', explain: 'median: half are shorter', why: 'No drive' }),
        metric('Per day', s.count ? (s.distance_km || 0) / nDays : null, 'distance', { cover: 'ds.stat.distance_per_day', explain: days.length ? `over ${formatNumber(nDays)} ${nDays === 1 ? 'day' : 'days'} (from the period start or the first data, up to the last data); days without driving count as 0` : 'no recorded days in the period', why: 'No drive' }),
        metric('Energy per day', s.count && !noEnergy ? (s.energy_kwh || 0) / nDays : null, 'energy', { cover: 'ds.stat.energy_per_day', explain: 'driving energy over the same days', why: whyEnergy }),
        metric('Top speed', top(s.max_speed?.period), null, { cover: 'ds.stat.max_speed_period', explain: 'in the period; opens that drive', why: 'No drive' }),
        metric('Top speed, 30 days', top(s.max_speed?.last_30d), null, { cover: 'ds.stat.max_speed_30d', explain: `in the 30 days to ${endDay}, whatever the period; every drive counts`, why: 'No drive in those days' }),
        metric('Top speed, 7 days', top(s.max_speed?.last_7d), null, { cover: 'ds.stat.max_speed_7d', explain: `in the 7 days to ${endDay}, whatever the period; every drive counts`, why: 'No drive in those days' }),
        metric('Per month', s.projection?.per_month_km, 'distance', { cover: 'ds.stat.monthly_mileage', explain: s.projection?.basis_days ? `projected from the same ${formatNumber(Math.round(s.projection.basis_days))} days` : 'projected', why: 'Not enough driving to project' }),
        metric('Per year', s.projection?.per_year_km, 'distance', { cover: 'ds.stat.annual_mileage', explain: 'projected at the same rate', why: 'Not enough driving to project' })),
      h('div', { class: 'daily-chart' }, h('div', { class: 'daily-chart-head' }, h('span', null, getAccountZone() ? 'Distance per day, in your own days' : "Distance per day, in the car's days"), h('span', { class: 'daily-chart-side' }, keep(dailyRead, 'daily-read'), keep(dailyCsv, 'daily-csv'))), keep(dailyEl, 'daily-plot')),
      h('div', { class: 'pattern-lists' },
        h('div', { cover: 'ds.chart.speed_histogram' }, h('div', { class: 'list-head' }, h('h3', { class: 'list-title' }, 'Time at each speed'),
          csvSmall('drive-speed-bands', () => now.bands, [column('From', 'from_kph', 'speed'), column('To', 'to_kph', 'speed'), column('Time (s)', 'seconds'), column('Share', 'share_pct', 'percent')])),
          bands.length ? h('ul', { class: 'hbars' }, bands.map((b) => {
            const bar = h('i'); setVars(bar, { '--w': `${((b.share_pct || 0) / maxBand) * 100}%` });
            return h('li', null, h('span', { class: 'hbar-label' }, bandLabel(b)), h('span', { class: 'hbar' }, bar), h('span', { class: 'hbar-val' }, `${shareText(Math.max(b.share_pct || 0, 0.001) / 100)} · ${formatDuration(b.seconds * 1000)}`));
          })) : h('p', { class: 'note' }, 'No driving in the period.'),
          h('p', { class: 'note' }, 'Counted second by second while driving, from 1 Hz speed.')),
        h('div', { cover: 'ds.chart.top_destinations' }, h('div', { class: 'list-head' }, h('h3', { class: 'list-title' }, 'Most frequent destinations'),
          csvSmall('drive-destinations', () => now.dests, [column('Destination', 'label'), column('Place id', 'place'), column('Drives', 'count')])),
          dests.length ? h('ul', { class: 'hbars' }, dests.map((d) => {
            const bar = h('i'); setVars(bar, { '--w': `${(d.count / maxDest) * 100}%` });
            return h('li', null, d.place ? h('a', { class: 'hbar-label link', href: state.buildUrl('drives', { car: cid, period: state.current().period, query: { places: d.place, place_side: 'end' } }), title: `${d.label}: show the drives to this place` }, h('span', { class: 'two-lines' }, d.label)) : h('span', { class: 'hbar-label', title: d.label }, h('span', { class: 'two-lines' }, d.label)),
              h('span', { class: 'hbar' }, bar), h('span', { class: 'hbar-val' }, `${formatNumber(d.count)} ${d.count === 1 ? 'drive' : 'drives'}`));
          })) : h('p', { class: 'note' }, s.count > 0 ? 'No drive of the period ended at a place with a name.' : 'No destination in the period.'),
          h('p', { class: 'note' }, 'Where each drive ended. A saved place opens its drives; an address is not a place yet.')))]);

    // distance per day
    const xs = days.map((d) => Date.parse(`${d.date}T12:00:00Z`));
    const best = days.reduce((a, d) => (d.distance_km > (a?.distance_km ?? -1) ? d : a), null);
    const idle = () => replace(dailyRead, best ? ['busiest day ', h('b', null, format(best.distance_km, 'distance'))] : 'no driving');
    idle();
    dailyEl.hidden = !days.length;
    if (days.length) barChart(dailyEl, ctx, { t_ms: xs, values: days.map((d) => d.distance_km), kind: 'distance', tz: 'UTC', label: 'Distance driven on each day of the period, as bars', onCursor: (i) => { dayAt = i ?? null; if (i == null) { dayTapped = null; idle(); return; } paintDay(i); } });
  }

  // a drive started or ended: load the lists and patterns again, a moment after the first word of it (so a burst
  // loads once, and words that keep coming, every second during a rebuild, never put the load off)
  let rowsTimer = 0;
  const reloadSoon = () => {
    if (rowsTimer) return;
    rowsTimer = setTimeout(() => { rowsTimer = 0; if (!ctx.alive()) return; ctx.movePeriod(); table.reload(apiParams()); incomplete.reload(missingParams()); loadPatterns(); }, 2000);
  };
  ctx.events('rows', (ev) => {
    if (ev.data?.car && ev.data.car !== cid) return;
    reloadSoon();
  });
  // the car began or stopped driving by its live values (before the history has a row of it): the first page shows
  // a drive under way from those values (flags.provisional), so the lists load again then too. (A `now` event carries
  // the state only when it changed; the first one seen may be a change from driving.)
  let liveState = null;
  ctx.events('now', (ev) => {
    const st = ev.data?.car === cid ? ev.data.now?.state : null;
    if (typeof st !== 'string' || st === liveState) return;
    const was = liveState;
    liveState = st;
    if (was == null || was === 'driving' || st === 'driving') reloadSoon();
  });
  ctx.onCleanup(() => clearTimeout(rowsTimer));

  replace(root,
    cover(pageHead({ eyebrow: car.name, title: 'Drives', sub: [period.label, `times in ${tz.replace(/_/g, ' ')}`],
      actions: [h('button', { class: 'btn head-car', type: 'button', onclick: openCarSwitcher, cover: ['drives.filter.car', 'ds.filter.car'] }, icon('car'), 'Switch car'), h('a', { class: 'btn', href: ctx.link('trip') }, icon('flag'), 'This period as a trip')] }), ['drives.filter.time_range', 'ds.filter.time_range']), // the period is the top bar's picker
    filters, summary, table.el, patterns, incomplete.el, exclPop);
  paintSummary(null, 'loading');

  try { await Promise.all([table.ready, loadPatterns(), incomplete.ready]); } catch (e) { ctx.fail(e); return; }
  ctx.ready();
}
