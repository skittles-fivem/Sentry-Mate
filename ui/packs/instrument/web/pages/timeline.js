// Timeline (/cars/{car}/timeline): everything the car did in the period, as one strip and one list:
// drives, charges, parked spells (asleep, awake and unknown time apart), gaps (with their reason) and
// software updates. Newest first, paged by cursor. Filters: kinds, a place, and a text that only hides
// rows (it never changes their figures). Every row links to its detail, to Trip for its exact span, and
// to the place editor for the places it shows. The strip's answer folds short spans into their neighbour
// (GET /activity); its CSV asks for every one (full=1). Live: "rows" events that reach the period build the
// page again, with as many entries as were loaded; so do Back and Forward. Each log sends one: for those alone the page
// is built again every two minutes at most (at once when the car's state changed, or for another kind of change).

import * as state from '../shared/state.js';
import { h, replace, cover } from '../shared/dom.js';
import { format } from '../shared/units.js';
import { formatTime, formatDate, formatDuration, dayKey, periodMoves } from '../shared/time.js';
import { formatNumber } from '../shared/i18n.js';
import { downloadCsv, timeColumn, csvFilename } from '../shared/csv.js';
import { usualRows } from '../shared/live.js';
import { get as apiGet } from '../shared/api.js';
import { icon } from '../core/icons.js';
import { pageHead, panel, csvButton } from '../core/page.js';
import { activityStrip, KINDS as STRIP_KINDS } from '../core/strip.js';
import { openCarSwitcher } from '../core/carswitch.js';
import { emptyState, errorWords } from '../core/states.js';
import { flash } from '../core/flash.js';
import { when, ago, statePill, placeText, noPlaces, NO_PLACE, dateTime, date, joinParts, lastKnown } from '../core/fmt.js';
import { srcText, srcTitle, isImported, hasKind } from '../core/source.js';
import { firstReads, takeLeftList, timelineFilters, timelineStatesRead, timelineActivityRead, timelineOverlapsRead, timelineQuery, timelineList, TIMELINE_PAGE as PAGE } from '../core/first-reads.js';

export const id = 'timeline';
export const css = true;
// the states, the strip, the overlaps and the first page of entries, as mount() asks for them
export const prefetch = (ctx) => firstReads('timeline', ctx);

// (in the order of TIMELINE_KINDS, core/first-reads.js)
const KIND = {
  drive: { word: 'Drive', plural: 'Drives', icon: 'route', state: 'driving' },
  charge: { word: 'Charge', plural: 'Charges', icon: 'bolt', state: 'charging' },
  parked: { word: 'Parked', plural: 'Parked', icon: 'park', state: 'parked' },
  gap: { word: 'Gap', plural: 'Gaps', icon: 'question', state: 'unknown' },
  update: { word: 'Update', plural: 'Updates', icon: 'chip', state: 'updating' },
  update_offered: { word: 'Update offered', plural: 'Updates offered', icon: 'chip', state: 'updating' },
  update_gone: { word: 'Update gone', plural: 'Updates gone', icon: 'chip', state: 'updating' },
  health_test: { word: 'Battery health test', plural: 'Battery health tests', icon: 'battery', state: 'charging' },
};
const KIND_COUNT = Object.keys(KIND).length;
// The filter's choices: one is on at a time. What happened to an update (installed, offered, gone) is one choice.
const CHOICES = [
  { kinds: ['drive'], word: 'Drives' }, { kinds: ['charge'], word: 'Charges' }, { kinds: ['parked'], word: 'Parked' }, { kinds: ['gap'], word: 'Gaps' },
  { kinds: ['update', 'update_offered', 'update_gone'], word: 'Updates' }, { kinds: ['health_test'], word: 'Battery tests' },
];
const GAP = {
  no_log: 'No log arrived for this time.',
  arriving: 'A log arrived for this time and is being added.',
  not_recorded: 'Recording was paused on the CAN Bridge.',
  failed_check: 'A log failed its check, so its data is not used.',
  unreadable: 'A log could not be read, so its data is not used.',
  other_vin: 'A log names another car’s VIN, so its data is not used.',
  dropped_frames: 'The log lost frames here.',
};
const AWAKE_WORD = {
  sentry: 'Sentry', keep_climate_on: 'keep climate', keep_climate_dog: 'dog mode', keep_climate_camp: 'camp mode', user_present: 'someone in or near the car',
  preconditioning_cabin: 'cabin preconditioning', preconditioning_battery: 'battery preconditioning', charging: 'charging', keep_warm: 'battery kept warm',
  door_open: 'a door open', accessory_power: 'keep accessory power', service_mode: 'service mode', service_mode_plus: 'Service Mode Plus', software_update: 'a software update',
};

const FP_MODULE = { vcfront: 'front body controller', bms: 'battery management', dir: 'rear drive unit', dif: 'front drive unit' };
// the sources that name such an update: a live input (the version it reported within a day after it) or an import
const FP_NAMED = {
  teslamate_local: 'named from local TeslaMate', teslafi_api: 'named from TeslaFi', tesla_api: 'named from the Tesla API',
  // the import sources: an imported update of the same install (TeslaMate's or TeslaFi's update history)
  teslamate: 'named from TeslaMate\'s update history', teslafi: 'named from TeslaFi\'s history',
};
// the place editor for a point: an existing place opens for editing, else a new one starts there
const placeHref = (p) => (p?.place?.id ? state.buildUrl('places', { query: { place: p.place.id } })
  : p?.lat != null ? state.buildUrl('places', { query: { lat: p.lat.toFixed(5), lon: p.lon.toFixed(5), new: 1 } }) : null);
function placeLink(p, extra = null) {
  const text = placeText(p);
  if (!text) return null;
  const href = placeHref(p);
  return href ? h('a', { class: 'tl-place-link', href, title: p.place ? `Edit the place ${p.place.name}` : 'Make this spot a place' }, text, extra) : h('span', null, text);
}
const sign = (v, kind) => (v == null ? null : format(v, kind, { sign: true }));

/**
 * One timeline row (also used by Car overview for today's list). r: a /timeline row. opts: { car, tz,
 * compact }. The row's time opens Trip for exactly its span; its title opens the drive, charge or
 * software page; place names open the place editor.
 */
export function timelineRow(r, { car, tz, compact = false }) {
  const k = KIND[r.kind] || KIND.gap;
  const end = r.end_ms;
  const tripHref = state.buildUrl('trip', { car, period: { from: r.start_ms, to: end ?? null } });
  const detailHref = r.ref?.drive ? state.buildUrl('drive', { car, drive: r.ref.drive }) : r.ref?.charge ? state.buildUrl('charge', { car, charge: r.ref.charge })
    : r.ref?.update_offer ? `${state.buildUrl('software', { car })}#updates-offered` : r.kind === 'update' ? (r.detected_by === 'fingerprint' && r.ref?.update ? `${state.buildUrl('software', { car, period: { from: r.start_ms - 3600000, to: (r.end_ms ?? r.start_ms) + 3600000 } })}#fp-${r.ref.update}` : state.buildUrl('software', { car })) : null;
  const est = r.energy_basis === 'estimated';
  let title, detail;
  const bits = [];
  if (r.kind === 'drive') {
    const at = (p) => placeLink(p) || h('span', null, NO_PLACE);
    title = noPlaces(r) ? [h('span', null, NO_PLACE)] : [at(r.start), h('span', { class: 'tl-arrow', 'aria-hidden': 'true' }, ' → '), r.end && r.end_ms != null ? at(r.end) : h('span', null, r.end_ms == null ? 'driving now' : '…')];
    bits.push(format(r.distance_km, 'distance'), r.energy_delta_kwh != null ? `${format(-r.energy_delta_kwh, 'energy')} used${est ? ' (estimated)' : ''}` : null);
  } else if (r.kind === 'health_test') {
    // the discharge and the charge it is made of, with the energy of each
    const seg = (r.flags?.segments || []).map((x) => `${x.kind === 'charge' ? 'charge' : 'discharge'} ${formatDuration(x.end_ms - x.start_ms)}${x.energy_kwh != null ? `, ${format(x.energy_kwh, 'energy')} ${x.kind === 'charge' ? 'in' : 'out'}` : ''}`);
    const out = r.flags?.outcome;
    title = [h('span', null, out === 'ongoing' ? 'Service mode test, going on' : out === 'aborted' ? 'Service mode test, aborted' : 'Service mode test')];
    bits.push(...seg, r.flags?.nfp_before_kwh != null && r.flags?.nfp_after_kwh != null ? `full pack ${format(r.flags.nfp_before_kwh, 'energy')} → ${format(r.flags.nfp_after_kwh, 'energy')}` : null,
      r.flags?.service_health_pct != null ? `${formatNumber(r.flags.service_health_pct, { maximumFractionDigits: 1 })}% in Service mode` : null);
  } else if (r.kind === 'charge') {
    title = [h('span', null, 'Charging at '), placeLink(r.start) || h('span', null, 'an unknown spot')];
    bits.push(r.flags?.health_test ? 'part of the battery health test' : null, r.energy_delta_kwh != null ? `${format(r.energy_delta_kwh, 'energy')} added${est ? ' (estimated)' : ''}` : null, r.range_delta_km != null ? `${sign(r.range_delta_km, 'range')} range` : null,
      r.cost ? format(r.cost, 'money') : null);
  } else if (r.kind === 'parked') {
    title = [placeLink(r.start) || h('span', null, 'Parked')];
    const pm = r.parked_ms || {};
    const partly = pm.awake_vehicle_bus_only >= 60000 ? pm.awake_vehicle_bus_only : 0; // (under a minute says nothing)
    bits.push(pm.asleep ? `asleep ${formatDuration(pm.asleep)}` : null, pm.awake ? `awake ${formatDuration(pm.awake)}` : null,
      partly ? `partly awake ${formatDuration(partly)}` : null, pm.unknown ? `unknown ${formatDuration(pm.unknown)}` : null,
      r.energy_delta_kwh != null ? `${format(Math.abs(r.energy_delta_kwh), 'energy')} ${r.energy_delta_kwh > 0 ? 'more in the pack' : 'used'}${est ? ' (estimated)' : ''}` : null);
  } else if (r.kind === 'gap') {
    // where the gap began and, when the car moved, where it ended: both open the place editor
    const a = placeLink(r.start), b = r.end ? placeLink(r.end) : null;
    title = [a, a && b ? h('span', { class: 'tl-arrow', 'aria-hidden': 'true' }, ' → ') : null, b, a || b ? h('span', { class: 'tl-place' }, ' · ') : null,
      h('span', null, 'No data'), r.distance_km ? h('span', { class: 'tl-place' }, ` · moved ${format(r.distance_km, 'distance')}`) : null];
    bits.push(GAP[r.gap_reason] || 'No data for this time.', r.distance_km ? 'The car moved, but no drive was recorded.' : null);
  } else if (r.kind === 'update_offered' || r.kind === 'update_gone') {
    title = [h('span', null, r.version || 'An update')];
    bits.push(r.kind === 'update_gone' ? 'it waited and is gone without installing: last seen waiting, then first seen gone' : 'first seen waiting');
  } else if (r.detected_by === 'fingerprint') {
    // a "Tesla update installed" found from the modules' firmware fingerprints: named only once someone names it
    title = [h('span', { class: 'tl-fp' }, 'Tesla update installed'), h('span', { class: 'tl-place' }, ` · ${r.version || 'not named yet'}`)];
    // (the row runs from the last reading of the old firmware to the first of the new one: when, not how long)
    // (another source dated it: TeslaMate its install, any other the first reading of the new version)
    const by = r.flags?.dated_by;
    bits.push(by ? (r.duration_ms ? `until ${dateTime(end, tz)}` : 'first seen then') : end != null ? `some time between ${dateTime(r.start_ms, tz)} and ${dateTime(end, tz)}` : null,
      r.changed_modules?.length ? `changed: ${r.changed_modules.map((m) => FP_MODULE[m] || m).join(', ')}` : null,
      r.version_source === 'build_match' ? 'named from an earlier update with the same fingerprints'
        : r.version && r.named_by !== 'owner' && FP_NAMED[r.version_source] ? FP_NAMED[r.version_source] : !r.version ? 'the car does not send the version name; it can be named on Software' : null);
  } else {
    title = [h('span', null, 'Software update'), r.version ? h('span', { class: 'tl-place' }, ` · ${r.version}`) : null];
    // (only the readings around it are known: the row is the first one of the new version)
    const b = r.flags?.between_ms;
    if (b) bits.push(`first seen then, installed some time between ${dateTime(b[0], tz)} and ${dateTime(b[1], tz)}`);
  }
  if (r.soc_end_pct != null && r.kind !== 'gap' && r.kind !== 'update' && r.kind !== 'health_test') {
    // (a row cut by a gap, or imported, may have no battery % at its start: its end alone, never the end shown as both)
    bits.push(r.soc_delta_pct == null ? `${format(r.soc_end_pct, 'percent')} at the end`
      : `${format(r.soc_end_pct - (r.soc_delta_pct || 0), 'percent')} → ${format(r.soc_end_pct, 'percent')}`);
  }
  if (!compact) {
    if (r.range_end_km != null && r.kind !== 'gap') bits.push(`range ${format(r.range_end_km, 'range')}${r.range_delta_km != null && r.kind !== 'charge' ? ` (${sign(r.range_delta_km, 'range')})` : ''}`);
    if (r.outside_avg_c != null) bits.push(`${format(r.outside_avg_c, 'temperature')} outside`);
    if (r.odometer_km != null) bits.push(`odometer ${format(r.odometer_km, 'odometer')}`);
  }
  detail = joinParts(bits);
  const awake = r.kind === 'parked' && r.awake_reasons?.length ? r.awake_reasons.map((x) => AWAKE_WORD[x] || x.replace(/_/g, ' ')) : null;
  // an update offered or gone is seen at a moment, or between two, and one installed between two readings is shown at
  // the second: a moment has one time and no length
  const moment = ['update', 'update_offered', 'update_gone'].includes(r.kind) && end === r.start_ms;
  const t0 = formatTime(r.start_ms, tz), t1 = moment ? null : end ? formatTime(end, tz) : 'now';
  // where the entry's data came from is its hover title, not a line of its own
  return h('div', { class: ['tl-item', isImported(r) && !hasKind(r, 'smo') && !hasKind(r, 'tesla_api') && 'is-imported'], dataset: { state: k.state, kind: r.kind }, title: srcTitle(r) || null },
    h('a', { class: 'tl-time', href: tripHref, title: 'Open this span as a trip' },
      compact ? [h('span', null, t0), t1 ? h('span', { class: 'faint' }, ` – ${t1}`) : null] : [h('span', { class: 'tl-day' }, date(r.start_ms, tz)), h('span', null, t1 ? `${t0} – ${t1}` : t0)]),
    h('span', { class: 'tl-rail', 'aria-hidden': 'true' }, h('i')),
    h('div', { class: 'tl-body' },
      h('span', { class: 'title' },
        detailHref ? h('a', { class: 'tl-kind', href: detailHref, title: `Open the ${k.word.toLowerCase()}` }, icon(k.icon, 'ico--sm'), k.word) : h('span', { class: 'tl-kind' }, icon(k.icon, 'ico--sm'), k.word),
        h('span', { class: 'tl-what' }, title)),
      detail.length ? h('span', { class: 'detail' }, detail) : null,
      awake ? h('span', { class: 'detail tl-awake' }, `Kept awake by ${awake.join(', ')}`) : null),
    h('span', { class: 'tl-dur' }, moment || r.detected_by === 'fingerprint' ? '' : r.duration_ms != null ? formatDuration(r.duration_ms) : end ? formatDuration(end - r.start_ms) : ''),
    detailHref ? h('a', { class: 'row-chev', href: detailHref, 'aria-label': `Open the ${k.word.toLowerCase()}` }, icon('chev-r')) : h('span', { class: 'row-chev' }));
}

/**
 * A CSV of what the car did (Car overview, Timeline and Trip): asks for every span of the period as it is, not the
 * strip's answer, whose short drives, charges and stops are folded into the state beside them, and hands them to
 * `save`. A read of its own, not the page's: a page left or built again meanwhile does not stop the download.
 */
export async function activityCsv(button, carId, period, save) {
  if (button.getAttribute('aria-busy') === 'true') return;
  button.setAttribute('aria-busy', 'true');
  try {
    const act = await apiGet(`cars/${encodeURIComponent(carId)}/activity`, { ...period, full: 1 });
    save(act.items || []);
  } catch (e) {
    flash(`The CSV could not be made. ${errorWords(e).text}`, { kind: 'error' });
  } finally { button.removeAttribute('aria-busy'); }
}

export async function mount(ctx) {
  const { car, tz, period } = ctx;
  const cid = car.id;
  const from = period.from_ms, to = period.to_ms;
  const f = timelineFilters(ctx.query);
  const kinds = new Set(f.kinds);
  let placeId = f.place;
  let text = f.text;

  const root = h('div', { class: 'timeline-page', cover: ['shots.states', 'shots.timeline'] });
  replace(ctx.view, root);

  // The states, the strip, the overlaps and the entries load at once; each panel fills when its own answer is in
  // (a grey block keeps its place until then), so the list does not wait for the summary above it.
  const statesP = timelineStatesRead(ctx);
  const actP = timelineActivityRead(ctx);
  // spans where imported and live history both exist: only one side is listed for each
  const overlapsP = timelineOverlapsRead(ctx).then((r) => (r.items || []).filter((o) => (to == null || o.start_ms < to) && (from == null || o.end_ms > from))).catch(() => []);
  statesP.catch(() => {}); actP.catch(() => {}); // they fail the page below, as before
  const waitPanel = (title, ic, cls) => panel({ title, icon: ic, cls }, h('div', { class: 'skel skel--block', 'aria-hidden': 'true' }));

  // filters
  // every kind shows at first ("All"): a press on a choice shows it alone, a press on the one that is on shows all again
  const allKinds = () => kinds.size === KIND_COUNT;
  const everyKind = () => { for (const k of Object.keys(KIND)) kinds.add(k); };
  // (an address may name some of a choice's kinds alone, or more than one choice: each of them reads as on)
  const chosen = (c) => !allKinds() && c.kinds.some((k) => kinds.has(k));
  const kindBtns = h('div', { class: 'seg seg--grid', role: 'group', 'aria-label': 'Kinds of entry', cover: ['timeline.filter.action', 'timeline.table.column_filter'] },
    h('button', { class: 'seg-btn', type: 'button', title: 'Show every kind of entry', onclick: () => { if (allKinds()) return; everyKind(); reload(); } }, 'All'),
    CHOICES.map((c) => h('button', {
      class: 'seg-btn', type: 'button', dataset: { state: KIND[c.kinds[0]].state, kind: c.kinds[0] },
      onclick: () => {
        const on = chosen(c);
        kinds.clear();
        if (on) everyKind(); else for (const k of c.kinds) kinds.add(k);
        reload();
      },
    }, h('span', { class: 'dot' }), c.word)));
  const paintFilters = () => {
    [...kindBtns.children].forEach((b, i) => b.setAttribute('aria-pressed', String(i ? chosen(CHOICES[i - 1]) : allKinds())));
    clearBtn.hidden = allKinds() && !placeId && !text;
  };
  const clearBtn = h('button', { class: 'btn btn--sm', type: 'button', onclick: () => {
    clearTimeout(tt);
    everyKind(); placeId = ''; text = '';
    placeSel.querySelector('[data-from-link]')?.remove();
    placeSel.value = ''; textIn.value = '';
    reload();
  } }, icon('reset', 'ico--sm'), 'Clear filters');
  const placeSel = h('select', { class: 'select', 'aria-label': 'Place' }, h('option', { value: '' }, 'Every place'));
  // this car's own places (counted by this car, as Drives does): the ones it drove to or from or charged at; two that
  // share a name are told apart by their position
  ctx.api.list('places', { car: cid, sort: 'visits' }, { limit: 200 }).all().then((all) => {
    if (!ctx.alive()) return;
    const items = all.filter((p) => (p.counts?.drives || 0) + (p.counts?.charges || 0) > 0 || p.id === placeId);
    const twins = new Set(items.map((p) => p.name).filter((n, i, a) => a.indexOf(n) !== i));
    const label = (p) => (twins.has(p.name) && p.lat != null ? `${p.name} (${p.lat.toFixed(3)}, ${p.lon.toFixed(3)})` : p.name);
    placeSel.append(...items.map((p) => h('option', { value: p.id, selected: p.id === placeId }, label(p))));
    // a place from the link that is not in the list (removed): show it, so the select and the list agree
    if (placeId && !items.some((p) => p.id === placeId)) placeSel.append(h('option', { value: placeId, selected: true, dataset: { fromLink: '1' } }, 'The place in the link'));
  }).catch(() => {});
  placeSel.addEventListener('change', () => { placeId = placeSel.value; reload(); });
  const textIn = h('input', { class: 'input', type: 'search', value: text, placeholder: 'Hide rows without this text', 'aria-label': 'Text filter', title: 'Only hides rows; it never changes the figures of the rows it keeps.' });
  let tt = 0;
  textIn.addEventListener('input', () => { clearTimeout(tt); tt = setTimeout(() => { text = textIn.value.trim(); reload(); }, 300); });
  ctx.onCleanup(() => clearTimeout(tt));

  // state summary
  let cur = {};
  // Now: the car's own state (driving, charging, parked, asleep, unknown) from the live data, else /states
  const nowSlot = h('span', { class: 'metric-value' });
  const nowExplain = h('span', { class: 'explain' });
  const live = { ...(car.now || {}) };
  function paintNow() {
    const st = live.state || (cur.state === 'online' ? 'parked' : cur.state) || 'unknown';
    const since = live.since_ms ?? cur.since_ms;
    const old = lastKnown(live, ctx.api.now());
    replace(nowSlot, statePill(st, { lg: true, stale: old }));
    nowExplain.textContent = [since ? `since ${when(since, tz)}` : null, old && st !== 'unknown' ? `last known; no new data for over ${live.stale ? 'an hour' : 'a day'}` : null,
      st === 'unknown' ? 'no recent log, so the state is not known (not the same as asleep)' : null].filter(Boolean).join(' · ');
  }
  // When the page is built again for rows that changed. Every log says so, about once a minute while the car is awake,
  // and most start or end nothing: for those alone every LOGS_MS at most, the last one never lost. At once for another
  // kind of change, and when the car's state changed: the rows of a drive that ends come with a log, shortly before
  // its state or (with a live stream) after it.
  const LOGS_MS = 2 * 60_000, built = performance.now();
  let rt = 0, rtAt = 0, turned = false;
  const build = () => {
    rt = 0;
    if (!ctx.alive()) return;
    if (document.hidden) rt = setTimeout(build, 5000); // (nobody looks: once somebody does)
    else ctx.refresh();
  };
  const buildIn = (ms) => {
    const at = performance.now() + ms;
    if (rt && rtAt <= at) return;
    clearTimeout(rt);
    rtAt = at;
    rt = setTimeout(build, ms);
  };
  ctx.onCleanup(() => clearTimeout(rt));
  // heard from before the load on (the stream sends a change once). `car` may have been read a moment before that, so
  // /now is read as well, with what was heard meanwhile over its answer (drawn when it is in: the page does not wait)
  const heard = {};
  ctx.events('now', (ev) => {
    if (ev.data?.car !== cid || !ev.data.now) return;
    const was = live.state;
    Object.assign(heard, ev.data.now);
    Object.assign(live, ev.data.now);
    paintNow();
    if (live.state === was) return;
    if (rt) buildIn(2000); else turned = true;
  });
  ctx.api.get(`cars/${encodeURIComponent(cid)}/now`, null, { fresh: true }).then((n) => {
    if (!ctx.alive()) return;
    Object.assign(live, n, heard);
    paintNow();
  }, () => {});
  const summaryWait = waitPanel('States', 'park', 'tl-summary');
  const paintSummary = async () => {
    const states = await statesP;
    if (!ctx.alive()) return;
    const share = states.share_pct || {};
    cur = states.current || {};
    paintNow();
    const summary = panel({ title: 'States', icon: 'park', cls: 'tl-summary' },
      h('div', { class: 'figures' },
        h('div', { class: 'metric', cover: 'states.stat.current' }, h('span', { class: 'metric-label' }, 'Now'), nowSlot, nowExplain),
        h('div', { class: 'metric', cover: 'states.stat.last_change' }, h('span', { class: 'metric-label' }, 'Last change'), h('span', { class: 'metric-value metric-value--sm' }, states.last_change_ms ? when(states.last_change_ms, tz) : '—'), h('span', { class: 'explain' }, states.last_change_ms ? ago(states.last_change_ms) : '')),
        h('div', { class: 'metric', cover: 'states.stat.parked_pct' }, h('span', { class: 'metric-label' }, 'Parked'), h('span', { class: 'metric-value' }, format(share.parked, 'percent')), h('span', { class: 'explain' }, 'of the known time, not driving')),
        h('div', { class: 'metric' }, h('span', { class: 'metric-label' }, 'Asleep'), h('span', { class: 'metric-value' }, format(share.asleep, 'percent')), h('span', { class: 'explain' }, 'the car has gone quiet')),
        h('div', { class: 'metric' }, h('span', { class: 'metric-label' }, 'Awake'), h('span', { class: 'metric-value' }, format(share.awake, 'percent')), h('span', { class: 'explain' }, 'driving included')),
        h('div', { class: 'metric' }, h('span', { class: 'metric-label' }, 'Unknown'), h('span', { class: 'metric-value' }, format(share.unknown, 'percent')), h('span', { class: 'explain' }, 'no log, paused or failed check'))),
      h('p', { class: 'note' }, 'The shares overlap on purpose (parked time includes asleep time), so they need not add up to 100%.'));
    summaryWait.replaceWith(summary);
  };

  const stripWait = waitPanel('What the car did', 'timeline', 'tl-panel');
  const paintStrip = async () => {
    const act = await actP;
    if (!ctx.alive()) return;
    const stripFrom = from ?? (act.items?.[0]?.start_ms ?? to - 86400000);
    const stripCsv = csvButton({ onClick: (ev) => activityCsv(ev.currentTarget, cid, { from_ms: from ?? 0, to_ms: to }, (items) => downloadCsv(csvFilename(car.name, 'activity', period.label), items, [
      { label: 'State', value: (s) => (STRIP_KINDS[s.kind] || STRIP_KINDS.unknown).label },
      timeColumn('Start', 'start_ms', tz), timeColumn('End', 'end_ms', tz),
      { label: 'Duration (min)', value: (s) => (s.end_ms != null ? Math.round((s.end_ms - s.start_ms) / 60000) : null) },
      { label: 'Data from', value: (s) => srcText(s) },
    ])) });
    const strip = panel({ title: 'What the car did', icon: 'timeline', cls: 'tl-panel', side: [stripCsv], cover: ['states.chart.states', 'states.chart.legend'] },
      activityStrip(act.items || [], stripFrom, to, { tz, now: ctx.api.now(), size: 'lg', kinds: ['driving', 'charging', 'online', 'online_vehicle_bus_only', 'asleep', 'updating', 'unknown'] }),
      from == null && act.items?.length ? h('p', { class: 'note' }, `The whole history, from the first data on ${formatDate(stripFrom, tz, { year: true })}.`) : null);
    stripWait.replaceWith(strip);
  };

  // the list
  const list = h('div', { class: 'tl-list', role: 'list' });
  const count = h('span', { class: 'tbl-count' });
  const csvSlot = h('span', { class: 'tbl-csv' });
  const more = h('button', { class: 'btn btn--sm', type: 'button' }, icon('chev-d', 'ico--sm'), 'Show older entries');
  const footErr = h('span', { class: 'note warn', role: 'alert', hidden: true });
  const foot = h('div', { class: 'list-foot row', hidden: true }, footErr, more);
  const filters = () => ({ kinds: [...kinds], place: placeId, text });
  let pager = null, gen = 0, shown = 0, lastDay = null;
  let asked = 0; // entries asked for and not answered yet (a page left meanwhile cancels the read: they stay asked for)
  let goal = 0;  // and the entries the page being read again should have (Back, a live refresh)

  const dayHead = (ms) => h('div', { class: 'day-head', role: 'presentation' }, h('h3', null, formatDate(ms, tz, { weekday: 'long', year: true })));
  // the next page of entries; true when it was added
  async function loadMore(my, n = PAGE) {
    more.disabled = true;
    footErr.hidden = true;
    asked = n;
    try {
      const items = await pager.more();
      if (my !== gen || !ctx.alive()) return false;
      asked = 0;
      if (!shown) list.replaceChildren();
      for (const r of items) {
        const dk = dayKey(r.start_ms, tz);
        if (dk !== lastDay) { lastDay = dk; list.append(dayHead(r.start_ms)); }
        list.append(timelineRow(r, { car: cid, tz }));
      }
      shown += items.length;
      foot.hidden = pager.done;
      const word = shown === 1 ? 'entry' : 'entries';
      replace(count, `${formatNumber(shown)} `, pager.done ? word : [h('span', { class: 'tl-wide' }, `${word} `), 'so far']);
      if (!shown) {
        const names = [...kinds].map((k) => KIND[k].plural.toLowerCase());
        const kindWords = names.length > 1 ? `${names.slice(0, -1).join(', ')} or ${names[names.length - 1]}` : names[0];
        replace(list, emptyState({ icon: 'timeline', title: 'Nothing to show', text: text ? `No entry in this period contains "${text}".` : placeId ? 'Nothing happened at this place in the period.'
          : kinds.size < KIND_COUNT ? `No ${kindWords} in this period. Press All above, or pick a longer period.` : 'Nothing in this period. Pick a longer one.' }));
      }
      return true;
    } catch (e) {
      if (my !== gen || e.name === 'AbortError') return false;
      asked = 0;
      if (e.status === 400 && e.fields?.place && placeId) {
        foot.hidden = true;
        count.textContent = '';
        // a link to a place that no longer exists: say so and offer to drop that filter
        replace(list, emptyState({ icon: 'pin', warn: true, title: 'This place no longer exists', text: 'The link filters by a place that was removed or never existed, so nothing can be shown for it.',
          action: h('button', { class: 'btn btn--sm', type: 'button', onclick: () => { placeId = ''; placeSel.querySelector('[data-from-link]')?.remove(); placeSel.value = ''; reload(); } }, 'Show every place') }));
        return false;
      }
      const w = errorWords(e);
      if (shown) {
        // the entries on screen stay: the pager kept its place, so the button asks for the same page again
        footErr.textContent = `Older entries could not be loaded. ${w.text}`;
        footErr.hidden = false;
        return false;
      }
      foot.hidden = true;
      count.textContent = '';
      replace(list, h('div', { class: 'empty', role: 'alert' }, h('h3', null, w.title), h('p', null, w.text),
        h('button', { class: 'btn', type: 'button', onclick: () => reload() }, icon('reset'), 'Try again')));
      return false;
    } finally { more.disabled = false; }
  }
  more.addEventListener('click', () => loadMore(gen));
  // the list from its newest entry; left: with as many entries as it was left with (takeLeftList), most of them in the
  // first read
  async function reload(left = null) {
    const my = ++gen;
    shown = 0; lastDay = null; goal = left ? left.count() : 0;
    paintFilters();
    ctx.setQuery({ kinds: kinds.size === KIND_COUNT ? null : [...kinds].join(','), place: placeId || null, q: text || null });
    pager = timelineList(ctx, filters(), left?.first);
    replace(csvSlot, csvButton({ href: ctx.api.csvUrl(`cars/${encodeURIComponent(cid)}/timeline`, timelineQuery(ctx, filters())), filename: csvFilename(car.name, 'timeline', period.label) }));
    list.replaceChildren(...Array.from({ length: 4 }, () => h('div', { class: 'tl-item tl-skel', 'aria-hidden': 'true' }, h('span', { class: 'skel skel--text' }), h('span'), h('span', { class: 'skel skel--text' }))));
    let n = left?.first;
    while (await loadMore(my, n) && !pager.done && shown < (left ? left.count() : 0)) n = PAGE; // (the rest one page after the other)
    if (my === gen) goal = 0;
  }

  const help = h('details', { class: 'panel panel-pad tl-help' },
    h('summary', null, icon('question', 'ico--sm'), 'Why does a car stay awake?', icon('chev-d', 'ico--sm tl-help-chev')),
    h('ul', { class: 'help-list' },
      h('li', { cover: 'faq.no-sleep.log-timeline' }, h('b', null, 'What normal looks like. '), 'After a drive the car stays awake for a while, then the vehicle bus and the chassis bus go quiet and the row turns to asleep. Short awake spells while parked are normal (the car checks its 12 V battery).'),
      h('li', { cover: 'faq.no-sleep.state-image' }, h('b', null, 'Reading the strip. '), 'Hatched blue is asleep, solid blue is parked and awake, striped blue is partly awake (some of the car’s computers are still on), grey is unknown. A long solid stretch while parked means something kept the car awake; the parked row says what.'),
      h('li', { cover: 'faq.no-sleep.accessory' }, h('b', null, 'Accessory power. '), 'With accessory power kept on, the car stays awake even with nothing plugged in. Turn it off on the car if you do not need it.'),
      h('li', { cover: 'faq.no-sleep.mcu1' }, h('b', null, 'Older Model S and X. '), 'Cars with the older media computer sleep less deeply and wake more often; expect more awake time than on newer cars.'),
      h('li', { cover: 'faq.no-sleep.other-loggers' }, h('b', null, 'Other apps. '), 'Reading the car’s messages never keeps it awake. An app that asks Tesla’s servers for the car’s data can wake it; check the parked rows for awake spells when such an app runs.')));

  const ovNote = h('div', { class: 'tl-two', hidden: true });
  const paintOverlaps = async () => {
    const overlaps = await overlapsP;
    if (!ctx.alive() || !overlaps.length) return;
    // (one stretch is told with its times; of more, how many and what is shown, their times folded under it. Two
    // histories: live data and an import, or two imports)
    const live = overlaps.filter((o) => o.shown_source === 'live').length, n = overlaps.length;
    const told = (o) => `${dateTime(o.start_ms, tz)} to ${dateTime(o.end_ms, tz)}: ${o.shown_source === 'live' ? 'live data' : 'imported history'} is shown`;
    replace(ovNote, h('p', { class: 'note tl-legend-note warn' }, icon('info', 'ico--sm'), ' ',
      n === 1 ? `${told(overlaps[0])} (both exist)`
        : `${n} stretches have two histories: ${live === n ? 'the live data is shown' : live ? `live data is shown in ${live}, imported history in ${n - live}` : 'the imported history is shown'}`,
      '. ', h('a', { class: 'link', href: state.buildUrl('import') + '#overlaps' }, 'Choose which side in Import'), '.'),
    n > 1 ? h('details', { class: 'tbl-more tl-notes' }, h('summary', null, 'Show their times', icon('chev-d', 'ico--sm')), h('ul', null, overlaps.map((o) => h('li', null, told(o))))) : null);
    ovNote.hidden = false;
  };
  function notes() {
    const phone = !!document.documentElement.dataset.phone;
    const how = h('p', { class: 'note tl-legend-note' }, 'A time opens that span as a trip. A kind opens the drive, charge or software page. A place name opens the place editor. A gap is never counted as parked time. The text filter only hides rows; it never changes their figures.');
    const where = h('p', { class: 'note tl-legend-note tl-src-note', title: car.sources?.length ? `${car.name}, all its history: ${srcText(car)}` : null }, phone ? 'The page of a drive or charge says where its data came from.' : 'Hover an entry to see where its data came from; its own page has the details.');
    // (folded on a phone, as a table's longer note is: the entries begin on the first screen of the list)
    return phone ? [h('details', { class: 'tbl-more tl-notes' }, h('summary', null, 'More about this list', icon('chev-d', 'ico--sm')), how, where), ovNote] : [how, where, ovNote];
  }

  replace(root,
    cover(pageHead({
      eyebrow: car.name, title: 'Timeline', sub: [period.label, `times in ${tz.replace(/_/g, ' ')}`],
      actions: [h('button', { class: 'btn head-car', type: 'button', onclick: openCarSwitcher, cover: ['timeline.filter.car', 'states.filter.car'] }, icon('car'), 'Switch car')],
    }), ['timeline.control.time_range', 'states.control.time_range']), // the period is the top bar's picker
    h('div', { class: 'toolbar tl-filters' },
      h('div', { class: 'tl-kinds' }, kindBtns),
      h('span', { cover: ['timeline.filter.address'] }, placeSel),
      h('label', { class: 'field field--search' }, icon('search'), textIn), clearBtn),
    summaryWait, stripWait,
    h('section', { class: 'panel tl-rows', 'aria-label': 'Entries', cover: ['timeline.table', 'projects.dash', 'timeline.row.drive', 'timeline.row.charging', 'timeline.row.parking', 'timeline.row.missing', 'timeline.row.parking_gap_overlap', 'timeline.row.updating',
      'timeline.col.start', 'timeline.col.end', 'timeline.col.action', 'timeline.col.start_address', 'timeline.col.end_address', 'timeline.col.odometer', 'timeline.col.duration', 'timeline.col.distance', 'timeline.col.range', 'timeline.col.range_diff', 'timeline.col.energy_diff', 'timeline.col.soc', 'timeline.col.soc_diff', 'timeline.col.temp',
      'timeline.link.trip_span', 'timeline.link.slot_details', 'timeline.link.geofence_start', 'timeline.link.geofence_end', 'timeline.link.place_cells_other_rows'] },
    h('div', { class: 'tbl-bar' }, h('h2', { class: 'panel-title' }, icon('timeline'), h('span', null, 'Entries', h('span', { class: 'tl-wide' }, ', newest first'))), count, csvSlot),
    notes(), list, foot),
    help);

  // the page built for this address after this one (live, Back or Forward) loads as many entries (the page asked for just
  // now too)
  ctx.lists.set('Entries', { count: () => Math.max(shown + asked, goal) });
  // rows that changed outside the period leave the page alone. A period that ends now takes every later change, and an
  // entry that goes on past the period's end (the last parked spell) ends with a change after it.
  const reaches = ({ from_ms: a, to_ms: b }) => {
    if (from != null && b != null && b <= from) return false;
    return a == null || a < to || periodMoves(ctx.state.period) || (pager?.items || []).some((r) => r.end_ms == null || r.end_ms >= a);
  };
  // (heard from before the load on: rows that change while many entries load build the page again once it is ready)
  ctx.events('rows', (ev) => {
    if (ev.data?.car !== cid || !reaches(ev.data)) return;
    buildIn(turned || !usualRows(ev.data) ? 2000 : Math.max(2000, LOGS_MS - (performance.now() - built)));
  });

  // GET states or activity failing fails the page (as before)
  try {
    await Promise.all([paintSummary(), paintStrip(), paintOverlaps(), reload(takeLeftList(ctx, 'Entries', PAGE, 500))]);
  } catch (e) { ctx.fail(e); return; }
  if (!ctx.alive()) return;
  ctx.ready();
}
