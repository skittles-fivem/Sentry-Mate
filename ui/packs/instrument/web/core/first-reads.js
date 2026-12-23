// The first reads of the pages the router gets ready ahead: who builds their addresses, in one place.
//
// The router sends them beside the page's module, not after it (warm() in router.js), so a page opened on a slow line
// waits for its file and its data at once. The page's own mount() makes the same calls from the same functions: a call
// with other parameters would warm an answer nobody asks for, and read it twice.
//   firstReads(id, ctx)   sends the first reads of page `id` once per ctx and resolves to what they brought (null: the
//                         page has none here). ctx is the one prefetch(ctx) gets; its api only warms answers.
//   nowRead(ctx), listParams(ctx, f), ...   the reads and queries themselves, which the pages import
// This module is part of the core, which every page waits for: it imports no page, no chart or map code, only units and
// time. What a page reads once it knows an answer of these (a drive's route on the Overview) stays in the page's
// prefetch().

import { getUnits, toMetric, KM_PER_MI } from '../shared/units.js';
import { buckets } from '../shared/time.js';

const enc = encodeURIComponent;
const DAY = 86400000;
const carPath = (ctx) => `cars/${enc(ctx.car.id)}`;

// the old source filter words still work on the server: read them from an old address as the new ones
export const filterWord = (v) => ({ can: 'smo', teslamate: 'import:teslamate', all: '' }[v] ?? v ?? '');

/* ------------------------------------------------------------------ a list as it was left */

const LEFT_MOST = 500;       // rows asked for at once: the server's largest page
const LEFT_MOST_PHONE = 200; // on a phone, for a page drawn from nothing (Back, Forward)
/**
 * How a page's first read of the list `name` starts: as the reader left the list (ctx.leftLists, which the router fills
 * on Back, Forward and a live refresh), else with one page of it. first: the rows of the first read (at most `most`;
 * the reads after it ask for `limit` as ever); sort: { key, dir, by } or null (by: the API's word for key); count():
 * how many rows the reader had (the page still on screen while a live refresh builds the next: its rows now).
 */
export function leftList(ctx, name, limit, most = 0) {
  const l = ctx.leftLists?.[name];
  const cap = most || (!l?.now && globalThis.document?.documentElement.dataset.phone ? LEFT_MOST_PHONE : LEFT_MOST);
  return { first: Math.max(limit, Math.min(cap, l?.count || 0)), sort: l?.sort || null, count: l?.now || (() => l?.count || 0) };
}
/** The same for the list itself, once: made again on the page (other filters, say), it starts with one page. */
export function takeLeftList(ctx, name, limit, most = 0) {
  const left = leftList(ctx, name, limit, most);
  if (ctx.leftLists) delete ctx.leftLists[name];
  return left;
}
// the first read of the table called `name`, as core/table.js asks for it (sort: the table's own first order)
export const tableRead = (ctx, name, path, params, limit, sort = null) => {
  const left = leftList(ctx, name, limit), by = left.sort || sort;
  return ctx.api.pager(path, { ...params, ...(by ? { sort: by.by, dir: by.dir } : {}) }, { limit, first: left.first }).more();
};
const NEWEST = { by: 'start', dir: 'desc' };

/* ------------------------------------------------------------------ All cars (fleet) */

/** The orders of the list, each with the direction it starts in. */
export const FLEET_FIRST_DIR = { custom: 'asc', last_activity: 'desc', name: 'asc', soc: 'desc' };
// The list's order and filters: the address's, else the viewer's own order (pinned cars) or the last activity.
export function fleetFilters(q, prefs) {
  const own = prefs?.pinned_cars?.length || prefs?.car_order?.length;
  const sort = Object.hasOwn(FLEET_FIRST_DIR, q.sort || '') ? q.sort : own ? 'custom' : 'last_activity';
  return {
    sort, dir: (q.dir === 'asc' || q.dir === 'desc') && sort !== 'custom' ? q.dir : FLEET_FIRST_DIR[sort],
    state: ['driving', 'charging', 'parked', 'asleep', 'unknown'].includes(q.state) ? q.state : '', search: q.search || '',
  };
}
export const fleetQuery = (f) => ({ search: f.search.trim() || null, state: f.state || null, sort: f.sort, dir: f.dir });
/** Cars a page of the list has. */
export const FLEET_PAGE = 50;
// [the counts, the cars that need a look, the set-up (an admin's)]; boot.js sends the first two ahead of the modules.
// The side bar reads the counts too (core/frame.js), often first: its answer of the last seconds is this one. The set-up is
// never kept (its answer is no-store), so it is not read ahead: the page would ask again.
export const fleetTopReads = (ctx) => [
  ctx.api.get('fleet/summary', null, { maxAgeMs: 10000 }), ctx.api.page('fleet/attention', {}, { limit: 8 }),
  ctx.admin && !ctx.prefetching ? ctx.api.get('setup/status') : Promise.resolve(null),
];

/* ------------------------------------------------------------------ the Overview (car) */

export const nowRead = (ctx, opts) => ctx.api.get(`${carPath(ctx)}/now`, null, opts);
// the range series read: the ideal one beside the range the car shows when the viewer chose ideal, so a car that gives
// no ideal range (a Model 3/Y's CAN) shows the car's own range rather than nothing
const rangeFields = () => (getUnits().range === 'ideal' ? 'ideal_range_km,range_km' : 'range_km');
export const settingsRead = (ctx) => ctx.api.get('settings', null, { maxAgeMs: 300000 });
export const todayRead = (ctx) => {
  const dayStart = buckets(ctx.api.now() - 1, ctx.api.now(), 'day', ctx.tz)[0]?.start_ms;
  return ctx.api.page(`${carPath(ctx)}/timeline`, { from_ms: dayStart }, { limit: 30 });
};
// the charges are asked for from this long before the period (the server filters by their start): a slow charge that
// began days earlier may still reach into it
const CHARGE_LOOKBACK_MS = 7 * DAY;
// what the charging chart draws of a charge's curve, and of how many charges at most (the newest)
// (the supply's volts and amps: the line's of an AC charge, the charger's of a DC one)
const CHART_CURVE = { fields: 'power_kw,heater_kw,ac_volts_v,ac_amps_a,dc_volts_v,dc_amps_a', max_points: 400 };
export const CURVES_SHOWN = 10;
export const chartCurveRead = (ctx, id) => ctx.api.get(`${carPath(ctx)}/charges/${enc(id)}/curve`, CHART_CURVE);
// the period's figures, charts and strip: [statistics, series, activity, charges, the charges' curves in one answer]
export function windowReads(ctx, p = ctx.period) {
  const base = carPath(ctx);
  const from = p.from_ms ?? (ctx.api.now() - DAY), to = p.to_ms;
  const qs = { from_ms: from, to_ms: to };
  return Object.assign([
    ctx.api.get(`${base}/statistics`, { period: 'all', ...qs }),
    ctx.api.get(`${base}/series`, { fields: `soc_pct,${rangeFields()},pack_v,pack_a`, ...qs, max_points: 720 }),
    ctx.api.get(`${base}/activity`, qs),
    // (an estimated charge has no curve to draw)
    ctx.api.page(`${base}/charges`, { from_ms: from - CHARGE_LOOKBACK_MS, to_ms: to, not_logged: 'no' }, { limit: 12 }),
    ctx.api.get(`${base}/charging-stats/curves`, { ...qs, ...CHART_CURVE, last: CURVES_SHOWN }),
  ], { from, to });
}

/* ------------------------------------------------------------------ Drives */

// The list filters of the address, and the API query they make.
// a number from the address, or nothing: a word or a number past what a computer holds is not a filter
const numberOf = (v) => { const n = v === '' || v == null ? NaN : Number(v); return Number.isFinite(n) && n >= 0 ? String(v) : ''; };
export const driveFilters = (q) => ({
  places: q.places || '', place_side: q.place_side || 'any', q: q.q || '', min_distance: numberOf(q.min_distance), min_speed: numberOf(q.min_speed),
  source: filterWord(q.source), flags: q.flags || '', efficiency: 'plain', exclude: q.exclude || '', // (an old link's hill_corrected would show no figure at all)
});
export const drivesQuery = (ctx, f) => ({
  ...ctx.params,
  places: f.places || null, place_side: f.places ? f.place_side : null, q: f.q || null,
  // (the server refuses more than 1,000 km/h (and a distance of 100,000 km is no drive): a larger number asks for the most it takes, an empty list)
  min_distance_km: f.min_distance ? Math.min(1e5, +toMetric(+f.min_distance, 'distance').toFixed(3)) : null,
  min_avg_kph: f.min_speed ? Math.min(1e3, +toMetric(+f.min_speed, 'speed').toFixed(2)) : null,
  source: f.source || null, flags: f.flags || null, efficiency: f.efficiency,
});
export const drivePlacesRead = (ctx) => ctx.api.list('places', { car: ctx.car.id, sort: 'drives' }, { limit: 200 }).all();
export const patternsRead = (ctx, f) => ctx.api.get(`${carPath(ctx)}/drive-stats`, { ...ctx.params, exclude_places: f.exclude || null });

/* ------------------------------------------------------------------ one drive */

const driveBase = (ctx) => `${carPath(ctx)}/drives/${enc(ctx.state.drive)}`;
// speed bands of 10 in the viewer's own unit: 10 km/h, or 10 mph (16.09344 km/h)
export const driveRead = (ctx) => ctx.api.get(driveBase(ctx), { speed_band_kph: getUnits().distance === 'mi' ? 10 * KM_PER_MI : 10 });
export const trackRead = (ctx, opts) => ctx.api.get(`${driveBase(ctx)}/track`, { extensions: 'speed,power' }, opts);
// the range read: the ideal one beside the range the car shows when the viewer chose ideal, so a car that gives no
// ideal range (a Model 3/Y's CAN) shows the car's own range rather than nothing
export const seriesFields = () => ['speed_kph', 'power_kw', 'soc_pct', 'usable_soc_pct', ...(getUnits().range === 'ideal' ? ['ideal_range_km'] : []), 'range_km', 'energy_remaining_kwh', 'elevation_m', 'outside_c', 'cabin_c', 'setpoint_left_c', 'setpoint_right_c', 'odometer_km', 'tyre_fl_kpa', 'tyre_fr_kpa', 'tyre_rl_kpa', 'tyre_rr_kpa', 'lat', 'lon', 'accuracy_m', 'battery_heat_kw', 'climate', 'fan_level'];
// (by the drive's id: the server knows its span, so the series is asked for beside the drive, not after it)
export const seriesRead = (ctx, opts) => ctx.api.get(`${carPath(ctx)}/series`, { drive: ctx.state.drive, fields: seriesFields().join(','), max_points: 3600 }, opts);

/* ------------------------------------------------------------------ Charges */

// The filters of the address, and the API queries they make: base (the period and the cars), the list's and
// the statistics'.
/** A lowest value typed or from an address: what is no number, or below 0 (the server refuses it), is none. */
export const notNegative = numberOf;
// the most the server takes for a lowest cost and a shortest charging time (minutes): more is sent as this much, which
// no charge reaches either (the box and the address keep what was typed)
const COST_MOST = 1e9, MINUTES_MOST = 1e6;
const minutesOf = (f) => (f.min_dur ? Math.min(MINUTES_MOST, +f.min_dur) : null);
export const chargeFilters = (q) => ({
  // (`unpriced=1`, of an older address: the charges without a price too, beside those of a lowest cost)
  priced: ['yes', 'no'].includes(q.priced) ? q.priced : '',
  places: q.places || '', place_kind: q.place_kind || '', kind: q.kind || '', q: q.q || '', min_cost: q.priced === 'no' ? '' : notNegative(q.min_cost),
  unpriced: q.unpriced === '1' && !['yes', 'no'].includes(q.priced), min_dur: notNegative(q.min_dur), source: filterWord(q.source), flags: q.flags || '',
});
export const chargesBase = (ctx, carsParam) => ({ ...ctx.params, cars: carsParam });
export const chargesQuery = (ctx, f, carsParam) => ({
  ...chargesBase(ctx, carsParam), places: f.places || null, place_kind: f.place_kind || null, kind: f.kind || null, q: f.q || null,
  min_cost: f.min_cost !== '' ? Math.min(COST_MOST, +f.min_cost) : null, include_unpriced: f.min_cost !== '' && f.unpriced ? 'true' : null,
  priced: f.priced || null, min_duration_min: minutesOf(f), source: f.source || null, flags: f.flags || null,
});
export const chargeStatsQuery = (ctx, f, carsParam) => ({ ...chargesBase(ctx, carsParam), places: f.places || null, min_duration_min: minutesOf(f) });
export const chargePlacesRead = (ctx) => ctx.api.page('places', { sort: 'visits' }, { limit: 200 });
/** Which cars a page of several covers, by the address's `cars=`: `current` when it names none (every car not sold, or
 * every one when all are), `all` (the sold ones too), or the ones it names that are there. `param` is the server's
 * `cars=`. -> { chosen, ids, param } */
export function carsInView(word, fleet) {
  const chosen = !word || word === 'current' ? 'current' : word === 'all' ? 'all' : word.split(',').filter(Boolean);
  const kept = chosen === 'current' ? fleet.filter((c) => !c.sold) : [];
  const ids = typeof chosen === 'string' ? (kept.length ? kept : fleet).map((c) => c.id) : chosen.filter((id) => fleet.some((c) => c.id === id));
  return { chosen, ids, param: typeof chosen === 'string' ? chosen : ids.join(',') };
}
/** The words for them in a heading ('' for no car yet). */
export function carsWords({ chosen, ids }, fleet, count) {
  if (ids.length === 1) return fleet.find((c) => c.id === ids[0]).name;
  if (chosen === 'all' || (chosen === 'current' && ids.length === fleet.length)) return fleet.length ? `All ${count(fleet.length)} cars` : '';
  return chosen === 'current' ? `${count(ids.length)} cars, sold ones left out` : `${count(ids.length)} cars`;
}
export const chargeFleetRead = (ctx) => ctx.api.page('cars', { sort: 'name' }, { limit: 200 });
// the charging places' query, and the fast-charging curve of one car
export const placesQuery = (sp, cars) => ({ cars, from_ms: sp.from_ms, to_ms: sp.to_ms, places: sp.places, min_duration_min: sp.min_duration_min });
// the curve shows all of the car's DC sessions (as TeslaMate does) unless the address says the period's alone
// (?curve_span=period): no edges is all of the car's history, the period then a mark (its sessions are sent too,
// past the newest 200, and counted)
export const curveSpanOf = (q) => (q.curve_span === 'period' ? 'period' : 'all');
export const curveRead = (ctx, cid, f, span) => ctx.api.get(`cars/${enc(cid)}/charging-stats/dc-curve`, span === 'period'
  ? { from_ms: ctx.params.from_ms, to_ms: ctx.params.to_ms, places: f.places || null }
  : { places: f.places || null, mark_from_ms: ctx.params.from_ms, mark_to_ms: ctx.params.to_ms });

/* ------------------------------------------------------------------ one charge */

const chargeBase = (ctx) => `${carPath(ctx)}/charges/${enc(ctx.state.charge)}`;
export const CHARGE_FIELDS = ['power_kw', 'ac_line_kw', 'soc_pct', 'usable_soc_pct', 'range_km', 'battery_c', 'outside_c', 'heater_kw',
  'ac_volts_v', 'ac_amps_a', 'pilot_a', 'phases', 'limit_source', 'dc_volts_v', 'dc_amps_a', 'volts_v', 'amps_a'];
export const chargeRead = (ctx) => ctx.api.get(chargeBase(ctx));
export const chargeCurveRead = (ctx, opts) => ctx.api.get(`${chargeBase(ctx)}/curve`, { fields: CHARGE_FIELDS.join(','), max_points: 4000 }, opts);

/* ------------------------------------------------------------------ Battery */

export const LIFE_KINDS = ['smo', 'tesla_api', 'teslafi_api', 'teslamate_local', 'import'];
// The calls that start at once: [battery, efficiency, totals, settings, totals of each input].
export function batteryReads(ctx) {
  const base = carPath(ctx);
  return [
    ctx.api.get(`${base}/battery`), ctx.api.get(`${base}/efficiency`), ctx.api.get(`${base}/totals`), ctx.api.get(`${base}/settings`),
    ...LIFE_KINDS.map((k) => ctx.api.get(`${base}/totals`, { source: k })),
  ];
}
// the section controls of the address, and the history sections' reads
export const batteryOpts = (q) => ({
  capX: q.cap_x === 'odometer' ? 'odometer' : 'time',
  capGroup: q.cap_group === 'day' ? 'day' : 'charge',
  clBucket: q.cl_bucket === 'hour' || q.cl_bucket === 'day' ? q.cl_bucket : null,
  clMoving: q.cl_moving !== '0',
  clWindow: q.cl_window === '30d' ? '30d' : '7d',
  prBucket: ['hour', 'day', 'week'].includes(q.pr_bucket) ? q.pr_bucket : 'auto',
  minH: [0, 1, 3, 6, 12, 24].includes(Number(q.min_h)) ? Number(q.min_h) : 0,
});
// (All time asks from 0, the start of the history: how long that is only the answer says, so the server picks the bucket
// unless days were chosen)
const levelBucket = (opt, from, to) => (from === 0 ? (opt.clBucket === 'day' ? 'day' : null) : opt.clBucket && !(opt.clBucket === 'hour' && to - from > 62 * DAY) ? opt.clBucket : (to - from <= 31 * DAY ? 'hour' : 'day'));
export const levelRead = (ctx, opt, from, to) => ctx.api.get(`${carPath(ctx)}/battery-level`, { from_ms: from, to_ms: to, bucket: levelBucket(opt, from, to), moving: opt.clMoving ? 'true' : 'false', window: opt.clWindow });
export function projectedParams(ctx, opt, nowMs) {
  const p = ctx.period, params = { ...ctx.params };
  if (opt.prBucket !== 'auto') params.bucket = opt.prBucket; else params.max_points = 600;
  const span = (p.to_ms ?? nowMs) - (p.from_ms ?? nowMs - 365 * DAY);
  const hourTooFine = span > 62 * DAY;
  if (params.bucket === 'hour' && hourTooFine) { delete params.bucket; params.max_points = 600; }
  return { params, hourTooFine };
}
// the parked table's first page: its box shows about five rows, and the next page comes as its end comes near
export const PARKED_PAGE = 20;
export const parkedParams = (ctx, opt) => ({ ...ctx.params, ...(opt.minH ? { min_hours: opt.minH } : {}) });
// The history sections' first reads, as they make them once the chart library is in.
export function historyReads(ctx) {
  const base = carPath(ctx), opt = batteryOpts(ctx.query), p = ctx.period, now = ctx.api.now();
  return [
    ctx.api.get(`${base}/battery/capacity`, { group: opt.capGroup, x: opt.capX, limit: 500 }), // the first page of collect()
    ctx.api.get(`${base}/battery/capacity`, { group: 'month', x: opt.capX, limit: 500 }),
    levelRead(ctx, opt, p.from_ms ?? 0, p.to_ms ?? now),
    ctx.api.get(`${base}/projected-range`, projectedParams(ctx, opt, now).params),
    ctx.api.pager(`${base}/parked`, parkedParams(ctx, opt), { limit: PARKED_PAGE }).more(), // the parked table's first page
  ];
}

/* ------------------------------------------------------------------ Statistics */

const GROUP_IDS = ['day', 'week', 'month', 'year', 'all'];
// the grouping to use when the address names none: about 30 to 60 rows
function defaultGroup(period) {
  if (period?.from_ms == null) return 'month';
  const days = (period.to_ms - period.from_ms) / DAY;
  if (days <= 45) return 'day';
  if (days <= 190) return 'week';
  if (days <= 365 * 4) return 'month';
  return 'year';
}
export const groupOf = (q, period) => (GROUP_IDS.includes(q.group) ? q.group : defaultGroup(period));
// (names, zones and which are sold: not the cars' `now`, which moves all the time)
export const statsFleetRead = (ctx) => ctx.api.page('cars', { sort: 'name' }, { limit: 200, except: ['now'] });
export const statsList = (ctx, path, group, carsParam) => ctx.api.list(path, { ...ctx.params, period: group, cars: carsParam }, { limit: 500 });
export const mileageList = (ctx, cid, group) => ctx.api.list(`cars/${enc(cid)}/mileage`, { ...ctx.params, group: group === 'all' ? 'month' : group }, { limit: 500 });
export const longestRead = (ctx, cid) => ctx.api.page(`cars/${enc(cid)}/drives`, { ...ctx.params, sort: 'distance', dir: 'desc' }, { limit: 1 });
/** How many cars are asked for their mileage and longest drive at once. */
export const CARS_AT_ONCE = 6;

/* ------------------------------------------------------------------ Timeline */

/** The kinds of entry, in the order the page shows them. */
export const TIMELINE_KINDS = ['drive', 'charge', 'parked', 'gap', 'update', 'update_offered', 'update_gone', 'health_test'];
export const timelineFilters = (q) => ({
  kinds: [...new Set((q.kinds || TIMELINE_KINDS.join(',')).split(',').filter((k) => TIMELINE_KINDS.includes(k)))],
  place: q.place || '', text: q.q || '',
});
export const timelineStatesRead = (ctx) => ctx.api.get(`${carPath(ctx)}/states`, { from_ms: ctx.period.from_ms, to_ms: ctx.period.to_ms, limit: 1 });
// /activity defaults to the last 24 hours without a start: ask for the whole history when the period has none
export const timelineActivityRead = (ctx) => ctx.api.get(`${carPath(ctx)}/activity`, { from_ms: ctx.period.from_ms ?? 0, to_ms: ctx.period.to_ms });
export const timelineOverlapsRead = (ctx) => ctx.api.get(`${carPath(ctx)}/overlaps`);
export const timelineQuery = (ctx, f) => ({ from_ms: ctx.period.from_ms, to_ms: ctx.period.to_ms, kinds: f.kinds.join(','), place: f.place || null, q: f.text || null });
/** Entries a page of the list has. */
export const TIMELINE_PAGE = 50;
/** first: the entries of its first read, when more than a page of them were loaded (leftList). */
export const timelineList = (ctx, f, first = TIMELINE_PAGE) => ctx.api.pager(`${carPath(ctx)}/timeline`, timelineQuery(ctx, f), { limit: TIMELINE_PAGE, first });

/* ------------------------------------------------------------------ Thermal */

// (watch: the server pushes what changes from this answer on, for 30 s each time it is asked)
export const thermalRead = (ctx, opts) => ctx.api.get(`cars/${enc(ctx.carId)}/thermal`, { watch: 1 }, opts);

/* ------------------------------------------------------------------ Settings */

// Display and units: [about, settings, the map settings, the cars]
export const displayReads = (ctx, { maps = true } = {}) => [
  ctx.api.get('about', null, { maxAgeMs: 600000 }),
  ctx.api.get('settings'),
  maps ? ctx.api.get('maps/config') : null,
  ctx.api.list('cars', { sort: 'custom', limit: 500 }).all({ max: 5000 }),
];

// Integrations (the broker settings only for an admin who sees every car: the server answers 403 to another account)
const seesEveryCar = (ctx) => !!ctx.admin && ctx.me?.cars === 'all';
export const integrationsReads = (ctx) => [
  seesEveryCar(ctx) ? ctx.api.get('settings/mqtt') : Promise.resolve(null),
  ctx.api.get('settings/mqtt/status'),
  ctx.admin ? ctx.api.get('network') : Promise.resolve(null),
  ctx.api.get('cars', { sort: 'name', limit: 100 }),
  // the connections (for the short list of All settings, and to land an old link on its connection's page)
  seesEveryCar(ctx) ? ctx.api.get('integrations/overview') : Promise.resolve(null),
];
export const preferredRead = (ctx) => ctx.api.page('cars', { sort: 'custom', limit: 100 }, { maxAgeMs: 30000 });

/* ------------------------------------------------------------------ what each page asks for first */

const READS = {
  // the counts, the cars that need a look, and the list's first page as the table asks for it (its order
  // goes by the viewer's pins: only once they are known)
  async fleet(ctx) {
    await Promise.all([
      ...fleetTopReads(ctx), ctx.prefs ? ctx.api.pager('cars', fleetQuery(fleetFilters(ctx.query, ctx.prefs)), { limit: FLEET_PAGE }).more() : null,
    ]);
  },
  // -> { now, charges, curves, from, to }: what the second reads are made of (pages/car.js prefetch)
  async car(ctx) {
    const w = windowReads(ctx);
    const [now, , , , , , charges, curves] = await Promise.all([nowRead(ctx), settingsRead(ctx), todayRead(ctx), ...w]);
    return { now, charges, curves, from: w.from, to: w.to };
  },
  // the places, the list's first page as the table asks for it (newest first: the start column's sort), the drives with
  // missing data, the patterns
  async drives(ctx) {
    const path = `${carPath(ctx)}/drives`, f = driveFilters(ctx.query);
    await Promise.all([
      drivePlacesRead(ctx), tableRead(ctx, 'Drives', path, drivesQuery(ctx, f), 25, NEWEST),
      tableRead(ctx, 'Drives with missing data', path, { ...ctx.params, flags: 'gap,in_progress' }, 20), patternsRead(ctx, f),
    ]);
  },
  async drive(ctx) {
    // (the series' fields go by the viewer's range: only once it is known)
    await Promise.all([driveRead(ctx), trackRead(ctx), ctx.prefs ? seriesRead(ctx) : null]);
  },
  // one car's charges, or, once the fleet is in, those of the address's cars (none there: nothing is asked)
  async charges(ctx) {
    const reads = [chargePlacesRead(ctx), chargeFleetRead(ctx)];
    const cid = ctx.car ? ctx.car.id : null;
    let carsParam = null;
    if (!cid) {
      const cars = carsInView(ctx.query.cars, (await reads[1])?.items || []);
      if (!cars.ids.length) return;
      carsParam = cars.param;
    }
    const f = chargeFilters(ctx.query), sp = chargeStatsQuery(ctx, f, carsParam);
    const listPath = cid ? `cars/${enc(cid)}/charges` : 'charges';
    reads.push(
      tableRead(ctx, 'Charging sessions', listPath, chargesQuery(ctx, f, carsParam), 25, NEWEST), // the table, newest first
      tableRead(ctx, 'Charges with missing data', listPath, { ...chargesBase(ctx, carsParam), flags: 'gap,in_progress' }, 20),
      ctx.api.get(cid ? `cars/${enc(cid)}/charging-stats` : 'charging-stats', sp), ctx.api.list(listPath, sp, { limit: 500 }).all());
    // the places tables (no sort of their own), the places map, and one car's settings and curve (with several cars the
    // charges decide whose curve it is)
    const pp = placesQuery(sp, cid || carsParam);
    reads.push(
      tableRead(ctx, 'By energy', 'charging-stats/places', { ...pp, sort: 'energy' }, 10),
      tableRead(ctx, 'By cost', 'charging-stats/places', { ...pp, sort: 'cost' }, 10),
      ctx.api.page('charging-stats/places', { ...pp, sort: 'energy' }, { limit: 200 }));
    if (cid) reads.push(ctx.api.get(`cars/${enc(cid)}/settings`), curveRead(ctx, cid, f, curveSpanOf(ctx.query)));
    await Promise.all(reads);
  },
  async charge(ctx) { await Promise.all([chargeRead(ctx), chargeCurveRead(ctx)]); },
  async battery(ctx) {
    await Promise.all([...batteryReads(ctx), nowRead(ctx), ...historyReads(ctx)]); // (/now: the Pack card's read)
  },
  // one car's statistics, or, once the fleet is in, those of the address's cars (none there: nothing is asked)
  async statistics(ctx) {
    const group = groupOf(ctx.query, ctx.period);
    const perCar = (cid) => [mileageList(ctx, cid, group).all(), longestRead(ctx, cid)];
    const fleetP = statsFleetRead(ctx);
    if (ctx.car) {
      const cid = ctx.car.id;
      await Promise.all([fleetP, statsList(ctx, `cars/${enc(cid)}/statistics`, group, null).all(), ...perCar(cid)]);
      return;
    }
    const { ids, param } = carsInView(ctx.query.cars, (await fleetP)?.items || []);
    if (!ids.length) return;
    await Promise.all([statsList(ctx, 'statistics', group, param).all(), ...ids.slice(0, CARS_AT_ONCE).flatMap(perCar)]);
  },
  async timeline(ctx) {
    await Promise.all([timelineStatesRead(ctx), timelineActivityRead(ctx), timelineOverlapsRead(ctx), timelineList(ctx, timelineFilters(ctx.query)).more()]);
  },
  async thermal(ctx) { await thermalRead(ctx); },
  // (not the map settings: a page with a map takes a warmed answer as fresh, and this page is where they change; the
  // list of packs as shared/packs.js asks for it)
  async 'settings-display'(ctx) {
    await Promise.all([...displayReads(ctx, { maps: false }), ctx.api.get('ui-packs')]);
  },
  // (the last is DECK_BASE of shared/streamdeck.js, which only this page needs)
  async 'settings-integrations'(ctx) {
    await Promise.all([...integrationsReads(ctx), preferredRead(ctx), ctx.admin ? ctx.api.get('integrations/stream-deck') : null]);
  },
};

const sent = new WeakMap(); // ctx -> what its page's first reads resolve to

/** The first reads of page `id`, sent once per ctx (see the top). */
export function firstReads(id, ctx) {
  if (!Object.hasOwn(READS, id)) return Promise.resolve(null);
  let p = sent.get(ctx);
  if (!p) sent.set(ctx, p = READS[id](ctx));
  return p;
}
