// Car overview (/cars/{car}): what the car is doing now, why it is awake, and the chosen period at a
// glance (default the last 24 hours). Live values come from GET /cars/{car}/now and then from the live
// event stream (`now` events, merged field by field), with /now read again each time the stream opens (what changed
// while it was down, a server restart say); every value carries its own time. A car whose Overview shows
// its CAN Bridge's live stream (`now.live`, an admin's switch) has a pill on the Now: green "Live · 4 s ago" while
// frames come, amber "Live stream stopped ... · showing Tesla API / SMO" after (live-now.js), once for the
// whole page: a value the stream sent says so only when pointed at. Without the stream the same place says what is shown instead: "Near-live · SMO logs
// 11 s behind" (quick logs, by the server's clock), "Not live · newest value from Tesla API, 4 min ago", asleep or offline
// ("Not live · car asleep, newest value 2 h ago"); the top bar's "Connected" says only that the page is connected.
// The period part (figures, battery chart, charging chart, activity strip) reloads when a drive, charge or parked
// spell starts or ends (`rows` events).

import * as state from '../shared/state.js';
import { tyreView, tyresTitle } from '../shared/tyres.js';
import { h, svg, replace, redraw, cover, cssVar, quantity, steady } from '../shared/dom.js';
import { format, parts as unitParts, getUnits, onUnitsChange, unitLabel, convert, shapeValues, rangeSeries, rangeFromWord, possible } from '../shared/units.js';
import { formatTime, formatDate, formatDateTime, formatDayKey, zoneName, periodStepMs, dayKey, startOf, getAccountZone } from '../shared/time.js';
import { formatNumber } from '../shared/i18n.js';
import { inMenu } from '../core/control-access.js';
import { icon } from '../core/icons.js';
import { pageHead, panel, panelLink, metric, kv, csvButton, pill } from '../core/page.js';
import { statePill, stateLabel, ago, agoEl, when, dur, val, batteryNow, lastKnown, spotText, TYRES } from '../core/fmt.js';
import { timelineRow, activityCsv } from './timeline.js';
import { createMap, carMarker, addRoute, padClear, mapFallback } from '../core/map.js';
import { SPOT_ZOOM } from '../shared/maptiles.js';
import { offstage, afterScroll } from '../core/stage.js';
import { loadUPlot, mountPlot, timeAxis, valueAxis, colors, areaFill, hexA } from '../core/chart.js';
import { activityStrip } from '../core/strip.js';
import { openCarSwitcher } from '../core/carswitch.js';
import { openPeriodPicker } from '../core/period.js';
import { rpx } from '../core/display.js';
import { downloadCsv, csvFilename, column, timeColumn } from '../shared/csv.js';
import { srcMark, srcText, inputsLine, hasKind } from '../core/source.js';
import { firstReads, nowRead, settingsRead, todayRead, windowReads, chartCurveRead, CURVES_SHOWN } from '../core/first-reads.js';
import { dataNote } from '../shared/teslafi-data.js';
import { vehicleInfoPanel } from './vehicle-info.js';
import { batteryRange, batteryHigh, coldSpell, snowVariant, COLD, COLD_BUCKET_MS, COLD_LOOKBACK_MS, BATTERY_RANGE, SUPERCHARGE_BAND } from './battery-temp.js';
import { setpointOf, driveUnits, chargePins, whileDriving, chargeTarget } from './car-temps-math.js';
import { wallNowBlock, wallReadMs, wallOld } from './wall-connector-live.js';
import { bannerWords } from './health-test-words.js';
import { historyRows, trailDriveId } from './provisional.js';
import { usualMinute } from './usual-minute.js';
import { stepDigits } from './axis-digits.js';
import { liveStatus, liveNote, liveRate, isLive, liveOverdue, livePollMs, panelsFor, changedKeys, lagSentence, logLagS, LIVE_FAST_MS } from './live-now.js';
import { follow, mergeRows, rowsSignature, rowsWait } from '../shared/live.js';
import { linkNote, linkHelp, queueWords, tempWords, lastWords, tooOld, CHECKING } from './link-words.js';
import { goneWords } from './update-offer-words.js';
import { PACK_DIGITS, lvVolts, lvCell, lvState as lvStateOf } from './pack-now.js';

// a service mode, or an update installing, read longer ago than this (ms) says its age
const SERVICE_OLD_MS = 5 * 60_000;
// an install nothing told of for this long (ms) is over: the server's own limit, for a page that lost its stream
const UPDATING_MAX_MS = 2 * 3_600_000;
// Service Mode Plus takes service mode's place everywhere on the page (the tag, the row, why the car is awake), never
// beside it; it never stands while service mode itself is read as off
const plusOn = (f) => val(f?.service_mode) !== false && val(f?.service_mode_plus) === true;
const servicePair = (f) => (plusOn(f) ? f.service_mode_plus : f?.service_mode);
const serviceWord = (f) => (plusOn(f) ? 'Service Mode Plus' : 'Service mode');
const PLUS_HELP = 'The car is in Service Mode Plus: a technician\'s laptop with Tesla\'s Toolbox is or was connected to it.';

export const id = 'car';
export const css = true;
export const title = () => 'Overview';

const clamp = (v, a, b) => Math.max(a, Math.min(b, v));
const pct = (v) => format(v, 'percent');

// why the car is awake, in words, with a line of help
const AWAKE = {
  sentry: ['Sentry mode is on', 'The cameras watch the car. It stays awake while Sentry is on.'],
  keep_climate_on: ['Keep climate on', 'Climate runs while the car is parked.'],
  keep_climate_dog: ['Dog mode', 'Climate keeps the cabin comfortable for a pet.'],
  keep_climate_camp: ['Camp mode', 'Climate, lights and power stay on for camping.'],
  user_present: ['Someone in the car', 'A seat or the key says a person is inside.'],
  preconditioning_cabin: ['Cabin preconditioning', 'The cabin is heated or cooled before a drive.'],
  preconditioning_battery: ['Battery preconditioning', 'The battery is warmed for driving or fast charging.'],
  charging: ['Charging', 'The car is charging.'],
  keep_warm: ['Battery kept warm', 'The battery heater keeps the pack warm.'],
  door_open: ['A door is open', 'An open door, trunk or frunk keeps the car awake.'],
  accessory_power: ['Keep accessory power', 'The setting keeps power to the outlets on.'],
  service_mode: ['Service mode', 'The car is in service mode.'], service_mode_plus: ['Service Mode Plus', PLUS_HELP],
  software_update: ['Software update', 'The car is downloading an update.'],
};
const CHARGE_STATUS = { disconnected: 'Unplugged', no_power: 'Plugged in, no power', about_to_charge: 'Plugged in, waiting', charging: 'Charging', complete: 'Charge complete', stopped: 'Stopped' };
// where the energy still to add and the time to full come from (the Now's charge.to_full_kwh_basis, to_full_basis)
const TO_ADD_BY = { can: 'the car’s own figure', limit: 'from the battery %' };
const TO_FULL_BY = { car: 'the car’s own estimate', learned: 'by this car’s past charges', power: 'at the power now' };
const LIMIT_BY = { pilot: 'the station', station: 'the station', cable: 'the cable', car: 'the car', screen: "the car's setting" };
const ACTIVITY = { driving: 'Driving', charging: 'Charging', online: 'Parked, awake', online_vehicle_bus_only: 'Partly awake', asleep: 'Asleep', unknown: 'Unknown (no data)', updating: 'Updating' };
const CLIMATE = { off: 'Off', on: 'On', precondition: 'Preconditioning', overheat_protect: 'Overheat protection' };
const KEEP = { off: 'Off', on: 'Keep climate', dog: 'Dog mode', camp: 'Camp mode' };
// the car's power state (the Now's flags.power_state)
const POWER_STATE = { off: 'Off', conditioning: 'Conditioning', accessory: 'Accessory', drive: 'Drive' };
// a trailer's wiring (the Now's flags.trailer)
const TRAILER = { connected: 'Connected', not_connected: 'Not connected', fault: 'Fault' };

/* ------------------------------------------------------------------ values no CAN message carries */

// `now.off_can`: each value { value, at_ms, sources: [{ kind, label }], stale } or null, from the Tesla API or
// TeslaFi. Shown with its input's label and, once older than its limit, a stale mark with its age.
const OFF_SHORT = { tesla_api: 'Tesla API', teslafi_api: 'TeslaFi' };
const WINDOWS = [['driver_front', 'Driver front window'], ['passenger_front', 'Passenger front window'], ['driver_rear', 'Driver rear window'], ['passenger_rear', 'Passenger rear window']];
const SUNROOF = { closed: 'Closed', open: 'Open', vent: 'Vent', calibrating: 'Calibrating' };
function offSrc(pair) {
  const s = pair?.sources?.[0];
  if (!s) return null;
  return h('span', { class: ['off-src', pair.stale && 'is-stale'], title: `${s.label}; read ${ago(pair.at_ms)}${pair.stale ? '. Older than its limit, so it may have changed since.' : ''}` },
    h('i', { class: `src-m src-m--${s.kind}`, 'aria-hidden': 'true' }),
    h('span', { class: 'off-src-word' }, OFF_SHORT[s.kind] || s.label),
    pair.stale ? h('span', { class: 'off-stale' }, `stale · ${ago(pair.at_ms)}`) : null);
}
// a label, the value and where it came from; null when no input gives it (left out: never a bare dash)
function offRow(label, pair, text, { cover: cv = null } = {}) {
  if (pair == null) return null;
  return { label, value: h('span', { class: pair.stale ? 'off-old' : null }, text(pair.value)), src: offSrc(pair), cv };
}

/** A value of `off_can` while it is not stale (null when no input gives it, or it is older than its limit). */
const fresh = (pair) => (pair?.stale ? null : val(pair));
/** When the car starts charging by the schedule set in it, while it is plugged in and waits (null: not known, or past). */
function plannedStart(n, nowMs) {
  if (n.state === 'charging' || n.state === 'driving' || val(n.charge?.plugged) !== true) return null;
  const t = fresh(n.off_can?.scheduled_charge_start_ms);
  return t != null && t > nowMs ? t : null;
}

/* ------------------------------------------------------------------ the chart lines hidden on this device, per car */

const linesKey = (car) => `sentry-mate:overview-lines:${car}`;
const keptLines = (car) => { try { const v = JSON.parse(localStorage.getItem(linesKey(car))); return Array.isArray(v) ? v : []; } catch { return []; } };
const keepLines = (car, off) => {
  try { if (off.size) localStorage.setItem(linesKey(car), JSON.stringify([...off])); else localStorage.removeItem(linesKey(car)); } catch { /* storage blocked: kept until the page is left */ }
};

// the last answer of GET /cars/{car}/link while this app is open, per car, and when it came: { v, t }. It only keeps the
// place of the word on it when the Overview is opened again (linkParts)
const linkKept = new Map();

/* ------------------------------------------------------------------ live values */

// the charge figures that have a value (a figure with none is left out, never a bare dash), and one line on the rest.
// `seen`: the names of the figures this charge has shown: each keeps its cell, with why it is not known now, so the
// others never move up into it
function chargeGrid(charging, plugged, items, seen) {
  const nameOf = (m) => m.querySelector('.metric-label').textContent;
  if (charging) for (const m of items) if (!m.querySelector('.metric-value > .q.is-missing')) seen.add(nameOf(m));
  const shown = items.filter((m) => (charging && seen.has(nameOf(m))) || !m.querySelector('.metric-value > .q.is-missing'));
  const gone = items.filter((m) => !shown.includes(m)).map((m) => nameOf(m).toLowerCase());
  const list = gone.length > 1 ? `${gone.slice(0, -1).join(', ')} and ${gone[gone.length - 1]}` : gone[0];
  return [shown.length ? h('div', { class: 'charge-grid' }, shown) : null,
    gone.length ? h('p', { class: 'note charge-absent', cover: [...new Set(items.filter((m) => !shown.includes(m)).flatMap((m) => (m.getAttribute('data-cover') || '').split(/\s+/).filter(Boolean)))] },
      charging ? `Not sent yet: ${list}.` : `The charge's power and progress show while the car charges${plugged === false ? ' (it is not plugged in)' : ''}.`) : null];
}

// merge a `now` event (a delta) into the object we hold: { value, at_ms } pairs come whole
function merge(into, delta) {
  for (const [k, v] of Object.entries(delta || {})) {
    if (v && typeof v === 'object' && !Array.isArray(v) && !('value' in v) && into[k] && typeof into[k] === 'object' && !Array.isArray(into[k])) merge(into[k], v);
    else into[k] = v;
  }
  return into;
}

const copy = (x) => JSON.parse(JSON.stringify(x));

/**
 * A car only an import knows has no newest values (`at_ms` null): what its newest imported drive and charge say
 * (`last_known`) is shown in their place, each value with that time, the whole as old values and the state unknown as
 * it is. Changes `n` and answers it.
 */
function fromHistory(n) {
  const k = n?.last_known;
  if (n?.at_ms != null || !k) return n;
  return Object.assign(n, { at_ms: k.at_ms, stale: true, soc_pct: k.soc_pct, range_km: k.range_km, odometer_km: k.odometer_km, location: k.location }, copy({ last_known: k }));
}
const historyOnly = (n) => !!n?.last_known && n.at_ms === n.last_known.at_ms;
// "Last known: Parked since May 2, 14:05"; of a car only an import knows, when its history ends
const stateSince = (n, old, tz) => (historyOnly(n) ? `Last known: ${when(n.at_ms, tz)}` : `${old ? 'Last known: ' : ''}${stateLabel(n.state)} since ${n.since_ms ? when(n.since_ms, tz) : '—'}`);

const at = (x) => (x && typeof x === 'object' && 'at_ms' in x ? x.at_ms : null);
// where a value came from is not shown beside it (the main view stays clean): its source is the value's hover title,
// the pill says whether the car's live stream is on, and the Live inputs line names the inputs
const srcTitle = (pair) => { const x = pair && typeof pair === 'object' ? pair.sources?.[0] : null; return x && x.kind !== 'smo' ? (x.label || x.kind) : null; };
const withVia = (pair, content) => { const t = srcTitle(pair); return t ? h('span', { class: 'aged', title: t }, content) : content; };
const isOld = (pair, newest) => at(pair) != null && newest != null && newest - at(pair) > 10 * 60000;
// (the dot is a part of its own: hidden where the age has a line to itself)
const ageNote = (t) => h('span', { class: 'aged-note' }, h('span', { class: 'aged-dot' }, ' · '), ago(t));
// a value with its own age when it is older than the snapshot (a tyre read an hour ago), (its input when pointed at).
// note: false: the age is said elsewhere
function aged(pair, content, newest, { note = true } = {}) {
  const t = at(pair);
  if (t == null) return content;
  return h('span', { class: 'aged', title: `Recorded ${ago(t)}${pair.sources?.[0]?.label ? `; ${pair.sources[0].label}` : ''}` }, content, note && isOld(pair, newest) ? ageNote(t) : null);
}
// a figure that changes while it is looked at, in a box as wide as the widest of `shapes`: what is beside it stays put
const steadyFig = (text, shapes) => steady(h('span', null, text), [text, ...shapes]);
// an age that counts, in a box as wide as any age under an hour
function steadyAgo(ms, tz, nowMs) {
  const el = h('span', null, agoEl(ms, tz)), HOUR = 3600000;
  return ms != null && nowMs - ms < HOUR ? steady(el, [ago(ms), ago(nowMs - 59000), ago(nowMs - HOUR + 60000)]) : el;
}
// a row of two lines: its value at the right of its name, and `more` under both (car.css .kv-more); the dot between two
// parts stands with the part after it
const kvPieces = (first, more, { cls = null } = {}) => h('span', { class: 'kv-pieces' }, h('span', { class: 'kv-first' }, first),
  more ? h('span', { class: ['kv-more', cls] }, more) : null);
const kvPart = (content, cls = null) => h('span', { class: ['faint', cls] }, h('span', { class: 'kv-sep' }, ' · '), content);

/* ------------------------------------------------------------------ the lights, the parking brake, the turn signals */

/** The car's telltales under its status: left turn signal, lights, parking brake, right turn signal, each lit while it
 * is on; what is on in words while the car stands (left on?), and how old the word is once it is old. `null` for a car
 * that sent none of them. */
function telltales(n) {
  const f = n.flags || {}, on = (p) => val(p) === true;
  const both = on(f.turn_left) && on(f.turn_right);
  const lamp = (key, ic, pair, name) => (val(pair) == null ? null : h('span', {
    class: ['telltale', `telltale--${key}`, on(pair) && 'is-on'], role: 'img',
    'aria-label': `${name}: ${on(pair) ? 'on' : 'off'}`, title: `${name}: ${on(pair) ? 'on' : 'off'} · ${ago(at(pair))}`,
  }, icon(ic)));
  const lamps = [
    lamp('turn', 'turn-left', f.turn_left, both ? 'Hazard lights' : 'Left turn signal'),
    lamp('lights', 'lights', f.lights, 'Lights'),
    lamp('brake', 'parkbrake', f.parking_brake, 'Parking brake'),
    lamp('turn', 'turn-right', f.turn_right, both ? 'Hazard lights' : 'Right turn signal'),
  ].filter(Boolean);
  if (!lamps.length) return null;
  const words = n.state === 'driving' ? [] : [on(f.lights) && 'Lights on', both ? 'Hazard lights on' : on(f.turn_left) ? 'Left turn signal on' : on(f.turn_right) ? 'Right turn signal on' : null].filter(Boolean);
  // what the words say is as old as the oldest light they name
  const named = words.length ? [f.lights, f.turn_left, f.turn_right].filter(on) : [];
  const seen = named.length ? Math.min(...named.map((p) => at(p) ?? 0)) : Math.max(...[f.lights, f.turn_left, f.turn_right, f.parking_brake].map((p) => at(p) ?? 0));
  const old = n.at_ms != null && n.at_ms - seen > 2 * 60000;
  return h('div', { class: ['telltales', old && 'is-old'] }, h('div', { class: 'telltale-row' }, lamps),
    words.length || old ? h('span', { class: 'telltale-words' }, words.length ? h('b', null, words.join(' · ')) : null, old ? `${words.length ? ' · ' : ''}${ago(seen)}` : null) : null);
}

/* ------------------------------------------------------------------ the gauge */

function gauge(socPct, limit, tone) {
  const cx = 150, cy = 150, r = 118, a0 = 135, sweep = 270;
  const pt = (deg, rr) => { const a = (deg * Math.PI) / 180; return [cx + rr * Math.cos(a), cy + rr * Math.sin(a)]; };
  const arc = (from, to, rr) => {
    const [x1, y1] = pt(from, rr), [x2, y2] = pt(to, rr);
    return `M${x1.toFixed(2)} ${y1.toFixed(2)} A${rr} ${rr} 0 ${to - from > 180 ? 1 : 0} 1 ${x2.toFixed(2)} ${y2.toFixed(2)}`;
  };
  const at = (p) => a0 + (sweep * p) / 100;
  const parts = [
    // the everyday bands: under 20 %, 20 to 80 %, over 80 %
    svg('path', { class: 'gauge-band gauge-band--low', d: arc(at(0), at(20), r + 12) }),
    svg('path', { class: 'gauge-band gauge-band--mid', d: arc(at(20.6), at(79.4), r + 12) }),
    svg('path', { class: 'gauge-band gauge-band--high', d: arc(at(80), at(100), r + 12) }),
    svg('path', { class: 'gauge-track', d: arc(a0, a0 + sweep, r) }),
  ];
  for (let p = 0; p <= 100; p += 5) {
    const major = p % 25 === 0;
    const [x1, y1] = pt(at(p), r - (major ? 25 : 20)), [x2, y2] = pt(at(p), r - 13);
    parts.push(svg('line', { class: ['gauge-tick', major && 'gauge-tick--major'], x1: x1.toFixed(1), y1: y1.toFixed(1), x2: x2.toFixed(1), y2: y2.toFixed(1) }));
  }
  if (socPct != null) parts.push(svg('path', { class: 'gauge-fill', d: arc(a0, a0 + sweep, r), pathLength: '100', 'stroke-dasharray': `${clamp(socPct, 0, 100).toFixed(2)} 100` }));
  let label = null;
  if (limit != null) {
    const [x1, y1] = pt(at(limit), r - 10), [x2, y2] = pt(at(limit), r + 10), [lx, ly] = pt(at(limit), r + 18);
    // the label hangs off its point, away from the middle (-1 to 1 of half its width and height), so it is clear of the
    // ring however long its words are
    const a = (at(limit) * Math.PI) / 180, away = (x) => clamp(x * Math.SQRT2, -1, 1).toFixed(3);
    parts.push(svg('line', { class: 'gauge-limit', x1: x1.toFixed(1), y1: y1.toFixed(1), x2: x2.toFixed(1), y2: y2.toFixed(1) }));
    label = h('span', { class: 'gauge-marks', 'aria-hidden': 'true' }, h('span', { class: 'gauge-limit-label', vars: { '--x': `${(lx / 3).toFixed(2)}%`, '--y': `${(ly / 3).toFixed(2)}%`, '--cx': away(Math.cos(a)), '--cy': away(Math.sin(a)) } }, format(limit, 'percent')));
  }
  return [svg('svg', { class: 'gauge', viewBox: '0 0 300 300', 'aria-hidden': 'true', focusable: 'false' }, parts), label];
}

/* ------------------------------------------------------------------ the page */

// (the first reads, made by mount() and warmed ahead by the router, are in core/first-reads.js)
// the charging chart: the charges that reach into the period, and the curves of the last 10 of them
// (a charge under way the history has no row of yet has no curve to read: left out)
const chargesIn = (items, from, to) => historyRows(items).filter((c) => (c.end_ms ?? to) > from);
// all: the period's curves in one answer (null: it failed, or the server has none to give); a charge listed that is not
// in it (one that came in between the two answers, say) has its curve read by itself
const curveReads = (ctx, charges, all) => {
  const have = new Map((all?.items || []).map((x) => [String(x.charge), x.curve]));
  return [...charges].sort((a, b) => a.start_ms - b.start_ms).slice(-CURVES_SHOWN)
    .map((c) => (have.has(String(c.id)) ? Promise.resolve(have.get(String(c.id))) : chartCurveRead(ctx, c.id)));
};
const trailRead = (ctx, driveId) => ctx.api.get(`cars/${encodeURIComponent(ctx.car.id)}/drives/${encodeURIComponent(driveId)}/track`, { simplify_m: 5 });
export async function prefetch(ctx) {
  const lib = Promise.resolve().then(loadUPlot).catch(() => null);
  const { now: n, charges, curves, from, to } = await firstReads('car', ctx);
  await Promise.all([
    lib, ...curveReads(ctx, chargesIn(charges?.items || [], from, to), curves),
    trailDriveId(n) ? trailRead(ctx, trailDriveId(n)) : null,
  ]);
}

export async function mount(ctx) {
  const { tz } = ctx;
  let { car } = ctx; // (as the server has it, also after a change of its build made on this page)
  const cid = car.id;
  const root = h('div', { class: 'car-page', cover: ['shots.web-interface', 'shots.overview'] });
  replace(ctx.view, root);

  // GET now and the period's calls start together: the period paints when its answers are in, the live part when
  // /now is in, and grey blocks keep each part's place until then
  let now, settings = null;
  // the stream may be open already, and it sends a change once: this car's `now` events are taken from here on and kept
  // (`heard`) until the live part runs (`takeLive`). The first answer may be a warm one from before that, so /now is
  // asked for now as well (with no warm answer the first read joins this one: one request), and what was heard goes over
  // its answer (catchUp), in the order it came.
  let heard = [], freshNow = null, freshDone = false, takeLive = null;
  const mergeNow = (n, d) => fromHistory(merge(n, copy(d)));
  const catchUp = (n) => { if (freshNow) mergeNow(n, freshNow); for (const d of heard) mergeNow(n, d); return fromHistory(n); };
  ctx.events('now', (ev) => {
    if (ev.data?.car !== cid || !ev.data.now) return;
    if (!takeLive || !freshDone) heard.push(ev.data.now);
    takeLive?.(ev.data.now);
  });
  let onFresh = null; // the live part runs: what the read above brings is drawn
  nowRead(ctx, { fresh: true }).then((v) => { freshNow = v; }, () => {}).then(() => { freshDone = true; if (ctx.alive()) onFresh?.(); });
  const nowP = nowRead(ctx);
  // the word on the SMO app's connection (linkParts): asked for beside /now, so it is there with the first draw or soon after
  // (linkAt: when the answer shown was read; asked again at once when the stream is back, as after a phone's sleep: what
  // was said meanwhile is lost, and the next word of it may be a minute away)
  let link = null, linkWaits = !state.isSold(car), linkAt = null, linkAsked = 0, linkShown = 0, linkAskedAt = 0;
  if (linkWaits) {
    loadLink();
    follow(ctx.api, { type: 'link', match: (d) => d?.car === cid, onValue: loadLink,
      onLive: (up) => { if (up && Math.abs(ctx.api.now() - linkAskedAt) > 1000) loadLink(); } });
    ctx.every(60_000, () => { if (!document.hidden) loadLink(); });
  }
  const settingsP = settingsRead(ctx).catch(() => null);
  nowP.catch(() => {}); // handled below

  const head = h('div');
  const inputsSlot = h('div', { class: 'now-inputs' });
  // what a screen reader is told of the status beside the name: only when it changes after the page opened (live,
  // stopped, near-live, not live...), never the first one (the pill itself says it) nor as its ages count
  const liveSay = h('span', { class: 'sr-only now-live-say', role: 'status' });
  let statusShown = null; // the status's state as last drawn (near-live holds a little longer once shown)
  let statusSaid = null;  // what was last told, or would have been (the first status is not told)
  let statusText = null;  // the status's words as last drawn
  const banner = h('div'), openedAt = ctx.api.now();
  const htBanner = h('div'); // while the car runs Tesla's Service mode battery health test
  const gaugeSlot = h('section', { class: 'panel gauge-panel', 'aria-label': 'Battery and range' });
  const mapEl = h('div', { class: 'map', role: 'img', 'aria-label': `Map: where ${car.name} is` });
  const placeCard = h('div', { class: 'glass-card place-card' });
  const mapTools = h('div', { class: 'map-overlay map-overlay--bl map-tools' });
  const mapPanel = h('section', { class: 'panel map-panel', 'aria-label': 'Where the car is', cover: ['summary.map.position', 'summary.map.attribution', 'summary.map.zoom'] },
    mapEl, h('div', { class: 'map-overlay map-overlay--tl' }, placeCard), mapTools);
  const todaySlot = h('section', { class: 'panel today-tl', 'aria-label': "Today's timeline" });
  const rowLive = h('div', { class: 'now-row now-row--live' });
  const rowMore = h('div', { class: 'now-row now-row--3' });
  const windowSlot = h('div', { class: 'car-window' });

  replace(root, head, inputsSlot, liveSay, banner, htBanner,
    h('div', { class: 'now-hero' }, gaugeSlot, mapPanel, todaySlot),
    h('div', { class: 'now-panels' }, rowLive, rowMore),
    windowSlot, vehicleInfoPanel(ctx, { onCar: (c) => { car = c; if (now) paintHead(); } }));
  const wait = () => h('div', { class: 'skel skel--block', 'aria-hidden': 'true' });
  replace(head, h('div', { class: 'page-head now-head' }, h('div', { class: 'page-head-text' }, h('span', { class: 'eyebrow' }, 'Overview'), h('span', { class: 'skel skel--title', 'aria-hidden': 'true' }))));
  replace(gaugeSlot, wait());
  replace(todaySlot, wait());
  replace(rowLive, h('section', { class: 'panel panel-pad' }, wait()), h('section', { class: 'panel panel-pad' }, wait()));
  replace(windowSlot, h('div', { class: 'window-head' }, h('h2', { class: 'section-title' }, 'The period')), h('section', { class: 'panel panel-pad' }, wait()), h('section', { class: 'panel panel-pad' }, wait()));

  /* ---------- header, banner */
  // The parts below are drawn again as live values come in (at once, then at most once a second). redraw() leaves every node that looks
  // the same on the page, so the control that has the keyboard focus (Switch car, Timeline, Change order, Full
  // screen, a link in a panel) is still there after an update. Their listeners read `now` when they run.
  // a car left in service mode: one steady tag beside its state, which names Service Mode Plus when that is on. Its word
  // can be old (the car sends it while awake): then it says how old
  function serviceTag(n) {
    const pair = servicePair(n.flags), at = pair?.at_ms;
    if (val(pair) !== true) return null;
    const old = at != null && ctx.api.now() - at > SERVICE_OLD_MS;
    const title = plusOn(n.flags) ? `${PLUS_HELP}${old ? ' This is the last word from the car, which may have left it since.' : ''}`
      : `The car is in service mode${old ? ': the last word from the car, which may have left it since' : ''}. It is turned off on the car's screen.`;
    return [' ', h('span', { class: 'pill pill--lg pill--service', title },
      h('span', { class: 'dot', 'aria-hidden': 'true' }), serviceWord(n.flags), old ? h('span', { class: 'pill-age' }, `· ${ago(at)}`) : null)];
  }

  // the word that the car installs an update, by the server's one rule (`off_can.update_installing`), else null
  function installing(n) {
    const p = n.off_can?.update_installing;
    return val(p) === true && !p.stale && ctx.api.now() - p.at_ms <= UPDATING_MAX_MS ? p : null;
  }
  // a car installing an update: one steady blue tag under the gauge, before the cable's. The car's computers restart
  // meanwhile, so its last word can be old
  function updatingTag(n) {
    const p = installing(n);
    if (!p || state.isSold(car)) return null;
    const old = ctx.api.now() - p.at_ms > SERVICE_OLD_MS, version = val(n.off_can.update_version);
    const title = `The car is installing ${version ? `the update ${version}` : 'a software update'}${old ? ': the last word of it. The car restarts while it installs and may send nothing for up to an hour' : ''}.`;
    return h('span', { class: 'pill pill--lg pill--updating', title },
      icon('chip'), 'Updating', old ? h('span', { class: 'pill-age' }, `· ${ago(p.at_ms)}`) : null);
  }

  function paintHead() {
    const n = now;
    const vin = car.vin_prefix;
    const trim = car.config?.trim;
    const sold = state.isSold(car);
    redraw(head, pageHead({
      cls: 'now-head',
      eyebrow: 'Overview',
      title: h('span', { cover: 'summary.header.name' }, car.name || `Unnamed ${car.model || 'car'}`),
      titleExtra: sold
        ? h('span', { cover: 'summary.stat.status' }, h('span', { class: 'tag tag--plain' }, car.sold_date ? `Sold on ${formatDayKey(car.sold_date)}` : 'Sold'))
        : [h('span', { cover: 'summary.stat.status' }, statePill(n.state, { lg: true, stale: lastKnown(n, ctx.api.now()) })), serviceTag(n)],
      sub: [
        h('span', { cover: 'summary.header.model', title: 'Model and year come from the VIN prefix.' }, [car.model, car.year].filter(Boolean).join(' · ') || 'Model not known yet'),
        trim?.value ? h('span', { cover: 'summary.header.trim', title: `Trim: ${trim.value}, from ${trim.source === 'can' ? "the car's own configuration message" : trim.source === 'owner' ? 'the owner' : trim.source === 'vin' ? 'the VIN prefix' : trim.source === 'tesla_api' ? 'the Tesla API' : 'the TeslaMate import'}` }, trim.value, h('span', { class: 'trim-src' }, { can: 'from SMO', vin: 'from the VIN', owner: 'typed by the owner', teslamate: 'imported from TeslaMate', tesla_api: 'from the Tesla API' }[trim.source] || 'source not known')) : h('span', { cover: 'summary.header.trim' }, 'Trim not known yet'),
        vin ? h('span', null, 'VIN ', h('span', { class: 'key-chip', title: 'Only the VIN prefix is stored; the serial number never is.' }, vin)) : null,
        h('span', { cover: 'summary.stat.status' }, stateSince(n, sold || lastKnown(n, ctx.api.now()), tz),
          historyOnly(n) ? h('span', { class: 'faint' }, ` (${ago(n.at_ms)}) · ${n.last_known.sources?.[0]?.label || 'Imported'}`)
            : n.since_ms ? h('span', { class: 'faint' }, ` (${dur(Math.max(0, ctx.api.now() - n.since_ms))})`) : null),
      ],
      actions: [
        h('button', { class: 'btn head-car', type: 'button', onclick: openCarSwitcher, cover: 'overview.filter.car', title: 'Show another car on this page' }, icon('car'), 'Switch car'),
        h('a', { class: 'btn', href: ctx.link('timeline') }, icon('timeline'), 'Timeline'),
      ],
    }));
  }

  // the live inputs (SMO, the Tesla API) with each one's newest value, and what the car's history comes from
  // the status's words, its age (counting each second, or each minute) in a box as wide as that age with two digits
  // of each number: the pill does not widen and narrow as it counts, so what is beside it stays put. On a phone the state
  // has the first line and the rest the second one, in every state (car.css): the words "newest value" before an age are
  // for a screen reader alone there, so the second line fits
  function statusWords(lp) {
    const counted = (text) => {
      const i = lp.age ? text.indexOf(lp.age) : -1;
      if (i < 0) return text;
      const shape = lp.age.replace(/\d+/g, (d) => '0'.repeat(Math.max(2, d.length)));
      const long = 'newest value ', before = text.slice(0, i), k = before.indexOf(long);
      return [k < 0 ? before : [before.slice(0, k), h('span', { class: 'now-live-long' }, long), before.slice(k + long.length)],
        steady(h('span', { class: 'now-live-age' }, lp.age), [lp.age, shape]), text.slice(i + lp.age.length)];
    };
    const dot = ' · ', at = lp.text.indexOf(dot);
    if (at < 0) return counted(lp.text);
    return [counted(lp.text.slice(0, at)), h('span', { class: 'now-live-sep' }, dot), counted(lp.text.slice(at + dot.length))];
  }

  // how good the SMO app's own connection is (GET /cars/{car}/link): quiet words while it is good, a tag while it is not;
  // nothing for a car whose app never said. The tag leads an admin to the Logs, and a line says what helps
  function linkPart(v, t) {
    const note = linkNote(v, t);
    if (!note) return null;
    const good = note.tone === 'live', to = !good && ctx.admin;
    const text = `SMO: ${[note.text, tempWords(v, t), queueWords(v, t)].filter(Boolean).join(' · ')}`;
    return h(to ? 'a' : 'span', { class: ['now-link', good && 'faint'], href: to ? state.buildUrl('logs', { car: cid }) : null, title: [note.title, lastWords(v, t)].filter(Boolean).join(' ') }, good ? text : pill(text, { tone: note.tone }));
  }
  function linkHelpPart(v, t) {
    const help = linkHelp(v, t, { logs: ctx.admin });
    return help ? h('p', { class: 'faint now-link-help' }, help) : null;
  }
  // [the word, what helps]. Until the first answer is in, their place is kept unseen, so the page below does not move when
  // they come (on a phone the word is a row of its own): as the last answer had them, else the word of a good connection
  // for a car that has SMO logs
  function linkParts() {
    if (!linkWaits && link?.last && tooOld(linkAt, ctx.api.now())) return [h('span', { class: 'now-link faint', title: CHECKING.title }, `SMO: ${CHECKING.text}`), null];
    if (!linkWaits) return [linkPart(link, ctx.api.now()), linkHelpPart(link, ctx.api.now())];
    const was = linkKept.get(cid);
    const parts = was ? [linkPart(was.v, was.t), linkHelpPart(was.v, was.t)]
      : [now.inputs?.some((i) => i?.kind === 'smo') ? h('span', { class: 'faint', 'aria-hidden': 'true' }, 'SMO: Connected · -60 dBm Wi-Fi') : null, null];
    for (const el of parts) el?.classList.add('now-link-wait');
    return parts;
  }
  async function loadLink() {
    const n = ++linkAsked;
    linkAskedAt = ctx.api.now();
    try {
      const v = await ctx.api.get(`cars/${encodeURIComponent(cid)}/link`, null, { fresh: true });
      if (!ctx.alive() || n < linkShown) return; // (one asked for later was answered before it)
      linkShown = n;
      link = v;
      linkAt = ctx.api.now();
      linkKept.set(cid, { v, t: linkAt });
    } catch { // an older server, or no answer: the last word stays and goes on by the clock
      if (!linkWaits || !ctx.alive()) return;
    }
    linkWaits = false;
    if (now) paint('inputs');
  }

  function paintInputs() {
    const ins = now.inputs || [];
    // TeslaFi's data is stamped with TeslaFi's own time: old while the connection works means TeslaFi has had nothing
    // new from the car (its problem) or its times are read in the wrong zone (the account's setting)
    // (nothing of a sold car is taken any more: its data is old as it should be)
    const dn = state.isSold(car) ? null : dataNote(ins, now.state, ctx.api.now());
    // whether what is shown is live, in every case: the car's live stream (live, or stopped and what is shown
    // instead), else near-live from quick logs, not live (the newest value's age and input), asleep or offline
    const lp = liveStatus(now, ctx.api.now(), { prev: statusShown });
    statusShown = lp.state; statusText = lp.text;
    if (statusSaid != null && statusSaid !== lp.spoken) liveSay.textContent = lp.spoken;
    statusSaid = lp.spoken;
    const [linkWord, linkHint] = linkParts();
    redraw(inputsSlot,
      h('span', { class: 'now-live', dataset: { state: lp.state }, title: lp.title }, pill(h('span', null, statusWords(lp)), { tone: lp.tone }),
        // (the stream sends but this Overview does not show it: where an admin turns it on)
        lp.state === 'hidden' && ctx.admin ? panelLink(`${state.buildUrl('settings-cars', { car: cid })}#live-overview`, 'Show it here', { class: 'panel-link now-live-where', title: 'Settings: Cars, the car\'s Live stream: Show on the Overview' }) : null),
      linkWord,
      ins.length ? inputsLine(ins, ago, ctx.api.now()) : h('span', { class: 'src-inputs' }, h('span', { class: 'src-inputs-label' }, 'Live inputs'), h('span', { class: 'faint' }, 'none: no SMO log, and no API input set up for this car has sent data')),
      ctx.admin ? panelLink(`${state.buildUrl('settings-cars', { car: cid })}#data-sources`, 'Change order', { class: 'panel-link now-inputs-order', title: 'Which input wins when two cover the same time: Settings: Cars, Data sources' }) : null,
      car.sources?.length ? h('span', { class: 'now-inputs-hist' }, h('span', { class: 'faint' }, 'History: '), srcMark(car)) : null,
      linkHint,
      dn ? h('p', { class: 'note warn now-inputs-data', role: 'status', dataset: { kind: dn.kind } }, icon('warn', 'ico--sm'), ' ', dn.text) : null);
  }

  function paintBanner() {
    const n = now;
    const midDrive = n.state === 'driving' && n.stale;
    // no data: no sample at all (an unknown state with fresh values is not "no data")
    const none = !n.at_ms;
    // (nothing new comes of a sold car)
    const show = (n.stale || none) && !state.isSold(car);
    // no log for over a day, as the server said when this page opened (a log that came since ends it; an API's reading does not)
    const silent = !none && !midDrive && (car.attention || []).includes('upload_silence') && !(n.smo_received_ms > openedAt);
    // a car that sleeps sends nothing: that is no fault (one that no input reads, an import's alone, gets nothing new when it wakes)
    const sleeps = !none && !silent && n.state === 'asleep' && n.inputs?.length > 0;
    redraw(banner, h('div', {
      class: ['stale-banner', (none || sleeps) && 'stale-banner--offline'], role: 'status', hidden: !show,
      cover: ['summary.state.drive_offline', 'summary.data.restored_values'],
    }, icon(none ? 'question' : sleeps ? 'moon' : 'clock'),
    h('p', null,
      h('b', null, midDrive ? 'Data stopped during a drive. ' : none ? 'No data for now. ' : sleeps ? 'The car is asleep. ' : 'Old data. '),
      `The newest values are from ${n.at_ms ? formatDateTime(n.at_ms, tz) : 'a while ago'} (${n.at_ms ? ago(n.at_ms) : '—'}). `,
      midDrive ? 'The drive is shown up to there and is finished when later logs arrive. ' : '',
      sleeps ? 'This is normal: new values come when it wakes.' : 'Values below are from then; one recorded earlier still shows its own age.',
      silent ? [' No log for over a day. If the car was driven since, check the CAN Bridge’s power and network. ', h('a', { class: 'link', href: state.buildUrl('health', { car: cid }) }, 'What to check')] : null)));
  }

  // Tesla's Service mode battery health test: the car drains its pack on purpose while parked, so the draw is not a fault
  function paintHealthTest() {
    const w = bannerWords(now.flags?.battery_health_test, tz);
    redraw(htBanner, h('div', { class: 'stale-banner ht-banner', role: 'status', hidden: !w },
      icon('battery'),
      w ? h('p', null, h('b', null, `${w.lead} `), `${w.text} `) : null));
  }

  /* ---------- the gauge panel */
  // the pack's voltage and current (the BMS on the CAN bus), each with the age of its reading; the current named into
  // or out of the pack; "—" with why while the BMS sent none
  function packStats(n) {
    const pa = val(n.pack_a);
    const why = 'No reading: the battery management system’s voltage and current come only from a CAN log';
    const dir = pa == null ? 'pack current' : Math.abs(pa) < 0.05 ? 'no current' : pa > 0 ? 'into the pack' : 'out of the pack';
    // the 12 V battery beside them, as the Car status row says it ("15.7 V · resting"): the voltage as the figure, its
    // state on the line under it, in two words at most (whole in its title): it never takes a line more than the words
    // under the pack's voltage. An old figure's age is on that line too
    const lv = val(n.lv_v), lvNow = lvStateOf(val(n.lv_battery_a), val(n.lv_dcdc_a));
    const fig = (pair, v, kind) => (v == null ? null : aged(pair, quantity(v, kind, { digits: PACK_DIGITS }), n.at_ms, { note: false }));
    const under = (pair, words, title = null) => h('span', { title }, words, isOld(pair, n.at_ms) ? ageNote(at(pair)) : null);
    return h('div', { class: 'gauge-stats gauge-stats--pack' },
      metric('Pack voltage', fig(n.pack_v, val(n.pack_v), 'voltage'), null, { size: 'sm', explain: under(n.pack_v, 'high-voltage battery'), why }),
      metric('Pack current', fig(n.pack_a, pa == null ? null : Math.abs(pa), 'current'), null, { size: 'sm', explain: under(n.pack_a, dir), why }),
      metric('12 V battery', fig(n.lv_v, lv, 'voltage'), null, { size: 'sm', explain: lv != null && lvNow ? under(n.lv_v, lvNow.replace(' by the car', ''), `Low-voltage battery: ${lvNow}`) : under(n.lv_v, 'low-voltage battery'), why: 'No reading: the 12 V battery’s voltage comes only from a CAN log' }));
  }

  // what the car says of a lithium 12 V battery, under that row: its four cells, how far they are apart, its temperature
  // and the voltage it is charged to. Nothing at all for a car that does not send them
  function lvDetails(n) {
    const c = n.lv_cells;
    if (!c || c.v?.length !== 4) return null;
    const row = (name, text) => h('div', null, h('dt', null, name), h('dd', null, text));
    return h('div', { class: 'lv-cells', role: 'group', 'aria-label': '12 V battery details' },
      h('p', { class: 'lv-cells-head' }, aged({ value: c.v, at_ms: c.at_ms }, '12 V battery cells', n.at_ms)),
      h('dl', null, c.v.map((v, i) => row(`Cell ${i + 1}`, lvCell(v)))),
      h('dl', null, row('Imbalance', lvCell(c.imbalance_v)), row('Temperature', format(c.temp_c, 'temperature')), row('Target', lvVolts(c.target_v))));
  }

  // what was left open, low or unlocked while the car stands or charges with nobody in it, each a button to its panel
  // below (two or more doors and lids: one for all). What was read a while ago says how old that is. A stale window or
  // lock is no news of a car that is awake; of one asleep it is the last word, when it was current as the car fell
  // asleep. An unlocked car is only while it sleeps (one awake may just have been left)
  const ASLEEP_NEAR_MS = 60 * 60000;
  const goPanel = (e) => document.getElementById(e.currentTarget.dataset.go)?.scrollIntoView({ behavior: 'smooth', block: 'start' });
  function leftSo(n) {
    const f = n.flags || {}, o = n.off_can || {};
    if (!['parked', 'asleep', 'charging'].includes(n.state) || val(f.user_present) === true || state.isSold(car)) return [];
    const out = [];
    const add = (go, text, pair = null) => {
      const t = at(pair);
      out.push(h('button', { class: ['pill pill--lg pill--warm pill--go', n.stale && 'is-stale'], type: 'button', dataset: { go }, title: 'Show it on this page', onclick: goPanel },
        icon('warn'), text, t != null && ctx.api.now() - t > 10 * 60000 ? h('span', { class: 'pill-age' }, '· ', agoEl(t)) : null));
    };
    const doors = TYRES.filter(([k]) => val(f.doors?.[k]) === true).map(([k, name]) => [`${name} door`, f.doors[k]]);
    const lids = [[lidName(), f.trunk], ['Frunk', f.frunk]].filter(([, pair]) => val(pair) === true);
    const open = [...doors, ...lids];
    if (open.length > 1) {
      const names = [doors.length ? (doors.length > 1 ? 'doors' : 'door') : null, ...lids.map(([name]) => name.toLowerCase())].filter(Boolean);
      const oldest = open.map(([, pair]) => pair).filter((p) => at(p) != null).sort((a, b) => at(a) - at(b))[0];
      add('doors', `${open.length} open: ${names.join(', ')}`, oldest);
    } else if (open.length) add('doors', `${open[0][0]} open`, open[0][1]);
    const lastWord = (pair) => (pair?.stale && n.state === 'asleep' && n.at_ms != null && at(pair) >= n.at_ms - ASLEEP_NEAR_MS ? val(pair) : fresh(pair));
    if (lastWord(o.windows_open) === true) add('locks', 'Window open', o.windows_open);
    const tv = tyreView(n), low = [0, 1, 2, 3].filter((i) => tv.low[i] === true);
    if (low.length) add('tyres', low.length > 1 ? `${low.length} tyres low` : tv.mapped ? `${TYRES[low[0]][1]} tyre low` : 'A tyre is low');
    if (n.state === 'asleep' && lastWord(o.locked) === false) add('locks', 'Unlocked', o.locked);
    return out;
  }
  // a Model Y's power liftgate is its trunk (one value, from the trunk latch or the liftgate): named as the car has it
  const lidName = () => (/model y/i.test(car.model || '') ? 'Liftgate' : 'Trunk');

  function paintGauge() {
    const n = now, c = n.charge || {};
    // the % the car's screen and the app show: what can be used now, else (not known) the stored one. The stored one is
    // in the hover title, and the range at 100 % goes on being worked out with it
    const soc = batteryNow(n), stored = val(n.soc_pct), socFrom = val(n.usable_soc_pct) != null ? n.usable_soc_pct : n.soc_pct;
    const tenth = (v) => format(v, 'percent', { digits: 1 });
    const differs = stored != null && soc != null && tenth(stored) !== tenth(soc);
    const socTitle = differs ? `Can be used now: ${tenth(soc)}. Stored in the battery: ${tenth(stored)}. The colder the battery, the less of it can be used until it warms up.` : null;
    // the car's own figure keeps its own time: one well older than the newest data says how old it is
    const socAt = at(socFrom), socOld = soc != null && socAt != null && n.at_ms != null && n.at_ms - socAt > 10 * 60000;
    // ideal when the viewer chose it and the car gives one; else the range the car shows, named as that (a Model 3/Y's
    // CAN gives no ideal range)
    const ideal = getUnits().range === 'ideal' && val(n.ideal_range_km) != null;
    const rangePair = possible(ideal ? n.ideal_range_km : n.range_km, 0);
    const limit = val(c.limit_pct);
    const charging = n.state === 'charging';
    const tone = n.stale || n.state === 'unknown' ? 'stale' : charging ? 'charging' : soc != null && soc < 20 ? 'low' : 'live';
    const full = val(rangePair) != null && stored ? (val(rangePair) / stored) * 100 : null;
    const pills = [updatingTag(n)].filter(Boolean);
    if (n.state === 'driving') {
      pills.push(h('span', { class: ['pill pill--lg pill--live', n.stale && 'is-stale'] }, icon('steer'), steadyFig(`Driving · ${format(val(n.speed_kph), 'speed')}`, [`Driving · ${format(100, 'speed')}`])));
      if (val(n.gear)) pills.push(h('span', { class: 'pill pill--lg pill--plain' }, `Gear ${val(n.gear)}`));
    } else if (charging) {
      const words = (kw) => `Charging · ${format(kw, 'power')}${val(c.kind) ? ` ${String(val(c.kind)).toUpperCase()}` : ''}`;
      pills.push(h('span', { class: 'pill pill--lg pill--warm' }, icon('bolt'), steadyFig(words(val(c.power_kw)), (val(c.kind) === 'dc' ? [150] : [7.5, 11.5]).map(words))));
    } else {
      const plugged = val(c.plugged);
      // (no word on the cable is not worth a pill beside one that says the charge is complete)
      if (plugged != null || val(c.status) !== 'complete') pills.push(h('span', { class: ['pill pill--lg', plugged ? 'pill--warm' : 'pill--plain', n.stale && 'is-stale'] }, icon('plug'), plugged ? 'Plugged in' : plugged === false ? 'Unplugged' : 'Plug not known'));
      if (val(c.status) === 'complete') pills.push(h('span', { class: 'pill pill--lg pill--live' }, icon('check'), 'Charge complete'));
    }
    // the car's Tow mode on: a small blue TOW beside the status (none while off or not known)
    if (val(n.flags?.tow_mode) === true) pills.push(h('span', { class: ['pill pill--tow', n.stale && 'is-stale'], title: 'Tow mode is on' }, 'TOW'));
    if (val(n.flags?.reduced_range)) pills.push(h('span', { class: 'pill pill--lg pill--warm', title: 'Part of the charge is locked by the cold battery, so the real range is lower.' }, icon('thermo'), 'Reduced range: cold'));
    pills.push(...leftSo(n));
    const [g, label] = gauge(soc, limit, tone);
    // the cold battery's snowflake before the range, as the car shows it (the same one as beside the battery's
    // temperature on the Temperatures card)
    const cold = coldNow();
    const snowV = cold.cold && val(n.battery_c) != null ? snowVariant(cid, cold.startMs) : null;
    const snow = snowV ? h('span', { class: `gauge-snow temp-snow--${snowV}`, role: 'img',
      title: cold.estimated ? 'Battery cold (estimated from its temperature): some energy and regen are limited until it warms' : 'Battery cold: some energy and regen are limited until it warms',
      'aria-label': cold.estimated ? 'Battery cold (estimated)' : 'Battery cold' }, icon(`snow-${snowV}`, 'ico--sm')) : null;
    redraw(gaugeSlot,
      h('div', { class: 'panel-head' }, h('h2', { class: 'panel-title' }, icon('battery'), 'Battery'),
        h('span', { class: 'faint' }, n.state === 'driving' ? `Driving since ${formatTime(n.since_ms, tz)}` : stateSince(n, lastKnown(n, ctx.api.now()), tz))),
      h('div', { class: 'gauge-main' },
        h('div', {
          class: ['gauge-wrap', `gauge--${tone}`], role: 'img', cover: ['overview.stat.battery_level', 'nr.dash.battery-level', 'nr.dash.battery-level.bands', 'summary.stat.soc'],
          'aria-label': `Battery ${pct(soc)}${differs ? ` (${tenth(stored)} stored)` : ''}, ${format(val(rangePair), 'range')} ${ideal ? 'ideal range' : 'range as the car shows'}${limit != null ? `, charge limit ${pct(limit)}` : ''}${snow ? ', battery cold' : ''}. Bands: under 20%, 20 to 80%, over 80%.`,
        }, g, label,
        h('div', { class: 'gauge-center' },
          h('div', { class: 'gauge-soc', title: socTitle }, soc != null ? format(soc, 'percent', { unit: false }) : '—', h('sup', null, '%')),
          socOld ? h('div', { class: 'gauge-caption', title: `Recorded ${ago(socAt)}${socFrom.sources?.[0]?.label ? `; ${socFrom.sources[0].label}` : ''}` }, `as of ${ago(socAt)}`) : null,
          h('div', { class: 'gauge-range', cover: ['summary.stat.range_preferred', 'overview.stat.range', 'nr.dash.ideal-range'] }, snow, aged(rangePair, format(val(rangePair), 'range'), n.at_ms)),
          h('div', { class: 'gauge-caption' }, `${ideal ? 'ideal range' : 'range as the car shows'}${n.stale ? ', last known' : ''}`))),
        h('div', { class: 'gauge-status' }, pills), telltales(n)),
      h('div', { class: 'gauge-stats' },
        metric('Charge limit', limit == null ? null : withVia(c.limit_pct, quantity(limit, 'percent')), null, { size: 'sm', cover: ['summary.stat.charge_limit', 'nr.dash.charge-limit'], why: val(c.plugged) === false ? 'Not plugged in' : 'Not sent yet' }),
        metric('In the pack', val(n.energy_remaining_kwh), 'energy', { size: 'sm', explain: 'energy remaining' }),
        metric('Full charge', full, 'range', { size: 'sm', explain: 'range at 100%' })),
      packStats(n),
      lvDetails(n),
      h('div', { class: 'gauge-est', cover: ['summary.stat.range_estimated', 'nr.dash.est-range'] },
        h('span', null, "Sentry Mate's estimate: "), h('b', null, format(val(n.est_range_km), 'range')),
        h('span', { class: 'faint' }, n.est_basis === 'wh_per_km_30d' ? ' · energy left over the last 30 days’ consumption' : ' · from energy left and recent consumption')));
  }

  /* ---------- the map */
  let map = null, marker = null, markerKey = null, trailFor = null;
  // the drive under way: how far, how long, its energy, and its consumption once 2 km make it mean something; a link to
  // its page once it has one
  function driveRow(n) {
    const d = n.drive, km = d?.distance_km, kwh = d?.energy_kwh, driveId = trailDriveId(n);
    const text = [format(km, 'distance'), dur((n.at_ms || 0) - (d?.start_ms ?? n.since_ms)), kwh != null ? format(kwh, 'energy') : null,
      kwh > 0 && km >= 2 ? format((kwh * 1000) / km, 'efficiency') : null].filter(Boolean).map((x, i, all) => (i < all.length - 1 ? [h('span', null, `${x} ·`), ' '] : h('span', null, x)));
    return driveId ? h('a', { class: 'link drive-figs', href: state.buildUrl('drive', { car: cid, drive: driveId }), title: 'Open this drive' }, text) : h('span', { class: 'drive-figs' }, text);
  }
  // what the car said of its route while it was fresh, by name, in the drive that began at `of`: those rows stay with
  // their age once they are old, so the card keeps its height. (Only on this page: one opened later shows no old route)
  let routeSeen = { of: null, names: new Set() };
  function paintPlace() {
    const n = now, loc = n.location || {};
    const plat = val(loc.lat), plon = val(loc.lon);
    const known = plat != null && plon != null;
    const placeName = loc.place?.name || loc.address?.short || (n.state === 'driving' ? 'On the road' : known ? 'Not a saved place' : 'No position yet');
    const area = [loc.address?.locality, loc.address?.region].filter(Boolean).join(', ');
    const detail = loc.place ? loc.address?.short : area || (known && !loc.address?.short ? spotText({ lat: plat, lon: plon }) : '');
    const c = n.charge || {};
    const rows = [];
    const still = n.state !== 'driving';
    if (!still) {
      rows.push(['Started', formatTime(n.drive?.start_ms ?? n.since_ms, tz)], ['This drive', driveRow(n)]);
      const rt = n.off_can?.route, of = n.drive?.start_ms ?? n.since_ms;
      if (routeSeen.of !== of) routeSeen = { of, names: new Set() };
      const kept = (k) => {
        if (fresh(rt?.[k]) != null) routeSeen.names.add(k);
        return routeSeen.names.has(k) ? val(rt?.[k]) : null;
      };
      const going = kept('destination');
      if (going) {
        const mins = kept('minutes'), left = kept('km'), there = mins != null ? at(rt.minutes) + mins * 60000 : null;
        const old = [rt.destination, mins != null && rt.minutes, left != null && rt.km].filter((p) => p && p.stale && at(p) != null).map(at);
        rows.push(['Going to', [going, old.length ? ageNote(Math.min(...old)) : null]]);
        const words = [there != null ? `about ${dayKey(there, tz) === dayKey(ctx.api.now(), tz) ? formatTime(there, tz) : when(there, tz)}` : null, left != null ? `${format(left, 'distance')} left` : null].filter(Boolean);
        if (words.length) rows.push(['Arrives', words.join(' · ')]);
      }
    } else if (n.state === 'charging') {
      rows.push(['Charging since', formatTime(n.since_ms, tz)]);
      // (the time is to the target the figures go to, as the Charging now card: 100 % in a battery health test)
      const target = chargeTarget(c);
      if (c.finish_ms) rows.push([target != null ? `Reaches ${pct(target)}` : 'Done', `about ${when(c.finish_ms, tz)}`]);
    } else {
      // (not since when it is in its state: a car asleep there, or woken since, has been there longer)
      if (n.here_since_ms) rows.push(['Here since', when(n.here_since_ms, tz)]);
      const port = CHARGE_STATUS[val(c.status)] || (val(c.plugged) ? 'Plugged in' : null);
      if (port) rows.push(['Charge port', port]);
      const start = plannedStart(n, ctx.api.now());
      if (start != null) rows.push(['Charging starts', when(start, tz)]);
    }
    // (how exact it is comes and goes from one position to the next: on this line, never a row of its own)
    if (at(loc.lat) != null) rows.push(['Position', aged(loc.lat, [agoEl(at(loc.lat), tz), val(loc.accuracy_m) != null ? ` · within ${format(val(loc.accuracy_m), 'length')}` : null], null)]);
    redraw(placeCard,
      h('div', { class: 'place-card-top' }, h('span', { class: ['place-icon', n.state === 'charging' && 'place-icon--warm', (n.stale || n.state === 'unknown') && 'place-icon--muted'] }, icon(n.state === 'driving' ? 'route' : loc.place ? 'home' : 'pin')),
        h('div', null, h('div', { class: 'place-name' }, still && loc.place?.id ? h('a', { class: 'link', href: state.buildUrl('places', { query: { place: loc.place.id } }), title: 'Open this saved place' }, placeName) : placeName),
          detail ? h('div', { class: 'place-detail' }, detail) : null,
          still && known && !loc.place && ctx.admin ? h('div', { class: 'place-detail' }, h('a', { class: 'link', href: state.buildUrl('places', { query: { lat: plat.toFixed(5), lon: plon.toFixed(5), new: 1 } }), title: 'Make a saved place at this spot' }, 'Save as a place')) : null)),
      h('dl', { class: 'place-card-rows' }, rows.map(([k, v]) => [h('dt', null, k), h('dd', null, v)])));
    const lat = val(loc.lat), lon = val(loc.lon);
    const outside = !!settings?.outside_links?.maps;
    redraw(mapTools,
      // (an iPhone shows no part of a page full screen: no button that does nothing)
      document.fullscreenEnabled ? h('button', { class: 'btn btn--sm map-btn', type: 'button', cover: 'summary.map.fullscreen', onclick: () => toggleFull() }, icon('monitor', 'ico--sm'), document.fullscreenElement ? 'Back to the page' : 'Full screen') : null,
      outside && lat != null
        ? h('a', { class: 'btn btn--sm map-btn', href: `https://www.openstreetmap.org/?mlat=${lat.toFixed(5)}&mlon=${lon.toFixed(5)}#map=17/${lat.toFixed(5)}/${lon.toFixed(5)}`, target: '_blank', rel: 'noopener noreferrer external', cover: 'summary.map.external_link' }, icon('ext', 'ico--sm'), 'Open in OpenStreetMap')
        : ctx.admin ? h('a', { class: 'map-chip', href: `${state.buildUrl('settings-maps')}#outside-links`, cover: 'summary.map.external_link', title: 'Links to outside map sites are off. Turn them on in Settings: Maps and addresses.' }, icon('lock', 'ico--sm'), 'Outside map links are off · ', h('span', { class: 'link' }, 'Change'))
        : h('span', { class: 'map-chip', cover: 'summary.map.external_link', title: 'Links to outside map sites are off. An admin can turn them on in Settings: Maps and addresses.' }, icon('lock', 'ico--sm'), 'Outside map links off'));
  }
  function toggleFull() {
    if (document.fullscreenElement) document.exitFullscreen?.();
    else mapPanel.requestFullscreen?.().catch(() => {});
  }
  ctx.on(document, 'fullscreenchange', () => { paintPlace(); map?.map.resize(); });

  async function mountMap() {
    const loc = now.location || {};
    const lat = val(loc.lat), lon = val(loc.lon);
    if (lat == null || lon == null) { mapEl.append(mapFallback('No position recorded yet.')); return; }
    try {
      map = await createMap(mapEl, ctx, { center: [lon, lat], zoom: SPOT_ZOOM, lazy: true, afterReady: true });
      if (!map) return;
      await map.ready;
      if (!ctx.alive()) return;
      placeMarker();
    } catch (e) {
      console.warn(e);
      replace(mapEl, mapFallback());
    }
  }
  // A map drawn again on a 4K screen takes longer than a frame (far longer without a graphics card), and a car
  // that is driving moves its marker up to once a second: while the page is being scrolled, and while the map is out of
  // view, the move waits; it is made once the scroll has rested with the map in view.
  const SCROLL_REST_MS = 250;
  let scrolledAt = -Infinity, restT = 0, markerWaits = false, mapSeen = true;
  const scrolling = () => performance.now() - scrolledAt < SCROLL_REST_MS;
  function markerRest() {
    restT = 0;
    if (!ctx.alive() || !markerWaits) return;
    if (scrolling()) { restT = setTimeout(markerRest, SCROLL_REST_MS); return; }
    if (mapSeen) placeMarker();
  }
  ctx.on(window, 'scroll', () => {
    scrolledAt = performance.now();
    if (markerWaits && !restT) restT = setTimeout(markerRest, SCROLL_REST_MS);
  }, { capture: true, passive: true });
  if (typeof IntersectionObserver === 'function') {
    const seen = new IntersectionObserver((es) => {
      mapSeen = es[es.length - 1].isIntersecting;
      if (mapSeen && markerWaits && !restT) restT = setTimeout(markerRest, 0);
    });
    seen.observe(mapEl);
    ctx.onCleanup(() => seen.disconnect());
  }
  ctx.onCleanup(() => clearTimeout(restT));

  function placeMarker() {
    if (!map) return;
    if (marker && (scrolling() || !mapSeen)) {
      markerWaits = true;
      if (!restT && mapSeen) restT = setTimeout(markerRest, SCROLL_REST_MS);
      return;
    }
    markerWaits = false;
    const n = now, loc = n.location || {};
    const lat = val(loc.lat), lon = val(loc.lon);
    if (lat == null) return;
    const tone = n.stale || n.state === 'unknown' ? 'muted' : n.state === 'charging' ? 'warm' : n.state === 'asleep' ? 'asleep' : 'live';
    const heading = n.state === 'driving' ? val(loc.heading_deg) : null;
    // The marker sits in the middle of what the place card leaves of the map. Where that middle is under the
    // tools at the bottom (the full screen button, the outside link or its "off" chip) or the map's own switch and
    // credit, as on a phone, the frame's bottom edge rises until the whole marker is above them.
    const pad = () => {
      const p = { ...padClear(mapEl, placeCard, { left: 4, top: 30, right: 0, bottom: 0, beside: true }), top: rpx(30) };
      const m = mapEl.getBoundingClientRect();
      if (!m.width || !m.height) return p;
      const reach = (marker?.getElement().offsetWidth || rpx(24)) / 2 + rpx(8);
      const x = m.left + (p.left + m.width - p.right) / 2;
      let y = m.top + (p.top + m.height - p.bottom) / 2;
      const over = [...mapTools.children, mapEl.querySelector('.maplibregl-ctrl-bottom-right')]
        .map((e) => e?.getBoundingClientRect()).filter((r) => r && r.width > 0 && r.height > 0).sort((a, b) => b.top - a.top);
      for (const r of over) {
        if (x + reach > r.left && x - reach < r.right && y + reach > r.top && y - reach < r.bottom) y = r.top - reach;
      }
      y = Math.max(y, m.top + Math.min(p.top + reach, m.height / 2));
      p.bottom = Math.max(p.bottom, Math.round(m.height + p.top - 2 * (y - m.top)));
      return p;
    };
    // live values come every few seconds: the map is drawn again only when the car moved, turned or changed
    // state (a map drawn again on a 4K screen takes longer than a frame and holds a scroll up)
    const key = JSON.stringify([lon, lat, tone, heading, pad()]);
    if (key === markerKey && marker) return;
    markerKey = key;
    marker?.remove();
    marker = carMarker(map, [lon, lat], { tone, heading });
    map.frame(() => map.map.jumpTo({ center: [lon, lat], padding: pad() }));
    // the drive's trail once the history has its row (a drive under way with none yet has no track: it is read
    // when the row comes, and once per drive)
    const trailId = trailDriveId(n);
    if (trailId && trailId !== trailFor) {
      trailFor = trailId;
      trailRead(ctx, trailId).then((t) => {
        if (!ctx.alive() || !map) return;
        const coords = (t.features || []).flatMap((f) => f.geometry.coordinates.map((c) => [c[0], c[1]]));
        if (coords.length < 2) return;
        // (a later drive's trail takes the place of the one drawn before)
        const drawn = map.map.getSource('trail');
        if (drawn) drawn.setData({ type: 'Feature', properties: {}, geometry: { type: 'LineString', coordinates: coords } });
        else addRoute(map, coords, 'trail', { thin: true });
      }).catch(() => {});
    }
  }

  /* ---------- the cold battery: the spell now, from the battery's lowest temperatures (battery-temp.js). The
     history is read once per 15-minute bucket (also when the read fails: no retry until the next bucket) and kept;
     each repaint works the spell out again from it and the reading now, so a new reading counts at once */
  let coldHist = null, coldFor = null, coldLearning = false;
  const coldNow = () => {
    const rr = val(now.flags?.reduced_range);
    if (!coldHist && rr !== true) return { cold: false, startMs: null, estimated: true };   // (history not read yet)
    return coldSpell({ ...(coldHist || {}), nowC: val(now.battery_c), nowMs: Date.now(), reducedRange: rr });
  };
  async function learnCold() {
    const c = val(now.battery_c), rr = val(now.flags?.reduced_range);
    // warm and not said to be reduced: no spell, nothing to read (the next cold reading reads the history again)
    if (!(typeof c === 'number' && c <= COLD.off_c) && rr !== true) {
      const had = coldHist != null;
      coldHist = null; coldFor = null;
      if (had) { paintGauge(); paintLive(); }
      return;
    }
    const bucket = Math.floor(Date.now() / COLD_BUCKET_MS);
    if (coldLearning || coldFor === bucket) return;
    coldLearning = true;
    try {
      const to = (bucket + 1) * COLD_BUCKET_MS;
      const r = await ctx.api.get(`cars/${encodeURIComponent(cid)}/series`, { fields: 'battery_c', agg: 'min', from_ms: to - COLD_LOOKBACK_MS, to_ms: to, max_points: 1000 });
      if (!ctx.alive()) return;
      coldHist = { tMs: r.t_ms || [], mins: r.values?.['battery_c.min'] || r.values?.battery_c || [] };
    } catch {
      if (!ctx.alive()) return;
      // no history: the reading now stands for this bucket, so the spell keeps the start it is given here
      coldHist = { tMs: [bucket * COLD_BUCKET_MS], mins: [typeof c === 'number' ? c : null] };
    } finally { coldLearning = false; coldFor = bucket; }
    paintGauge();
    paintLive();
  }

  /* ---------- the live panels */
  function paintLive() {
    const n = now, c = n.charge || {}, f = n.flags || {};
    const newest = n.at_ms;
    // the Temperatures card's inputs: the battery's range now (everyday, or the band it is warmed to for
    // Supercharging) and its cold spell, the set points line that goes under the card, and the tyres as judged
    const bc = val(n.battery_c);
    const cold = coldNow();
    const br = batteryRange({ preconditioning: val(f.battery_preconditioning) === true, dc: val(c.kind) === 'dc', batteryC: typeof bc === 'number' ? bc : null });
    const setp = (pair) => { const s = setpointOf(pair); return s == null ? null : s.text ?? format(s.value, 'temperature'); };
    const climateLine = setp(n.setpoint_left_c) == null && setp(n.setpoint_right_c) == null
        ? h('p', { class: 'setpoints', cover: 'overview.stat.driver_temp' }, `Climate ${(CLIMATE[val(f.climate)] || 'not known').toLowerCase()}`, h('span', { class: 'faint' }, val(f.climate) === 'off' ? ' · the car sends no set point while climate is off' : ' · no set point from this car'))
        : h('p', { class: 'setpoints', cover: 'overview.stat.driver_temp' }, 'Climate set to ',
          [[setp(n.setpoint_left_c), 'left'], [setp(n.setpoint_right_c), 'right']].filter(([x]) => x != null).flatMap(([x, side], i) => [i ? ', ' : null, h('b', null, x), ` ${side}`]),
          CLIMATE[val(f.climate)] ? h('span', { class: 'faint' }, ` · climate ${CLIMATE[val(f.climate)].toLowerCase()}`) : null);
    const tv = tyreView(n);

    // the car: 12 V, odometer, software, data age
    const sw = n.software || {};
    const srcWord = { teslamate: 'imported from TeslaMate', teslafi: 'imported from TeslaFi', teslamate_local: 'read live from local TeslaMate', teslafi_api: 'read live from TeslaFi',
      tesla_api: 'read from the Tesla API', owner: 'typed by the owner', build_match: 'matched by its module builds' }[sw.version_source] || null;
    const srcShort = { teslamate: 'TeslaMate import', teslafi: 'TeslaFi import', teslamate_local: 'local TeslaMate', teslafi_api: 'TeslaFi',
      tesla_api: 'the Tesla API', owner: 'typed by the owner', build_match: 'module builds' }[sw.version_source] || null;
    // (a version with the builds changed since: the last named one, or the car settings' typed one, until a source names the install)
    const swFrom = sw.version
      ? [srcShort, sw.version_since_ms ? `since ${formatDate(sw.version_since_ms, tz, { weekday: false })}` : null,
        sw.changed_since_ms != null ? `the car installed an update ${formatDate(sw.changed_since_ms, tz, { weekday: false })} not named yet` : null].filter(Boolean).join(', ')
      : sw.changed_since_ms != null
        ? `the car installed an update ${formatDate(sw.changed_since_ms, tz, { weekday: false })}; it is named by itself once TeslaMate, TeslaFi or the Tesla API reports the version`
        : 'not on the CAN bus; TeslaMate, TeslaFi, the Tesla API or an import gives it by itself (Software)';
    // the version with where it came from, beside it
    const swValue = h('span', { class: 'sw-now-val' },
      h('a', { class: 'link', href: ctx.link('software'), title: sw.version ? `Version ${srcWord || 'from another input'}${sw.version_since_ms ? `, since ${formatDate(sw.version_since_ms, tz, { weekday: false })}` : ''} (the car sends no version text on CAN)` : `Not known: ${swFrom}` },
        sw.version || (sw.changed_since_ms != null ? 'not named yet' : 'not known')),
      sw.version && srcShort ? h('span', { class: 'faint sw-now-src' }, ` · ${srcShort}`) : null);
    const speedV = val(n.speed_kph), powerV = val(n.power_kw);
    // while the car's live stream is over the Now: the note says so instead of how long the logs take
    const liveNow = liveNote(n.live, ctx.api.now());
    // how far behind the car the logs are (SMO's newest log's arrival, the server's clock, less its newest value's time),
    // in the same words for the "Newest value" row, the note under it and the status beside the name
    const lagWords = lagSentence(logLagS(n));
    // when SMO's newest log came (the Now's own `received_ms` is an API input's reading when that came later)
    const logRcv = (n.inputs || []).find((i) => i?.kind === 'smo')?.received_ms ?? n.received_ms;
    // while driving: the cruise / Autopilot set speed and the speed limit the car knows, beside the speed. These and
    // the drive units' power show only while driving and only as their own reading from about the newest value of the
    // car's CAN bus, its logs' or its live stream's (whileDriving): the Now keeps the last drive's when the car stops
    // sending them (SNA or NONE frames, a sleeping chassis bus), which is not now's
    const live = whileDriving(n);
    const speedExtra = [[live(n.set_speed_kph), 'set'], [live(n.speed_limit_kph), 'limit']].filter(([x]) => x != null);
    // the 12 V battery's state by its own current (positive charging it), as Sentry Six Manager words it (the Battery
    // panel says the same: pack-now.js)
    const lvA = val(n.lv_battery_a);
    const lvDcdc = val(n.lv_dcdc_a);
    const lvState = lvStateOf(lvA, lvDcdc);
    // temperatures: one plain scale (0-60 °C, longer to fit a hotter reading), the normal ranges shaded (the battery's:
    // cold in blue, everyday, and the band it is warmed to for Supercharging), then the parts only the car's CAN bus
    // gives (each drive unit, the coolant, the charge port's pins: a row only where the car sent a reading), set points
    const scale = (cv, bands) => {
      const p = (x) => clamp(((x - 0) / br.max) * 100, 0, 100);
      return h('span', { class: 'temp-scale', 'aria-hidden': 'true' },
        ...(bands || []).map(([lo, hi, kind]) => h('i', { class: ['temp-band', kind && `temp-band--${kind}`], vars: { '--x': `${p(lo).toFixed(1)}%`, '--w': `${(p(hi) - p(lo)).toFixed(1)}%` } })),
        cv != null ? h('i', { class: 'temp-tick', vars: { '--x': `${p(cv).toFixed(1)}%` } }) : null);
    };
    // the battery's bands (cold, everyday, Supercharging)
    const batteryBands = [[0, COLD.on_c, 'cold'], BATTERY_RANGE.normal.band, [...SUPERCHARGE_BAND, 'super']];
    // "24 / 23 / 25 °C": the unit once, after the last number
    const degrees = (xs) => { const ps = xs.map((x) => unitParts(x, 'temperature', { digits: 0 })); const u = ps[ps.length - 1]; return `${ps.map((p) => p.number).join(' / ')}${u.sep ?? ' '}${u.unit}`; };
    const units = driveUnits(n, live);
    const pins = chargePins(n);
    const pt = val(n.powertrain_inlet_c);
    const temps = panel({ title: 'Temperatures', icon: 'thermo', cls: 'temps-card', side: [h('span', { class: 'faint temps-age' }, steadyAgo(newest, tz, ctx.api.now())), panelLink(ctx.link('thermal'), 'Thermal', { title: 'The coolant and refrigerant loops, live' })] },
      h('div', { class: 'temp-rows' },
        [['Outside', n.outside_c, null, ['summary.stat.outside_temp', 'overview.stat.outside_temp']],
          ['Cabin', n.cabin_c, [[18, 24]], ['summary.stat.inside_temp', 'overview.stat.inside_temp']],
          ['Battery', n.battery_c, batteryBands, null]].map(([l, pair, band, cv]) => {
          const battery = l === 'Battery';
          const high = battery && batteryHigh(val(pair), br);
          // the snowflake while the battery is cold (beside its temperature, and on the gauge before the range)
          const snow = battery && cold.cold && val(pair) != null ? h('span', { class: `temp-snow temp-snow--${snowVariant(cid, cold.startMs)}`, role: 'img',
            title: cold.estimated ? 'Battery cold (estimated from its temperature): some energy and regen are limited until it warms' : 'Battery cold: some energy and regen are limited until it warms',
            'aria-label': cold.estimated ? 'Battery cold (estimated)' : 'Battery cold' }, icon(`snow-${snowVariant(cid, cold.startMs)}`, 'ico--sm')) : null;
          // (the snowflake ends the label's cell, so it sits right before the reading and never pushes it out)
          const row = h('div', { class: ['temp-row', high && 'is-high'] }, h('span', { class: ['temp-label', snow && 'temp-label--snow'] }, l, snow),
            h('span', { class: 'temp-val', title: high ? `Above the normal range${br.reason ? ` while ${br.reason}` : ''}` : null }, aged(pair, quantity(val(pair), 'temperature', { why: val(pair) == null ? (l === 'Cabin' ? 'Not sent by this car' : 'No reading') : null }), newest)), scale(val(pair), band));
          if (cv) cover(row, cv);
          return row;
        })),
      h('div', { class: 'temp-axis', 'aria-hidden': 'true' }, h('span', null, format(0, 'temperature', { digits: 0 })), h('span', { class: 'temp-axis-keys' }, h('span', { class: 'temp-axis-key temp-axis-key--cold' }, h('i'), 'cold'), h('span', { class: 'temp-axis-key' }, h('i'), 'normal'), h('span', { class: 'temp-axis-key temp-axis-key--super' }, h('i'), 'Supercharging')), h('span', null, format(br.max, 'temperature', { digits: 0 }))),
      br.reason ? h('p', { class: 'temp-note' }, `While ${br.reason}, ${format(br.band[0], 'temperature', { digits: 0 })} to ${format(br.band[1], 'temperature', { digits: 0 })} is normal for the battery.`) : null,
      units.length || pt != null || pins ? h('div', { class: 'temp-parts' }, kv([
        // each drive unit: its stator, and its rotor magnet and inverter where the car sends them; its power while driving
        ...units.map((u) => {
          const more = [...[['magnet', u.magnet], ['inverter', u.inverter]].filter(([, x]) => x != null).map(([w, x]) => kvPart(`${w} ${format(x, 'temperature', { digits: 0 })}`)),
            // (as wide as a strong pull or regen: the line never wraps anew, on a phone, as the sign comes and goes)
            u.kw != null ? kvPart(steadyFig(format(u.kw, 'power'), [format(-1.5, 'power'), format(-288, 'power')]), 'kv-end') : null].filter(Boolean);
          return [u.label, aged(u.pair, kvPieces(format(u.stator, 'temperature', { digits: 0 }), more.length ? more : null), newest),
            { title: 'The motor’s stator, rotor magnet and inverter, as the car sends them' }];
        }),
        pt == null ? null : ['Coolant', aged(n.powertrain_inlet_c, format(pt, 'temperature'), newest), { title: 'The coolant at the drive unit’s inlet' }],
        // the charge port's pins: sent while the car charges or its port door is open
        pins ? ['Charge port pins', aged(pins.pair, degrees(pins.values), newest), { title: 'The charge port’s pin temperatures, as the car sends them while it charges or its port door is open' }] : null,
      ])) : null,
      climateLine);

    // tyres: all four at all times, with the recommended pressure (the car's, typed, or the door placard's).
    // Flagged at 10 % under it, as the server judges: a cold morning takes a few percent off every tyre, a slow
    // leak goes well past that (a TPMS warning starts at about 20 to 25 % under). Each tyre's temperature under its
    // pressure where the car sends one. Until the sensors are known to sit on their wheels they are named by the car's
    // own slots ("Sensor 1" to "Sensor 4") and no wheel of the drawing is marked
    const tyres = tv.kpa;
    // a tenth of a psi: the sensors send steps of about a third of one (bar has its two decimals already)
    const pressure = getUnits().pressure === 'psi' ? { digits: 1 } : {};
    const byWheel = tv.mapped || tyres.every((p) => p == null);
    // the tyre sensors send their own battery only while they are awake (mostly while driving): when the newest was read
    const battAt = byWheel ? Math.max(0, ...(n.tyres_battery_v || []).map((p) => (val(p) == null ? 0 : at(p) || 0))) : 0;
    const battOld = battAt > 0 && newest != null && newest - battAt > 10 * 60000;
    // a sensor read well before the newest of the four (it went quiet): the line under the card names it with its age
    const battQuiet = (i) => battAt - (at(n.tyres_battery_v?.[i]) ?? 0) > 10 * 60000;
    const quiet = TYRES.map(([, label], i) => [label, n.tyres_battery_v?.[i], i]).filter(([, p, i]) => byWheel && typeof val(p) === 'number' && at(p) != null && battQuiet(i));
    const tyre = ([, label], i, right) => {
      const v = tyres[i];
      const isLow = tv.low[i] === true;
      const tc = val(n.tyres_c?.[i]);
      const bv = byWheel ? val(n.tyres_battery_v?.[i]) : null;
      return h('div', { class: ['tire', right && 'tire--r', isLow && 'is-low'] },
        h('span', { class: 'tire-pos' }, byWheel ? label : `Sensor ${i + 1}`),
        h('span', { class: 'tire-val' }, aged(n.tyres_kpa?.[i], quantity(v, 'pressure', { ...pressure, why: v == null ? 'No reading' : null }), newest)),
        typeof tc === 'number' ? h('span', { class: 'tire-temp' }, aged(n.tyres_c[i], format(tc, 'temperature', { digits: 0 }), newest)) : null,
        // the tyre sensor's own battery; how old it is stands under the card
        typeof bv === 'number' ? h('span', { class: ['tire-temp tire-batt', battQuiet(i) && 'is-old'], title: `The battery inside the ${label.toLowerCase()} tyre's pressure sensor, read ${formatDateTime(at(n.tyres_battery_v[i]), tz)}. A good one reads about 3 V, a little less in the cold.` }, icon('battery', 'ico--sm'), h('span', { class: 'sr-only' }, 'Sensor battery '), format(bv, 'voltage', { digits: 2 })) : null,
        isLow ? h('span', { class: 'tire-note' }, `${format(tv.against[i] - v, 'pressure', pressure)} under`) : null);
    };
    const wheel = (i) => (byWheel && tv.low[i] === true ? 'wheel is-low' : 'wheel');
    const tyrePanel = panel({ title: 'Tyres', icon: 'tire', id: 'tyres', cover: 'summary.flag.tire_pressure_warning', side: h('span', { class: 'faint' }, agoEl(at(n.tyres_kpa?.[0]) ?? newest, tz)) },
      h('div', { class: 'tires', title: tyresTitle(n) || null },
        tyre(TYRES[0], 0, false),
        svg('svg', { class: 'car-top', viewBox: '0 0 64 118', 'aria-hidden': 'true', focusable: 'false' },
          svg('rect', { class: wheel(0), x: 2, y: 17, width: 9, height: 22, rx: 3 }), svg('rect', { class: wheel(1), x: 53, y: 17, width: 9, height: 22, rx: 3 }),
          svg('rect', { class: wheel(2), x: 2, y: 79, width: 9, height: 22, rx: 3 }), svg('rect', { class: wheel(3), x: 53, y: 79, width: 9, height: 22, rx: 3 }),
          svg('rect', { class: 'body', x: 9, y: 3, width: 46, height: 112, rx: 19 }),
          svg('path', { class: 'glass', d: 'M15.5 36 Q32 28 48.5 36 L45.5 52 Q32 48 18.5 52 Z' }),
          svg('path', { class: 'glass', d: 'M18.5 86 Q32 90 45.5 86 L47.5 98 Q32 103 16.5 98 Z' })),
        tyre(TYRES[1], 1, true), tyre(TYRES[2], 2, false), tyre(TYRES[3], 3, true)),
      battAt > 0 ? h('p', { class: 'note tire-batt-note' }, icon('battery', 'ico--sm'), h('span', null, 'Each tyre sensor’s own battery, about 3 V when good.', battOld ? [' Read ', agoEl(battAt, tz), ': the sensors send it while driving.'] : null,
        quiet.map(([label, p]) => [` ${label} read `, agoEl(at(p), tz), '.']))) : null);

    const vehicle = panel({ title: 'Car status', icon: 'car', cover: 'nr.dash.panel.car-status' },
      kv([
        // (a value the car has never sent is left out: no bare dash)
        speedV == null ? null : ['Speed', aged(n.speed_kph, n.state === 'driving'
          // (the line of the set speed and the limit is there without them too: they come and go on a drive)
          ? kvPieces(format(speedV, 'speed'), speedExtra.map(([x, w]) => kvPart(`${w} ${format(x, 'speed', { digits: 0 })}`)), { cls: 'kv-more--speed' })
          : h('span', null, format(speedV, 'speed')), newest), { icon: 'steer', cover: 'summary.stat.speed', title: n.state === 'driving' ? 'Speed the car shows' : 'Standing still' }],
        // (the server's power is out of the pack, so below zero it flows in: shown as its size after which way it goes, so the
        // figure keeps its place at the edge)
        powerV == null ? null : ['Power', aged(n.power_kw, h('span', null, powerV < -0.05 ? h('span', { class: 'faint' }, n.state === 'driving' ? 'regen ' : 'into the pack ') : null, format(powerV < -0.05 ? -powerV : powerV, 'power')), newest), { icon: 'bolt', title: 'Power out of the battery, or into it while it charges or regenerates. Into the pack is less than from the charger: the car uses some, and while charging it may heat the battery.' }],
        val(n.lv_v) == null ? null : ['12 V battery', aged(n.lv_v, h('span', null, lvVolts(val(n.lv_v)), lvState ? h('span', { class: 'faint' }, ` · ${lvState.replace(/ by the car$/, '')}`, / by the car$/.test(lvState) ? h('span', { class: 'sr-only' }, ' by the car') : null) : null), newest),
          { icon: 'battery', title: [lvState ? `Low-voltage battery: ${lvState}` : null, lvA != null ? `The 12 V battery's own current: ${Math.abs(lvA).toFixed(2)} A ${lvA >= 0 ? 'in' : 'out'}` : null, lvDcdc != null ? `the DC-DC converter gives ${lvDcdc.toFixed(1)} A` : null].filter(Boolean).join('; ') || null }],
        val(n.odometer_km) == null ? null : ['Odometer', h('a', { class: 'link', href: ctx.link('statistics'), title: 'Distance over time on Statistics' }, format(val(n.odometer_km), 'odometer')), { icon: 'odo', cover: ['summary.stat.odometer', 'overview.stat.odometer', 'overview.link.mileage'] }],
        ['Software', swValue, { icon: 'chip', cover: ['summary.stat.version', 'overview.stat.firmware', 'overview.link.updates'] }],
        ['Firmware', h('span', { class: 'car-fw-links' },
          h('a', { class: 'link', href: `${ctx.link('software')}#firmware`, title: 'The fingerprints of the modules\' firmware, as the car sends them' }, 'Modules'),
          h('a', { class: 'link', href: `${ctx.link('software')}#firmware-history`, title: 'Every fingerprint each module has had, with the version it came with, over time' }, 'History')), { icon: 'chip' }],
        n.at_ms == null ? null : ['Newest value', agoEl(n.at_ms, tz), { icon: 'live', cover: ['nr.dash.last-update', 'summary.data.live_push'], title: `Recorded ${formatDateTime(n.at_ms, tz)}. ${liveNow ? `From the car's live stream, ${liveRate(n.live)}` : lagWords}; this page updates by itself.` }],
        logRcv == null ? null : ['Log received', agoEl(logRcv, tz), { icon: 'upload' }],
      ]),
      h('p', { class: 'note', dataset: { live: liveNow ? 'live' : null } }, liveNow || `${lagWords}, and this page updates by itself; an older value shows its own age. `,
        h('a', { class: 'link', href: ctx.link('health'), cover: 'summary.data.prefs_snapshot' }, 'Every signal'), ` · values in your units (${unitLabel('distance')}, ${unitLabel('temperature')}, ${unitLabel('pressure')}); they change at once when you change your units.`));

    // why the car is awake
    const buses = Object.fromEntries((n.buses || []).map((b) => [b.bus, b.awake]));
    // (a wake flag the Doors and modes card shows On is a reason too, whatever the server listed: the card never says
    // nothing keeps the car awake beside a flag that does)
    const keep = val(f.keep_climate);
    const install = installing(n);
    const flagged = n.state === 'parked' || n.state === 'charging' ? [
      val(f.sentry) === true && 'sentry',
      typeof keep === 'string' && keep !== 'off' && `keep_climate_${keep}`,
      val(f.user_present) === true && 'user_present',
      val(f.accessory_power) === true && 'accessory_power',
      val(f.keep_warm) === true && 'keep_warm',
      val(servicePair(f)) === true && (plusOn(f) ? 'service_mode_plus' : 'service_mode'),
      install && 'software_update',
    ] : [];
    // (Service Mode Plus in place of service mode, never both)
    // (nor an install the clock ended since the server listed it)
    const ended = !install && val(n.off_can?.update_installing) === true;
    const reasons = [...new Set([...(n.awake_reasons || []), ...flagged])].filter((r, i, all) => r && AWAKE[r] && !(r === 'service_mode' && all.includes('service_mode_plus')) && !(r === 'software_update' && ended));
    // a sold car, or one that sent nothing for a while, is described as it was when it last sent (never "now")
    const old = state.isSold(car) || n.stale;
    const awakeText = n.state === 'asleep' ? 'Asleep: the car has gone quiet.' : n.state === 'driving' ? 'Driving.' : n.state === 'unknown' ? 'Not known: no log for now.'
      : buses.vehicle && !buses.chassis ? 'Parked, partly awake: some of the car’s computers are still on.' : 'Awake.';
    const busTitle = n.state === 'asleep' ? 'Both buses are quiet: the vehicle bus and the chassis bus.'
      : n.state !== 'driving' && n.state !== 'unknown' && buses.vehicle && !buses.chassis ? 'Only the vehicle bus is awake; the chassis bus sleeps.' : null;
    // (with no log for now it is not known to be awake: the title does not say so)
    const why = panel({ title: `${n.state === 'unknown' ? 'Whether' : 'Why'} the car ${old ? 'was' : 'is'} ${n.state === 'asleep' ? 'asleep' : 'awake'}`, icon: 'info', cover: 'web.settings.car.sleep-blockers' },
      h('p', { class: 'why-state', title: busTitle }, old && n.state !== 'unknown' ? `At its last log: ${awakeText[0].toLowerCase()}${awakeText.slice(1)}` : awakeText),
      reasons.length ? h('ul', { class: 'why-list' }, reasons.map((r) => h('li', null, h('b', null, AWAKE[r][0]), h('span', null, r === 'software_update' && install ? 'The car is installing an update.' : AWAKE[r][1]))))
        : n.state === 'parked' ? h('p', { class: 'note' }, old ? 'Nothing the car reported then kept it awake.' : 'Nothing the car reports keeps it awake; it should fall asleep soon.') : null,
      h('p', { class: 'note' }, 'Read from the car’s own messages. Reading the car’s messages never keeps it awake.'));

    // status flags: each door and lid by name; a pair keeps its label and value together and wraps whole. Each value
    // is the car's newest: one the car sends no more now (asleep) is its last known
    // with its age; one never sent by this car is left out (never a bare dash)
    const flagPair = ([k, v]) => (v == null ? null : h('div', { class: 'flag' }, h('dt', null, k), h('dd', null, v)));
    // a value with its input (hover) and, once older than the newest reading, its age ("Off · 2 h ago"); null when
    // the car never sent it
    const flagOf = (pair, text) => { const v = val(pair); if (v == null) return null; const t = text(v); return t == null ? null : aged(pair, t, newest); };
    const onOff = (pair, on = 'On', off = 'Off', warn = false) => flagOf(pair, (v) => (v ? (warn ? h('span', { class: 'warn' }, on) : on) : off));
    const yes = (pair) => onOff(pair, 'Open', 'Closed', true);
    // a cold battery: the car's own flag where it sends one, else the estimate from the pack's temperature (the
    // Temperatures card's snowflake); neither: left out
    const coldCell = () => {
      const rr = val(f.reduced_range);
      if (rr != null) return flagOf(f.reduced_range, (v) => (v ? h('span', { class: 'warn' }, 'Range reduced') : 'No'));
      const bc = val(n.battery_c);
      if (typeof bc !== 'number') return null;
      const est = `Estimated from the battery temperature (${format(bc, 'temperature')}): cold below ${format(COLD.on_c, 'temperature')}, warm again above ${format(COLD.off_c, 'temperature')}. The car sends no cold-battery flag of its own.`;
      return aged(n.battery_c, coldNow().cold ? h('span', { class: 'warn', title: est }, 'Cold (estimated)') : h('span', { title: est }, 'No'), newest);
    };
    // the guess only while Sentry is on: "None" until the screen woke while it watched
    const sentryOn = val(f.sentry) === true;
    const eventCell = () => (!sentryOn ? null : val(f.sentry_event_guess) === true ? flagOf(f.sentry_event_guess, () => h('span', { class: 'warn' }, 'Likely'))
      : f.sentry_event_guess ? flagOf(f.sentry_event_guess, () => 'None') : h('span', { title: 'The centre display has not been read while Sentry was on, so no event is guessed.' }, 'None'));
    const doors = f.doors || {};
    const lid = lidName();
    const anyDoor = ['fl', 'fr', 'rl', 'rr'].some((k) => val(doors[k])) || val(f.trunk) || val(f.frunk);
    // (the panel holds every row's item: a row left out for this car still has its place here)
    // (a car with a paired Sentry USB, for an account that may use it: Controls has the locks and windows as well)
    const inControls = inMenu({ needs: 'control' }, cid);
    const controlsLink = () => h('a', { class: 'link', href: state.buildUrl('controls', { car: cid }) }, 'Controls');
    const flags = panel({ title: 'Doors and modes', icon: 'lock', id: 'doors', cover: ['summary.flag.doors_open', 'summary.flag.plugged_in', 'summary.flag.reduced_range', 'summary.flag.sentry_mode',
      'summary.flag.sentry_recording', 'summary.flag.preconditioning', 'summary.flag.dog_mode', 'summary.flag.driver_present', 'summary.flag.service_mode', 'summary.state.in_service'] },
      h('dl', { class: 'flag-grid' },
        [['Front left door', yes(doors.fl)], ['Front right door', yes(doors.fr)], ['Rear left door', yes(doors.rl)], ['Rear right door', yes(doors.rr)],
          [lid, yes(f.trunk)], ['Frunk', yes(f.frunk)],
          ['Charge port', yes(f.charge_port_open)],
          [h('span', { cover: 'summary.flag.plugged_in' }, 'Cable'), flagOf(c.plugged, (v) => (v ? h('span', { class: 'warn' }, 'Plugged in') : 'Unplugged'))],
          [h('span', { cover: 'summary.flag.reduced_range', title: 'Part of the charge is locked by a cold battery' }, 'Cold battery'), coldCell()],
        ].map(flagPair)),
      h('dl', { class: 'flag-grid flag-grid--modes' },
        [[h('span', { cover: 'summary.flag.sentry_mode' }, 'Sentry'), onOff(f.sentry, 'On', 'Off', true)],
          [h('span', { cover: 'summary.flag.sentry_recording', title: 'A guess: the centre display woke while Sentry was on and nobody was in the car. Not a confirmed event.' }, 'Sentry event (guess)'), eventCell()],
          [h('span', { cover: 'summary.flag.preconditioning' }, 'Climate'), flagOf(f.climate, (v) => CLIMATE[v] || null)],
          ['Battery preconditioning', onOff(f.battery_preconditioning, 'On', 'Off', true)],
          [h('span', { cover: 'summary.flag.dog_mode' }, 'Keep climate'), flagOf(f.keep_climate, (v) => KEEP[v] || null)],
          ['Battery kept warm', onOff(f.keep_warm)],
          [h('span', { cover: 'summary.flag.driver_present' }, 'Someone in the car'), onOff(f.user_present, 'Yes', 'No')],
          [h('span', { cover: ['summary.flag.service_mode', 'summary.state.in_service'], title: plusOn(f) ? PLUS_HELP : null }, serviceWord(f)), flagOf(servicePair(f), (v) => (v ? h('span', { class: 'warn' }, now.location?.place ? `On, at ${now.location.place.name}` : 'On') : 'Off'))],
          [h('span', { title: 'The screen\'s "Keep Accessory Power On" setting (Controls > Electrical): the outlets stay powered while parked. It is the setting, not whether the car is powered: see Power state.' }, 'Keep accessory power'), onOff(f.accessory_power, 'On', 'Off', true)],
          [h('span', { title: 'Whether the car is powered: Off, Conditioning (powered for climate, charging or Sentry, nobody driving), Accessory or Drive. Read from the body controllers\' power state on the CAN bus.' }, 'Power state'), flagOf(f.power_state, (v) => POWER_STATE[v] || null)],
          ['Centre display', onOff(f.display_on)],
          ['Parking brake', onOff(f.parking_brake)],
          [h('span', { title: 'The car\'s Tow mode: it turns on as a trailer is plugged in. Read on the CAN bus.' }, 'Tow mode'), onOff(f.tow_mode)],
          [h('span', { title: 'Whether a trailer\'s wiring is plugged in, as the car\'s lights see it. Read on the CAN bus.' }, 'Trailer'),
            flagOf(f.trailer, (v) => (v === 'fault' ? h('span', { class: 'warn' }, TRAILER[v]) : TRAILER[v] || null))],
        ].map(flagPair)),
      h('p', { class: 'note' }, anyDoor ? h('b', null, 'Something is open. ') : null, `Doors, ${lid.toLowerCase()} and frunk are read on the CAN bus; a value the car does not send now (asleep) shows its age, and one it has never sent is left out. Locks and windows are not on it: ${inControls ? 'the Sentry USB in the car reads them for Controls, and the Tesla API or TeslaFi for the panel below.' : 'they come from the Tesla API or TeslaFi, below, when the car has one.'}`));

    // what no CAN message carries: from the Tesla API or TeslaFi, each value with its input and age
    const o = n.off_can || {};
    const w = o.windows || {}, rt = o.route || {};
    const openWord = (v) => (v ? h('span', { class: 'warn' }, 'Open') : 'Closed');
    const update = install ? { ...install, value: `Installing${val(o.update_version) ? ` ${val(o.update_version)}` : ''}` } : o.update_available == null ? null : {
      ...o.update_available,
      value: o.update_available.value ? [val(o.update_version) || 'An update', ' waiting', val(o.update_download_pct) != null ? h('span', { class: 'faint' }, ` · ${pct(val(o.update_download_pct))} downloaded`) : null]
          : 'None waiting',
    };
    // one that waited and went without installing in the last 7 days, while none waits now
    const gone = !o.update_available?.value && !install ? o.update_gone : null;
    const goneText = gone ? goneWords(gone, tz, ctx.api.now()) : null;
    const routeText = rt.destination ? [h('b', null, val(rt.destination)),
      h('span', { class: 'faint' }, [val(rt.km) != null ? ` · ${format(val(rt.km), 'distance')}` : '', val(rt.minutes) != null ? ` · ${dur(val(rt.minutes) * 60000)} left` : '', val(rt.traffic_min) ? ` · ${dur(val(rt.traffic_min) * 60000)} lost to traffic` : ''].join(''))] : null;
    const offRows = [
      offRow('Locks', o.locked, (v) => (v ? 'Locked' : h('span', { class: 'warn' }, 'Unlocked')), { cover: 'summary.flag.lock' }),
      offRow('Windows', o.windows_open, (v) => (v ? h('span', { class: 'warn' }, WINDOWS.filter(([k]) => val(w[k])).map(([, l]) => l.replace(/ window$/, '')).join(', ') || 'One is open') : 'All closed'), { cover: 'summary.flag.windows_open' }),
      ...WINDOWS.map(([k, l]) => offRow(l, w[k], openWord)),
      offRow('Sunroof', o.sunroof_state, (v) => [SUNROOF[v] || v, val(o.sunroof_pct) ? h('span', { class: 'faint' }, ` · ${pct(val(o.sunroof_pct))} open`) : null]),
      offRow('Version reported', o.version, (v) => v),
      gone ? offRow('Software update', { value: true, at_ms: gone.to_ms, sources: gone.sources, stale: false }, () => [goneText[0], h('span', { class: 'faint' }, goneText[1])])
        : offRow('Software update', update, (v) => v),
      offRow('Scheduled charge start', o.scheduled_charge_start_ms, (v) => when(v, tz)),
      offRow('Scheduled departure', o.scheduled_departure_ms, (v) => when(v, tz)),
      routeText ? offRow('Route', rt.destination, () => routeText) : null,
    ].filter(Boolean);
    const offLabels = [...new Set(Object.values({ ...o, ...w, ...rt }).filter((x) => x && x.sources).map((x) => x.sources[0].label))];
    const anyOff = offLabels.length > 0;
    const offPanel = panel({ title: 'Locks, windows and software', icon: 'lock', id: 'locks', cls: ['off-panel', offLabels.length === 1 && 'off-panel--one'], side: h('span', { class: 'faint' }, anyOff ? offLabels.join(' · ') : 'Not on the CAN bus') },
      anyOff ? h('dl', { class: 'off-grid' }, offRows.map((r) => {
        const el = h('div', { class: 'off-pair' }, h('dt', null, r.label), h('dd', null, r.value, r.src));
        if (r.cv) cover(el, r.cv);
        return el;
      })) : h('p', { class: 'note', cover: ['summary.flag.lock', 'summary.flag.windows_open'] }, 'No input gives these for this car now. No CAN message carries the locks, windows, sunroof, software version, waiting update, charge schedule or route; the Tesla API or TeslaFi can (', h('a', { class: 'link', href: state.buildUrl('settings-integrations', { car: cid }) }, 'Settings: Integrations'), ').',
        inControls ? [' What the Sentry USB in the car says of its locks and windows is in ', controlsLink(), '.'] : null),
      anyOff ? h('p', { class: 'note' }, 'Read by the car’s other inputs, never guessed (a lock request is not a lock state). A value marked stale is older than its limit (an hour for locks and windows, 10 min for a route) and may have changed.', inControls ? [' The Sentry USB in the car reads the locks and windows too: ', controlsLink(), ' has the newer of the two.'] : null) : null);

    // charging now
    const chg = n.charge || {};
    const charging = n.state === 'charging';
    if (chargeSeen.of !== (charging ? n.since_ms : null)) chargeSeen = { of: charging ? n.since_ms : null, names: new Set() };
    const plugged = val(chg.plugged);
    const planned = plannedStart(n, ctx.api.now());
    const usualStart = scheduleFor === n.location?.place?.id ? scheduleHint : null;
    const chargePanel = panel({ title: 'Charging now', icon: 'bolt', id: 'charging', cover: ['nr.dash.panel.charge-status', 'summary.stat.scheduled_charging'], cls: charging ? 'is-charging' : null,
      side: chg.charge_id ? panelLink(state.buildUrl('charge', { car: cid, charge: chg.charge_id }), 'Open the charge') : panelLink(ctx.link('charges'), 'Charges') },
    h('p', { class: 'charge-word' }, h('b', null, CHARGE_STATUS[val(chg.status)] || (plugged ? 'Plugged in' : plugged === false ? 'Not plugged in' : 'Not charging')),
      val(chg.kind) ? h('span', { class: 'tag tag--warm' }, String(val(chg.kind)).toUpperCase()) : null,
      planned != null ? h('span', { class: 'faint' }, ` · starts ${when(planned, tz)} (the car's schedule)`)
        : !charging && plugged && usualStart ? h('span', { class: 'faint' }, ` · usually starts at ${usualStart} here`) : null),
    chargeGrid(charging, plugged, [
      metric('Power', val(chg.power_kw) == null ? null : withVia(chg.power_kw, quantity(val(chg.power_kw), 'power')), null, { size: 'sm', why: charging ? 'No reading' : 'Not charging', cover: ['summary.stat.charger_power', 'nr.dash.charging-power', 'overview.stat.charging_power'] }),
      metric('Volts', val(chg.volts_v), 'voltage', { size: 'sm', why: charging ? 'No reading' : 'Not charging', cover: 'overview.stat.ac_voltage', explain: val(chg.kind) === 'dc' ? "the charger's" : null }),
      metric('Amps', val(chg.amps_a), 'current', { size: 'sm', why: charging ? 'No reading' : 'Not charging', cover: 'nr.dash.charging-current', explain: val(chg.phases) ? `${val(chg.phases)} ${val(chg.phases) === 1 ? 'phase' : 'phases'}${val(chg.pilot_a) ? `, limit ${format(val(chg.pilot_a), 'current')}` : ''}${LIMIT_BY[val(chg.limit_source)] && !['pilot', 'station'].includes(val(chg.limit_source)) ? `; held by ${LIMIT_BY[val(chg.limit_source)]}` : ''}` : null }),
      metric('Added', val(chg.added_kwh) == null ? null : withVia(chg.added_kwh, quantity(val(chg.added_kwh), 'energy')), null, { size: 'sm', cover: 'summary.stat.energy_added', explain: val(chg.added_kwh) != null && charging ? 'since this charge began' : null, why: charging ? 'Not known yet' : 'No charge under way' }),
      metric('Charge limit', val(chg.limit_pct) == null ? null : withVia(chg.limit_pct, quantity(val(chg.limit_pct), 'percent')), null, { size: 'sm', cover: 'summary.stat.charge_limit', explain: val(chg.limit_pct) != null ? 'set on the car' : null, why: plugged === false ? 'Not plugged in' : 'Not sent yet' }),
      metric('Still to add', val(chg.to_full_kwh), 'energy', { size: 'sm', explain: val(chg.to_full_kwh) != null && chargeTarget(chg) != null ? `to ${pct(chargeTarget(chg))}${chg.target_pct === 100 && val(chg.limit_pct) !== 100 ? ' (battery health test)' : ''}${TO_ADD_BY[chg.to_full_kwh_basis] ? `, ${TO_ADD_BY[chg.to_full_kwh_basis]}` : ''}` : null, why: charging ? 'Not known yet' : 'No charge under way' }),
      metric('Time to full', val(chg.to_full_min) != null ? withVia(chg.to_full_min, quantity(val(chg.to_full_min) * 60000, 'duration')) : null, null, { size: 'sm', cover: ['summary.stat.remaining_time', 'nr.dash.time-to-full'], explain: val(chg.to_full_min) != null ? TO_FULL_BY[chg.to_full_basis] || null : null, why: charging ? 'Not known yet' : 'No charge under way' }),
      metric('Done at', chg.finish_ms ? when(chg.finish_ms, tz) : null, null, { size: 'sm', cover: 'summary.stat.expected_finish', explain: chg.finish_ms ? `${formatDate(chg.finish_ms, tz, { weekday: false })}, ${zoneName(chg.finish_ms, tz)} (${getAccountZone() ? 'your own time zone' : "the car's time"})` : null, why: charging ? 'Not known yet' : 'No charge under way' })], chargeSeen.names),
    charging ? null : lastChargeLine(),
    // the Wall Connector's live part only while this car is plugged in or charging (the server says the same)
    plugged || charging ? wallNowBlock(n.wall_connector) : null);

    redraw(rowLive, temps, tyrePanel, vehicle, why);
    redraw(rowMore, chargePanel, flags, offPanel);
  }

  // the figures shown since the charge under way began (chargeGrid)
  let chargeSeen = { of: null, names: new Set() };
  // while it does not charge: the newest charge of the car, one line that opens it. Read once the page is drawn, and again
  // when something started or ended, or a stored row changed (rowsRead). Its place is kept unseen until the first answer
  let lastCharge = null, lastTurn = 0, lastWaits = true;
  function lastChargeLine() {
    const c = lastCharge;
    if (!c) return lastWaits ? h('p', { class: 'note last-charge-wait', 'aria-hidden': 'true' }, 'Last charge: +00.0 kWh, 00% → 00%, ended Yesterday, 00:00') : null;
    const words = [c.energy_added_kwh != null ? `+${format(c.energy_added_kwh, 'energy')}` : null,
      c.start_soc_pct != null && c.end_soc_pct != null ? `${pct(c.start_soc_pct)} → ${pct(c.end_soc_pct)}` : null, `ended ${when(c.end_ms, tz)}`].filter(Boolean).join(', ');
    return h('p', { class: 'note last-charge' }, 'Last charge: ', h('a', { class: 'link', href: state.buildUrl('charge', { car: cid, charge: c.id }) }, words));
  }
  async function loadLastCharge() {
    const turn = ++lastTurn;
    try {
      const pg = await ctx.api.page(`cars/${encodeURIComponent(cid)}/charges`, {}, { limit: 1 });
      if (!ctx.alive() || turn !== lastTurn) return;
      lastWaits = false;
      lastCharge = historyRows(pg.items).find((c) => c.end_ms != null) || null;
      paint('live');
    } catch {
      // the line is left as it was; a place kept for the first answer is given up
      if (ctx.alive() && turn === lastTurn && lastWaits) { lastWaits = false; paint('live'); }
    }
  }

  // "usually starts at HH:MM here": the middle start time of past charges at this place, around the clock
  let scheduleHint = null, scheduleFor = null, learning = false;
  async function learnSchedule() {
    const pid = now.location?.place?.id;
    if (!pid || !val(now.charge?.plugged) || now.state === 'charging' || learning) return;
    if (scheduleHint && scheduleFor === pid) return;
    learning = true;
    try {
      const pg = await ctx.api.page(`cars/${encodeURIComponent(cid)}/charges`, { places: pid }, { limit: 20 });
      const mins = pg.items.map((c) => { const d = new Date(c.start_ms); const p = new Intl.DateTimeFormat('en-GB', { timeZone: tz, hour: '2-digit', minute: '2-digit', hourCycle: 'h23' }).format(d).split(':'); return +p[0] * 60 + +p[1]; });
      if (mins.length < 3 || !ctx.alive()) return;
      if (now.location?.place?.id !== pid) return;
      // (written as every other time on the page: in the account's language)
      scheduleHint = formatTime(Date.UTC(2026, 0, 5, 0, usualMinute(mins)), 'UTC');
      scheduleFor = pid;
      paintLive();
    } catch { /* a hint only */ } finally { learning = false; }
  }

  /* ---------- today, newest first (beside the map on large screens) */
  // a read that fails leaves the rows on screen as they are, says so where there are none yet, and is made again about a
  // minute later (moveOn); gives what the rows say has started or ended (rowsSignature), or false when they could not
  // be read
  const todayHead = () => h('div', { class: 'panel-head' }, h('h2', { class: 'panel-title' }, icon('timeline'), 'Today, newest first'), panelLink(state.buildUrl('timeline', { car: cid, period: { preset: '24h' } }), 'Timeline'));
  let todayShown = false, todayFailed = false, todayTry = -Infinity;
  async function paintToday() {
    todayTry = performance.now();
    try {
      const pg = await todayRead(ctx);
      if (!ctx.alive()) return;
      todayShown = true; todayFailed = false;
      redraw(todaySlot, todayHead(),
        h('div', { class: 'today-tl-body' }, h('div', { class: 'tl-list today-tl-list' }, pg.items.length ? pg.items.map((r) => timelineRow(r, { car: cid, tz, compact: true })) : h('p', { class: 'note today-empty' }, 'Nothing yet today.'))));
      return rowsSignature(pg.items);
    } catch {
      if (!ctx.alive()) return;
      todayFailed = true;
      if (!todayShown) redraw(todaySlot, todayHead(), h('p', { class: 'note today-empty', role: 'status' }, 'Today’s rows could not be loaded. They are asked for again in a minute.'));
      return false;
    }
  }

  /* ---------- the period: figures, charts, strip */
  const sync = `car-${cid}`;
  // p: the period to show; quiet (the period moved on by itself, a try made again): a read that failed leaves the charts
  // on screen as they are, whole, until the next try, instead of a part that says it could not be loaded. Gives whether
  // everything it shows could be read
  async function paintWindow({ p = ctx.period, quiet = false } = {}) {
    const from = p.from_ms ?? (ctx.api.now() - 86400000), to = p.to_ms;
    const qs = { from_ms: from, to_ms: to };
    const reads = windowReads(ctx, p);
    // a read that failed is said as that, never shown as "there is none"
    let chargesErr = null;
    const [stats, series, act, charges, all] = await Promise.all([
      reads[0].catch((e) => { if (quiet) throw e; return null; }), reads[1], reads[2],
      reads[3].catch((e) => { if (quiet) throw e; chargesErr = e; return { items: [] }; }),
      reads[4].catch(() => null), // (without it each charge's curve is read by itself)
    ]);
    if (!ctx.alive()) return;
    const inPeriod = chargesIn(charges.items, from, to);
    let curveErr = null;
    const curves = await Promise.all(curveReads(ctx, inPeriod, all).map((c) => c.catch((e) => { if (quiet) throw e; curveErr = e; return null; })));
    if (!ctx.alive()) return;
    const draw = { plots: {}, legends: [] }; // (this drawing's charts and chips: the ones on screen keep theirs until the swap)
    if (p !== ctx.period) ctx.movePeriod(p); // (its data is in: the top bar's days and the charts change together)
    // the range in the viewer's choice, sample by sample: ideal where the car gives it, else rated, so a period that
    // mixes the two (a Model 3/Y's CAN gives no ideal range; an API input may) has no gaps
    const rs = rangeSeries(series?.values);
    const wantIdeal = getUnits().range === 'ideal';
    const row = stats?.items?.[0] || {};
    // a period with no data is not a period the car stood still: say which it was
    const rec = row.completeness?.recorded_pct;
    const noStats = !stats || !stats.items?.length;
    const noData = !noStats && rec === 0;
    const blank = noStats ? 'Could not be loaded' : noData ? 'No data for this period' : null;
    const partNote = !blank && rec != null && rec < 100 ? ` · ${formatNumber(rec >= 99.5 ? Math.floor(rec * 10) / 10 : rec, { maximumFractionDigits: rec < 10 || rec >= 99.5 ? 1 : 0 })}% of the period recorded` : '';
    const fig = (v) => (blank ? null : v);
    // (only a charge the car's own logs saw, with its energy not worked out, was measured by the counters)
    const counted = inPeriod.filter((c) => hasKind(c, 'smo') && !c.energy_note).length;
    const addedFrom = !inPeriod.length ? '' : counted === inPeriod.length ? ', from the pack’s counters' : counted ? ', only some of them measured by the pack’s counters' : ', not measured by the pack’s counters';

    const periodBtn = h('button', { class: 'btn btn--sm', type: 'button', onclick: (e) => openPeriodPicker(e.currentTarget), cover: 'overview.control.time_range', title: 'Choose the period (shared by every page)' }, icon('calendar', 'ico--sm'), p.preset === 'custom' ? 'Custom period' : p.label, icon('chev-d', 'ico--sm'));
    const summary = h('div', { class: 'window-figures' },
      metric('Distance driven', fig(row.distance_logged_km), 'distance', { cover: 'overview.stat.distance_logged', why: blank, explain: blank ? (noStats ? 'The period figures did not load; the charts below may still show data.' : 'Nothing was logged in this period, so it is not known whether the car moved.') : `${row.drives ?? 0} ${row.drives === 1 ? 'drive' : 'drives'} logged in the period${partNote}` }),
      metric('Net consumption', fig(row.net_wh_per_km), 'efficiency', { cover: 'overview.stat.consumption_net', explain: blank ? null : `Energy the pack gave while driving, regen taken off, per distance.${partNote}`, why: blank || 'No drive in the period' }),
      metric('Gross consumption', fig(row.gross_wh_per_km), 'efficiency', { cover: 'overview.stat.consumption_gross', explain: blank ? null : `Everything used, parked time included, from the pack’s own counters, per distance.${partNote}`, why: blank || 'No drive in the period' }),
      metric('Energy added', fig(row.energy_added_kwh), 'energy', { why: blank, explain: blank ? null : `${row.charges ?? 0} ${row.charges === 1 ? 'charge' : 'charges'}${addedFrom}${partNote}` }));

    const battEl = h('div', { class: 'chart chart--batt' });
    const packEl = h('div', { class: 'chart chart--pack' });
    const battLegend = h('div', { class: 'legend', role: 'group', 'aria-label': 'Battery chart series' });
    const chgEl = h('div', { class: 'chart chart--chg' });
    const supEl = h('div', { class: 'chart chart--sup' });
    const chgLegend = h('div', { class: 'legend', role: 'group', 'aria-label': 'Charging chart series' });
    const curveNote = h('p', { class: 'note' });

    // drawn off screen and swapped in whole, charts included: a live update never empties the period first
    await offstage(windowSlot, async (slot) => {
    replace(slot,
      h('div', { class: 'window-head', cover: ['overview.control.refresh'] },
        h('h2', { class: 'section-title' }, 'The period'), periodBtn,
        h('span', { class: 'faint' }, ctx.periodNow() ? 'Moves on by itself while this page is open, and updates when a drive, charge or parked spell starts or ends.' : 'Updates by itself when a drive, charge or parked spell starts or ends.')),
      panel({ title: 'Summary', icon: 'stats' }, summary),
      panel({ title: 'Battery', icon: 'battery', cover: ['overview.chart.charge_level', 'overview.control.shared_crosshair', 'overview.chart.legend_toggle'],
        side: h('span', { class: 'row' }, srcMark(series, { short: true }), csvButton({ onClick: () => downloadCsv(csvFilename(car.name, 'battery', p.preset), series.t_ms.map((t, i) => ({ t, soc: series.values.soc_pct?.[i], range: rs.km[i], rangeFrom: rangeFromWord(rs.from[i]), volts: series.values.pack_v?.[i], voltsLo: bucketEnd(series, 'pack_v', 'min', i), voltsHi: bucketEnd(series, 'pack_v', 'max', i), amps: series.values.pack_a?.[i], ampsLo: bucketEnd(series, 'pack_a', 'min', i), ampsHi: bucketEnd(series, 'pack_a', 'max', i), state: series.state?.[i] })), [timeColumn('Time', 't', tz), column('Battery', 'soc', 'percent'), column(rs.label, 'range', 'range'), ...(wantIdeal ? [column('Range from', 'rangeFrom')] : []), column('Battery voltage (mean)', 'volts', 'voltage'), column('Battery voltage lowest', 'voltsLo', 'voltage'), column('Battery voltage highest', 'voltsHi', 'voltage'), column('Battery current into the pack (mean)', 'amps', 'current'), column('Battery current lowest', 'ampsLo', 'current'), column('Battery current highest', 'ampsHi', 'current'), column('State', 'state')]) }),
          h('a', { class: 'panel-link', href: ctx.link('battery'), cover: 'overview.link.charge_level' }, 'Battery', icon('chev-r', 'ico--sm'))) },
      battLegend, battEl, packEl, h('p', { class: 'note' }, 'Shaded blue: asleep (the battery holds). Grey: unknown, no log; the lines break there. ', hasPack(series)
        ? 'Battery voltage and current are the pack’s own, from the car’s logs (its battery management system): the current is positive into the pack (charging, regenerating) and negative out of it (driving), and none is sent while the car sleeps. Each line is the mean of its stretch of time; the band behind it reaches from that stretch’s lowest to its highest, and the chips give the period’s lowest and highest.'
        : 'Battery voltage and current: none in this period. They come only from the car’s own logs (its battery management system), which the Tesla API and imported history do not have.', series.sources?.length > 1 ? ` Points: ${series.source_label}. Where SMO has data its seconds are used; the Tesla API only fills what SMO lacks.` : '')),
      panel({ title: 'Charging', icon: 'bolt', cover: ['overview.chart.charging_details.power', 'overview.chart.charging_details.energy', 'overview.chart.charging_details.ac_current', 'overview.chart.charging_details.ac_voltage', 'overview.chart.charging_details.battery_heater'],
        side: h('span', { class: 'row' }, csvButton({ onClick: () => downloadCsv(csvFilename(car.name, 'charging', p.preset), chgRows.filter((r) => r.power != null), [timeColumn('Time', 't', tz), column('Charge', 'charge'), column('Kind', 'kind'), column('Power', 'power', 'power'), column('Battery heating', 'heater', 'power'), column('Energy added', 'energy', 'energy'), column('Volts', 'volts', 'voltage'), column('Amps', 'amps', 'current')]) }),
          h('a', { class: 'panel-link', href: ctx.link('charges'), cover: 'overview.link.charging_stats' }, 'Charges', icon('chev-r', 'ico--sm'))) },
      chgLegend, chgEl, supEl, curveNote),
      panel({ title: 'What the car did', icon: 'timeline', cover: 'overview.chart.states',
        side: h('span', { class: 'row' }, csvButton({ onClick: (ev) => activityCsv(ev.currentTarget, car.id, { from_ms: from, to_ms: to }, (items) => downloadCsv(csvFilename(car.name, 'activity', p.preset), items.map((a) => ({ ...a, state: ACTIVITY[a.kind] || a.kind, minutes: a.end_ms != null ? Math.round((a.end_ms - a.start_ms) / 60000) : null })), [timeColumn('Start', 'start_ms', tz), timeColumn('End', 'end_ms', tz), column('State', 'state'), column('Minutes', 'minutes'), { label: 'Data from', value: (a) => srcText(a) }])) }),
          h('a', { class: 'panel-link', href: ctx.link('timeline'), cover: 'overview.link.states' }, 'Timeline', icon('chev-r', 'ico--sm'))) },
      activityStrip(act.items || [], from, to, { tz, now: ctx.api.now(), size: 'lg' })));

    await loadUPlot();
    if (!ctx.alive()) return;
    batteryChart(draw, battEl, packEl, battLegend, series, rs, from, to);
    chargingChart(draw, chgEl, supEl, chgLegend, curveNote, inPeriod, curves, from, to, chargesErr || curveErr, !!chargesErr);
    });
    // (a line shown or hidden on the old charts while these were built)
    for (const l of draw.legends) l.sync();
    return !!stats && !chargesErr;
  }

  // a legend whose entries show and hide their series, with the value at the cursor: textsAt(i) gives the
  // values at point i, and each value sits in a box as wide as the widest of them, so the chips keep their size (sized
  // from a few of an entry's `values`, written as its `kind`: shapeValues)
  // (a line hidden stays hidden when the charts are drawn again: lineOff, by the entry's key)
  // (and when the page is opened again on this device)
  const lineOff = new Set(keptLines(cid));
  const lineOn = (key) => !lineOff.has(key);
  function legendChips(host, entries, plots, textsAt) {
    const chips = entries.map((e) => {
      const b = h('button', { class: 'legend-chip', type: 'button', 'aria-pressed': String(lineOn(e.key)), dataset: { series: e.key }, title: 'Show or hide this line' },
        h('i', { class: 'legend-swatch', vars: { '--c': `var(${e.color})` } }), h('span', null, e.label),
        steady(h('b', { class: 'legend-val' }, e.idle || ''), [e.idle, '—', ...shapeValues(e.values, e.kind).map((v) => format(v, e.kind))]));
      b.addEventListener('click', () => {
        const on = b.getAttribute('aria-pressed') !== 'true';
        b.setAttribute('aria-pressed', String(on));
        if (on) lineOff.delete(e.key); else lineOff.add(e.key);
        keepLines(cid, lineOff);
        const u = plots[e.plot]?.u;
        if (u) u.setSeries(e.index, { show: on });
      });
      return b;
    });
    replace(host, chips);
    return {
      sync() { chips.forEach((c, k) => { const on = lineOn(entries[k].key); if ((c.getAttribute('aria-pressed') === 'true') === on) return; c.setAttribute('aria-pressed', String(on)); plots[entries[k].plot]?.u?.setSeries(entries[k].index, { show: on }); }); },
      show(i) { const texts = i == null ? null : textsAt(i); chips.forEach((c, k) => { c.querySelector('.legend-val').textContent = i == null ? (entries[k].idle || '') : (texts[k] ?? '—'); }); },
    };
  }

  // a value axis whose numbers carry their unit (100 %, 150 km, 7 kW)
  const unitAxis = (scale, unit, { size = 60, digits = 0, side = 3 } = {}) => ({
    ...valueAxis({ size, digits }), scale, side,
    values: (u, v, axis, space, incr) => {
      const d = stepDigits(incr, digits);
      return v.map((n) => (n == null ? '' : `${formatNumber(n, { maximumFractionDigits: d })}${unit === '%' ? '%' : `\u00a0${unit}`}`));
    },
    ...(side === 1 ? { grid: { show: false } } : {}),
  });
  const span = (a, kind) => { const f = a.filter((v) => v != null); return f.length ? `${format(Math.min(...f), kind)} – ${format(Math.max(...f), kind)}` : 'no data'; };

  // asleep and unknown buckets drawn behind the lines
  const stateBands = (states, xs) => (u) => {
    if (!states) return;
    const c = u.ctx, { top, height } = u.bbox;
    const asleep = cssVar('--st-asleep'), unknown = cssVar('--st-unknown');
    c.save();
    for (let i = 0; i < xs.length; i++) {
      const s = states[i];
      if (s !== 'asleep' && s !== 'unknown') continue;
      const x0 = u.valToPos(xs[i], 'x', true), x1 = u.valToPos(xs[i + 1] ?? xs[i] + (xs[i] - (xs[i - 1] ?? xs[i] - 60)), 'x', true);
      c.fillStyle = hexA(s === 'asleep' ? asleep : unknown, s === 'asleep' ? 0.13 : 0.22);
      c.fillRect(x0, top, Math.max(1, x1 - x0), height);
    }
    c.restore();
  };

  let chgRows = [];
  // the pack's voltage or current anywhere in the series (only the car's own logs have them)
  const hasPack = (series) => ['pack_v', 'pack_a'].some((f) => (series.values?.[f] || []).some((v) => v != null));
  // a bucket's lowest or highest of field `f` (`end` is 'min' or 'max'); a bucket of 1 s or less (any period of
  // 720 s or less) has no `.min` or `.max`, and its one value is its lowest and highest, so its mean stands in
  const bucketEnd = (series, f, end, i) => series.values[`${f}.${end}`]?.[i] ?? series.values[f]?.[i] ?? null;
  // the battery's level and range above, the pack's own voltage and current under them on the same time axis
  function batteryChart({ plots, legends }, el, packEl, legendHost, series, rs, from, to) {
    const xs = series.t_ms.map((t) => t / 1000);
    // asleep is not unknown: the battery holds while the car sleeps, so its line goes on through asleep
    // buckets; it breaks only where nothing is known
    const carry = (a) => { let last = null; return (a || []).map((v, i) => { if (v != null) { last = v; return v; } return series.state?.[i] === 'asleep' ? last : (last = null); }); };
    const soc = carry(series.values.soc_pct), rangeKm = carry(rs.km);
    const range = rangeKm.map((v) => (v == null ? null : convert(v, 'range')));
    // the pack's voltage and current (the BMS on the CAN bus: only the car's logs have them), the current positive into
    // the pack (charging, regenerating) and negative out of it (driving), as the Now's; never carried through sleep,
    // when the car sends none
    const plain = (a) => xs.map((_, i) => a?.[i] ?? null);
    const volts = plain(series.values.pack_v), amps = plain(series.values.pack_a);
    // the line is each bucket's mean; a bucket's lowest and highest (`.min`, `.max`, sent for any bucket over 1 s) are
    // what the chips, the scales and the shaded band behind each line use: the current swings by hundreds of amps
    // within a bucket (a pull away, regen, a short charge), which the mean hides
    const lo = (f) => xs.map((_, i) => bucketEnd(series, f, 'min', i));
    const hi = (f) => xs.map((_, i) => bucketEnd(series, f, 'max', i));
    const vLo = lo('pack_v'), vHi = hi('pack_v'), aLo = lo('pack_a'), aHi = hi('pack_a');
    const mm = (a) => { const f = a.filter((v) => v != null); return f.length ? [Math.min(...f), Math.max(...f)] : [null, null]; };
    const [s0, s1] = mm(soc), [r0, r1] = mm(range);
    const [v0] = mm(vLo), [, v1] = mm(vHi), [a0] = mm(aLo), [, a1] = mm(aHi);
    const spanLH = (x0, x1, kind) => (x0 == null ? 'no data' : `${format(x0, kind)} – ${format(x1, kind)}`);
    // a car with no logs of its own (the Tesla API only) or a period of imported history alone has neither: no plot
    const pack = hasPack(series);
    packEl.hidden = !pack;
    const entries = [
      { key: 'soc', label: 'Battery', color: '--c-soc', plot: 'batt', index: 1, values: soc, kind: 'percent', idle: s0 != null ? `${pct(s0)} – ${pct(s1)}` : 'no data' },
      { key: 'range', label: rs.label, color: '--live', plot: 'batt', index: 2, values: rangeKm, kind: 'range', idle: r0 != null ? `${formatNumber(r0, { maximumFractionDigits: 0 })} – ${formatNumber(r1, { maximumFractionDigits: 0 })} ${unitLabel('range')}` : 'no data' },
      ...(pack ? [
        { key: 'pack_v', label: 'Battery voltage', color: '--c-power', plot: 'pack', index: 1, values: volts, kind: 'voltage', idle: spanLH(v0, v1, 'voltage') },
        { key: 'pack_a', label: 'Battery current', color: '--c-charge', plot: 'pack', index: 2, values: amps, kind: 'current', idle: spanLH(a0, a1, 'current') },
      ] : []),
    ];
    const leg = legendChips(legendHost, entries, plots, (i) => [pct(soc[i]), format(rangeKm[i], 'range'), ...(pack ? [format(volts[i], 'voltage'), format(amps[i], 'current')] : [])]);
    legends.push(leg);
    const base = (width, height, showX) => {
      const c = colors();
      return {
        width, height, padding: [rpx(10), rpx(4), showX ? 0 : rpx(4), 0], legend: { show: false },
        cursor: { sync: { key: sync, setSeries: false }, drag: { x: false, y: false }, points: { size: rpx(8), width: rpx(2), stroke: c.cursor } },
        hooks: {
          drawClear: [stateBands(series.state, xs)],
          setCursor: [(u) => { const i = u.cursor.idx; leg.show(i == null || u.cursor.left < 0 ? null : i); }],
        },
      };
    };
    plots.batt = mountPlot(el, (width, height) => ({
      ...base(width, height, !pack),
      scales: { x: { time: true, min: from / 1000, max: to / 1000 }, pct: { range: [0, 100] }, dist: { auto: true, range: (u, a, b) => [0, Math.max(10, (b || 0) * 1.1)] } },
      axes: [timeAxis(tz, { show: !pack, spanMs: to - from }), unitAxis('pct', '%', { size: 52 }), { ...unitAxis('dist', unitLabel('range'), { size: 66, side: 1 }), ...(range.some((v) => v != null) ? null : { values: (u, v) => v.map(() => '') }) }], // (no range in the period: no scale of it, only its room)
      series: [{},
        { label: 'Battery', show: lineOn('soc'), scale: 'pct', stroke: cssVar('--c-soc'), width: rpx(2), fill: areaFill(cssVar('--c-soc'), 0.2, 0.01), points: { show: false } },
        { label: 'Range', show: lineOn('range'), scale: 'dist', stroke: colors().live, width: rpx(1.5), points: { show: false } }],
    }), [xs, soc, range], ctx, null, 'Battery level and range over the period');
    if (!pack) return;
    // each bucket's lowest to highest, shaded behind its line (hidden with it), centred on the line's point
    const bucketBand = (bLo, bHi, scale, color, idx) => (u) => {
      if (!u.series[idx]?.show) return;
      const c = u.ctx, { left, top, width, height } = u.bbox;
      c.save();
      c.beginPath(); c.rect(left, top, width, height); c.clip();
      c.fillStyle = hexA(cssVar(color), 0.2);
      for (let i = 0; i < xs.length; i++) {
        if (bLo[i] == null || bHi[i] == null) continue;
        const half = ((xs[i + 1] ?? xs[i] + (xs[i] - (xs[i - 1] ?? xs[i] - 60))) - xs[i]) / 2;
        const x0 = u.valToPos(xs[i] - half, 'x', true), x1 = u.valToPos(xs[i] + half, 'x', true);
        const y0 = u.valToPos(bHi[i], scale, true), y1 = u.valToPos(bLo[i], scale, true);
        c.fillRect(x0, y0, Math.max(1, x1 - x0), Math.max(1, y1 - y0));
      }
      c.restore();
    };
    // volts: the period's lowest to highest with some room, on whole 5 V; amps: the same, always from out of the pack
    // to into it with 0 inside (both from the buckets' lowest and highest, so the band is never cut off)
    const roomy = (a, b) => { if (a == null) return [300, 400]; const pad = Math.max(2, (b - a) * 0.12); return [Math.floor((a - pad) / 5) * 5, Math.ceil((b + pad) / 5) * 5]; };
    plots.pack = mountPlot(packEl, (width, height) => ({
      ...base(width, height, true),
      hooks: { ...base(width, height, true).hooks, drawAxes: [bucketBand(vLo, vHi, 'v', '--c-power', 1), bucketBand(aLo, aHi, 'a', '--c-charge', 2)] },
      scales: { x: { time: true, min: from / 1000, max: to / 1000 }, v: { range: () => roomy(v0, v1) }, a: { range: () => [Math.min(-5, (a0 ?? 0) * 1.12), Math.max(5, (a1 ?? 0) * 1.12)] } },
      axes: [timeAxis(tz, { spanMs: to - from }), unitAxis('v', unitLabel('voltage'), { size: 52 }), unitAxis('a', unitLabel('current'), { size: 66, side: 1 })],
      series: [{},
        { label: 'Battery voltage', show: lineOn('pack_v'), scale: 'v', stroke: cssVar('--c-power'), width: rpx(1.5), points: { show: false } },
        { label: 'Battery current', show: lineOn('pack_a'), scale: 'a', stroke: cssVar('--c-charge'), width: rpx(1.5), points: { show: false } }],
    }), [xs, volts, amps], ctx, null, 'Battery voltage and current over the period, the current positive into the pack');
  }

  function chargingChart({ plots, legends }, el, supEl, legendHost, noteEl, charges, curves, from, to, failed = null, noCharges = false) {
    // the curves of the charges in the period, on one time axis, broken between sessions
    const sorted = [...charges].sort((a, b) => a.start_ms - b.start_ms).slice(-10);
    const T = [], P = [], E = [], V = [], A = [], HT = [];
    let addedInWin = 0;
    chgRows = [];
    curves.forEach((cv, k) => {
      if (!cv || !cv.t_ms?.length) return;
      const dc = cv.kind === 'dc';
      // the curve's power added up gives the shape; it is scaled to end at the charge's own figure
      // (energy_added_kwh, from the pack's counters), so chart, legend, CSV and Summary agree
      let raw = 0;
      cv.t_ms.forEach((t, i) => { if (i) raw += ((cv.values.power_kw[i - 1] || 0) * (t - cv.t_ms[i - 1])) / 3600000; });
      const own = sorted[k].energy_added_kwh;
      const k2 = own != null && raw > 0 ? own / raw : 1;
      let kwh = 0, before = 0, inWin = null;
      cv.t_ms.forEach((t, i) => {
        if (i) kwh += (((cv.values.power_kw[i - 1] || 0) * (t - cv.t_ms[i - 1])) / 3600000) * k2;
        if (t < from) before = kwh;
        if (t >= from && t <= to) inWin = kwh;
        if (t < from || t > to) return;
        T.push(t / 1000); P.push(cv.values.power_kw[i]); E.push(kwh); HT.push(cv.values.heater_kw?.[i] ?? null);
        // (the supply's own; where it is not known, a gap: never the battery's in its place)
        V.push(cv.values[dc ? 'dc_volts_v' : 'ac_volts_v']?.[i] ?? null); A.push(cv.values[dc ? 'dc_amps_a' : 'ac_amps_a']?.[i] ?? null);
        chgRows.push({ t, charge: sorted[k].id, kind: dc ? 'DC' : 'AC', power: P[P.length - 1], heater: HT[HT.length - 1], energy: kwh, volts: V[V.length - 1], amps: A[A.length - 1] });
      });
      if (inWin != null) addedInWin += inWin - before;
      const last = T[T.length - 1];
      if (last != null) { T.push(last + 1); P.push(null); E.push(null); HT.push(null); V.push(null); A.push(null); }
    });
    for (const x of [el, supEl, legendHost]) x.hidden = !T.length;
    noteEl.textContent = !T.length && failed ? `The ${noCharges ? 'charges' : 'charging curves'} of this period could not be loaded: ${failed.message}`
      : !T.length ? 'No charging in this period. Choose a longer period in the period picker to see past charges here.' : `${sorted.length} ${sorted.length === 1 ? 'charge' : 'charges'} in the period${charges.length > 10 ? ' (the 10 newest)' : ''}. Volts and amps are the supply’s: the line’s for an AC charge, the charger’s for DC. Battery heating is the heater’s power.`;
    if (!T.length) return;
    const maxOf = (a) => Math.max(0, ...a.filter((v) => v != null));
    const entries = [
      { key: 'power', label: 'Charging power', color: '--c-charge', plot: 'chg', index: 1, values: P, kind: 'power', idle: T.length ? `peak ${format(maxOf(P), 'power')}` : '' },
      { key: 'heater', label: 'Battery heating', color: '--danger', plot: 'chg', index: 2, values: HT, kind: 'power', idle: T.length ? `peak ${format(maxOf(HT), 'power')}` : '' },
      { key: 'energy', label: 'Energy added', color: '--c-soc', plot: 'chg', index: 3, values: E, kind: 'energy', idle: `${format(addedInWin, 'energy')}${sorted.length > 1 ? ' in all' : ''}` },
      { key: 'volts', label: 'Volts', color: '--c-power', plot: 'sup', index: 1, values: V, kind: 'voltage', idle: span(V, 'voltage') },
      { key: 'amps', label: 'Amps', color: '--live', plot: 'sup', index: 2, values: A, kind: 'current', idle: span(A, 'current') },
    ];
    const leg = legendChips(legendHost, entries, plots, (i) => [format(P[i], 'power'), format(HT[i], 'power'), format(E[i], 'energy'), format(V[i], 'voltage'), format(A[i], 'current')]);
    legends.push(leg);
    const css = cssVar;
    const xs = T.length ? T : [from / 1000, to / 1000];
    const empty = (n) => (T.length ? n : [null, null]);
    const cursor = (u) => { const i = u.cursor.idx; leg.show(i == null || u.cursor.left < 0 ? null : i); };
    const base = (width, height, showX) => {
      const c = colors();
      return {
        width, height, padding: [rpx(10), rpx(4), showX ? 0 : rpx(4), 0], legend: { show: false },
        cursor: { sync: { key: sync, setSeries: false }, drag: { x: false, y: false }, points: { size: rpx(7), width: rpx(2), stroke: c.cursor } },
        hooks: { setCursor: [cursor] },
      };
    };
    plots.chg = mountPlot(el, (width, height) => ({
      ...base(width, height, false),
      scales: { x: { time: true, min: from / 1000, max: to / 1000 }, kw: { range: (u, a, b) => [0, Math.max(5, (b || 0) * 1.12)] }, kwh: { range: (u, a, b) => [0, Math.max(1, (b || 0) * 1.12)] } },
      axes: [timeAxis(tz, { show: false, spanMs: to - from }), unitAxis('kw', unitLabel('power'), { size: 58 }), unitAxis('kwh', unitLabel('energy'), { size: 70, digits: 1, side: 1 })],
      series: [{},
        { label: 'Power', show: lineOn('power'), scale: 'kw', stroke: css('--c-charge'), width: rpx(2), fill: areaFill(css('--c-charge'), 0.22, 0.01), points: { show: false } },
        { label: 'Heating', show: lineOn('heater'), scale: 'kw', stroke: css('--danger'), width: rpx(1.5), points: { show: false } },
        { label: 'Energy', show: lineOn('energy'), scale: 'kwh', stroke: css('--c-soc'), width: rpx(1.5), dash: [rpx(4), rpx(3)], points: { show: false } }],
    }), [xs, empty(P), empty(HT), empty(E)], ctx, null, 'Charging power, heating power and energy added during the charge');
    plots.sup = mountPlot(supEl, (width, height) => ({
      ...base(width, height, true),
      scales: { x: { time: true, min: from / 1000, max: to / 1000 }, v: { auto: true }, a: { range: (u, a, b) => [0, Math.max(5, (b || 0) * 1.15)] } },
      axes: [timeAxis(tz, { spanMs: to - from }), unitAxis('v', unitLabel('voltage'), { size: 58 }), unitAxis('a', unitLabel('current'), { size: 70, side: 1 })],
      series: [{},
        { label: 'Volts', show: lineOn('volts'), scale: 'v', stroke: css('--c-power'), width: rpx(1.5), points: { show: false } },
        { label: 'Amps', show: lineOn('amps'), scale: 'a', stroke: css('--live'), width: rpx(1.5), points: { show: false } }],
    }), [xs, empty(V), empty(A)], ctx, null, 'Supply volts and amps during the charge');
  }

  /* ---------- first draw, then live */
  // each part is drawn by itself: one that fails is named in the browser's console and leaves the others as they come
  const PAINT = { head: () => paintHead(), inputs: () => paintInputs(), banner: () => paintBanner(), healthTest: () => paintHealthTest(),
    gauge: () => paintGauge(), place: () => paintPlace(), live: () => paintLive(), marker: () => placeMarker(), cold: () => learnCold() };
  const paint = (p) => {
    try { PAINT[p](); return true; } catch (e) { console.error(`The Overview could not draw its part "${p}":`, e); return false; }
  };
  const windowP = paintWindow().catch((e) => {
    if (!ctx.alive()) return false;
    replace(windowSlot, panel({ title: 'The period', icon: 'stats' }, h('p', { class: 'note' }, `The charts could not be loaded: ${e.message}`)));
    return false;
  });
  try {
    [now, settings] = await Promise.all([nowP, settingsP]);
  } catch (e) { heard = []; takeLive = () => {}; ctx.fail(e); return; } // (nothing more is kept for a page that failed)
  if (!ctx.alive()) return;
  now = catchUp(copy(now)); // (a copy: the answer read is shared and kept)
  for (const p of ['head', 'inputs', 'banner', 'healthTest', 'gauge', 'place', 'live']) paint(p);
  ctx.setTitle('Overview');
  const todayP = paintToday();
  // what had started and ended by today's rows, when they were read last (null: not known) and when the period was last
  // drawn whole; and how many tries of drawing the period failed since
  const [windowOk, firstNews] = await Promise.all([windowP, todayP]);
  let news = firstNews || null, newsDrawn = windowOk ? news : null, windowFails = windowOk ? 0 : 1;
  if (!ctx.alive()) return;
  ctx.ready();
  // the map (MapLibre's setup is the largest piece of work on this page) is made after ready, once it is in view,
  // in its box of a fixed size with its overlays already there: nothing on the page moves when it comes
  mountMap();
  learnSchedule();
  learnCold();
  loadLastCharge();

  // live values: merge `now` deltas and draw them at once, then at most once a second (new data shows as it comes;
  // a burst of values, as in a rebuild, is drawn once a second). While the car's live stream is over the Now (its
  // values come as the car's frames change them, up to four times a second), between those whole draws the panels
  // whose values changed are drawn at most every LIVE_FAST_MS: only those (panelsFor), each patched where it differs
  // (redraw), so the page follows the car without drawing everything four times a second.
  const LIVE_DRAW_MS = 1000;
  // the newest `at_ms` of a value read from the car ({ value, at_ms, sources } with an SMO source) in a Now (not
  // `charge.plugged`: its fallback is stamped with the Now's own time, which API data moves)
  const newestSmoAt = (v) => {
    let best = 0;
    const walk = (x, parent) => {
      if (!x || typeof x !== 'object') return;
      if (Array.isArray(x)) { x.forEach((y) => walk(y, parent)); return; }
      if ('at_ms' in x && 'value' in x && Array.isArray(x.sources)) {
        if (x.sources.some((s) => s?.kind === 'smo')) best = Math.max(best, x.at_ms || 0);
        return;
      }
      for (const [k, y] of Object.entries(x)) if (k !== 'inputs' && k !== 'buses' && !(parent === 'charge' && k === 'plugged')) walk(y, k);
    };
    walk(v);
    return best;
  };
  const ORDER = ['head', 'inputs', 'banner', 'healthTest', 'gauge', 'place', 'live', 'marker', 'cold'];
  let pend = 0, pendAt = 0;
  let drawn = 0;       // the last whole draw
  let drawnSome = 0;   // the last draw, whole or of some panels
  let changed = new Set(), whole = false;   // the Now's fields changed since the last draw (whole: draw it all)
  const liveShown = () => isLive(now?.live, ctx.api.now());
  // `apply` changes the Now held (`keys`: the fields it changed; none: any), then it is drawn as a `now` event is
  const takeNow = (apply, keys) => {
    const plugKey = () => `${val(now.charge?.plugged)}|${now.location?.place?.id ?? ''}|${now.state}`;
    const before = plugKey();
    apply();
    // plugged in, unplugged or moved: learn the usual start time for the place it is at now
    if (plugKey() !== before && !(scheduleHint && scheduleFor === now.location?.place?.id)) learnSchedule();
    if (keys) keys.forEach((k) => changed.add(k)); else whole = true;
    // (between the whole draws only for values that changed: a change of their times alone waits for the next one)
    const fast = !whole && changed.size > 0 && liveShown();
    const at = fast ? Math.min(drawn + LIVE_DRAW_MS, drawnSome + LIVE_FAST_MS) : drawn + LIVE_DRAW_MS;
    // (a draw already due by then stands; one due later, for times alone, is brought forward)
    if (pend && pendAt <= at) return;
    clearTimeout(pend);
    pendAt = at;
    // (while the page scrolls the panels wait for it to rest: drawn all at once they took tens of ms of a frame)
    // (once drawn, <html> notes it: data-live-drawn, and data-live-smo-at the newest time of a value read from the
    // car in the Now it drew; a drawing that threw notes nothing)
    pend = setTimeout(() => afterScroll(() => {
      pend = 0;
      if (!ctx.alive()) return;
      const t = performance.now();
      const all = whole || !liveShown() || t >= drawn + LIVE_DRAW_MS;
      const some = all ? null : panelsFor(changed);
      changed = new Set(); whole = false;
      if (all) drawn = t;
      drawnSome = t;
      // (a part that could not be drawn: all of them are drawn again with the next change)
      let ok = true;
      for (const p of ORDER) if (all || some.has(p)) ok = paint(p) && ok;
      if (!ok) { whole = true; return; }
      const d = document.documentElement.dataset; d.liveSmoAt = String(newestSmoAt(now)); d.liveDrawn = String(Math.round(t));
    }), Math.max(0, at - performance.now()));
  };
  takeLive = (d) => {
    // (the fields whose values changed, not only their times: each live Now restamps every value the stream carries)
    const keys = changedKeys(now, d);
    takeNow(() => mergeNow(now, d), keys);
  };
  // what came while the page was loading: drawn when it changed anything, and once more should the read asked for as
  // the page opened come only now
  onFresh = () => {
    const next = catchUp(copy(now));
    if (freshDone) { heard = []; freshNow = null; }
    if (JSON.stringify(next) !== JSON.stringify(now)) takeNow(() => { now = next; });
  };
  onFresh();
  // a stream sends, as it opens, each car's newest Now (whole) the server holds, then a `nows` event; after that a
  // car's Now only with its next change. What changed while the stream was down (a server restart, a lost
  // connection) comes so: /now is read once the stream has opened only when the car's `now` was not in what it sent
  // as it opened (the server had none of it yet, just after its start), and shown unless a `now` of the car came
  // meanwhile (that one is newer). It is merged in as the stream's whole Now is (a copy: the answer read is shared
  // and kept). Never read while the stream is open. While it is down, read every LIVE_FRESH_MS only while the Now
  // has a live part (livePollMs: the car's live stream, shown or not, whose values and state move by the second),
  // else never. Read all the same while the car is plugged in or charging: the Wall Connector's live block is in /now
  // only, never on the stream.
  follow(ctx.api, {
    type: 'now', match: (d) => d?.car === cid && !!d.now, load: () => ctx.api.get(`cars/${encodeURIComponent(cid)}/now`, null, { fresh: true }), initial: now, pollMs: () => livePollMs(now?.live), settle: 'nows',
    settleRead: () => now.state === 'charging' || !!val(now.charge?.plugged),
    onValue: (v, how) => { if (how === 'load' && v && ctx.alive()) takeNow(() => mergeNow(now, v)); },
  });
  // the Wall Connector's block is in /now only, so nothing on the stream ever changes it: it is read by itself while the
  // car is plugged in or charging and the page is in view (wallReadMs), at once when that begins or the page is looked
  // at again, and only that block is taken from the answer (the stream's values are the newer ones). One whose reading
  // is too old (the server or the connector stopped answering), or of a car unplugged since, goes: never shown as now.
  let wallRead = performance.now(), wallBusy = false, wallOn, wallTurned = -Infinity, wallDue = false;
  const takeWall = (wc) => { if (JSON.stringify(wc ?? null) !== JSON.stringify(now.wall_connector ?? null)) takeNow(() => { now.wall_connector = wc ?? null; }, ['wall_connector']); };
  ctx.every(1000, () => {
    if (!now || document.hidden) return;
    const on = now.state === 'charging' ? 'charging' : val(now.charge?.plugged) ? 'plugged' : null;
    if (!on) { wallOn = null; wallDue = false; takeWall(null); return; }
    const t = performance.now();
    // (owed until a read begins: one under way as the charge starts is from before it)
    if (wallOn !== undefined && wallOn !== on) { wallTurned = t; wallDue = true; }
    wallOn = on;
    if (wallOld(now.wall_connector, ctx.api.now())) takeWall(null);
    if (wallBusy || (!wallDue && t - wallRead < wallReadMs(now.wall_connector, t - wallTurned))) return;
    wallBusy = true; wallDue = false; wallRead = t;
    ctx.api.get(`cars/${encodeURIComponent(cid)}/now`, null, { fresh: true })
      .then((v) => { if (v && ctx.alive() && wallOn) takeWall(wallOld(v.wall_connector, ctx.api.now()) ? null : v.wall_connector); })
      .catch(() => {}).finally(() => { wallBusy = false; });
  });
  // one drawing of the period at a time (each is built off screen and swapped in whole): asked for meanwhile, it is
  // drawn once more after, with the period as it is by then
  let drawing = null, drawAgain = false, drawnTry = performance.now(), rowsDue = 0;
  const drawWindow = (quiet = false) => {
    if (drawing) { if (!quiet) drawAgain = true; return; }
    drawnTry = performance.now();
    clearTimeout(rowsDue); rowsDue = 0; // (this drawing has what was put off)
    const drawnFor = news;
    drawing = paintWindow({ p: ctx.periodNow() || ctx.period, quiet }).catch(() => false).then((ok) => {
      // (only a drawing that worked has shown what started or ended: one that failed is made again, moveOn)
      if (ok) { newsDrawn = drawnFor; windowFails = 0; } else windowFails++;
      drawing = null;
      if (drawAgain && ctx.alive()) { drawAgain = false; drawWindow(); }
    });
  };
  // a period that ends now moves on while the page is open, also when nothing starts or ends (a long charge, a car
  // parked all day): about one point of its charts at a time (periodStepMs), at once when the page is looked at again
  // after longer. It waits while the charts are being read: the pointer on them moved in the last 30 s, text of them is
  // selected (5 min at most), or the period picker is open. A try that failed is made again a minute later (each one
  // more a minute more, 5 at most), also of a period between two fixed times, and so are today's rows.
  let readAt = -Infinity, todayOf = dayKey(ctx.api.now(), tz), todayAsked = todayOf;
  for (const t of ['pointermove', 'pointerdown', 'keydown']) ctx.on(windowSlot, t, () => { readAt = performance.now(); }, { passive: true });
  const reading = () => {
    if (performance.now() - readAt < 30_000 || document.querySelector('.period-pop:popover-open')) return true;
    const s = globalThis.getSelection?.();
    return performance.now() - readAt < 5 * 60_000 && !!s && !s.isCollapsed && windowSlot.contains(s.anchorNode);
  };
  const moveOn = () => {
    if (document.hidden) return;
    const today = dayKey(ctx.api.now(), tz);
    if ((today !== todayOf || todayFailed) && (today !== todayAsked || performance.now() - todayTry > 60_000)) {
      todayAsked = today;
      paintToday().then((ok) => { if (ok) { todayOf = today; news = ok; } });
    }
    if (windowFails && !drawing && performance.now() - drawnTry > 60_000 * Math.min(windowFails, 5) && !reading()) { drawWindow(true); return; }
    const p = ctx.periodNow();
    // (either way: a clock of this computer that was ahead is put right by the server's answers)
    if (!p || drawing || Math.abs(p.to_ms - ctx.period.to_ms) < periodStepMs(p) || performance.now() - drawnTry < 60_000 || reading()) return;
    drawWindow(true);
  };
  ctx.every(5000, moveOn);
  // the tags' ages go on by the clock: a car that installs an update may send nothing for an hour. The cards that say
  // it installs are drawn again as that ends by the clock
  let installed = !!installing(now);
  ctx.every(15_000, () => {
    if (document.hidden || !now) return;
    if (val(servicePair(now.flags))) paint('head');
    const on = !!installing(now);
    if (installed || on) paint('gauge');
    if (installed && !on) paint('live');
    installed = on;
  });
  ctx.on(document, 'visibilitychange', moveOn);
  // The car's rows changed. Every log says so, about once a minute while the car is awake, and most start or end
  // nothing: today's rows are read each time, and the period (five reads and every chart) is drawn at once only when
  // they say that something started or ended, when they could not be read, or for another kind of change (a price, an
  // update). For logs alone it is drawn as often as it moves on, at least every ROWS_DRAW_MS.
  const ROWS_DRAW_MS = 5 * 60_000;
  // a log of an earlier day says nothing in today's rows, whatever it brought: the period it falls in is drawn soon, at
  // most this often
  const LATE_DRAW_MS = 10_000;
  let rowsT = 0, rowsHeard = null, rowsLate = false, rowsReading = false, rowsDueAt = 0;
  // put off, and its time has come: not under the pointer (ROWS_DRAW_MS more at most), nor while nobody looks
  const rowsDraw = (since) => {
    if (!ctx.alive()) return;
    if (document.hidden || (reading() && performance.now() - since < ROWS_DRAW_MS)) { rowsDue = setTimeout(rowsDraw, 5000, since); return; }
    rowsDue = 0;
    drawWindow();
  };
  const rowsRead = async () => {
    rowsT = 0;
    if (!ctx.alive()) return;
    const rows = rowsHeard, late = rowsLate;
    rowsHeard = null; rowsLate = false;
    rowsReading = true;
    const read = await paintToday();
    rowsReading = false;
    if (!ctx.alive()) return;
    if (rowsHeard) rowsSoon();
    if (!read || read !== news || late || !rows.usual) loadLastCharge();
    if (read) news = read;
    const p = ctx.periodNow() || ctx.period;
    const wait = rowsWait({ rows, news: !read || news !== newsDrawn, period: p, moves: !!ctx.periodNow(),
      stepMs: Math.min(periodStepMs(p), late ? LATE_DRAW_MS : ROWS_DRAW_MS), sinceMs: performance.now() - drawnTry });
    if (wait === 0) drawWindow();
    else if (wait == null) newsDrawn = news; // (nothing of it is in the period shown)
    else {
      const due = performance.now() + wait;
      if (rowsDue && rowsDueAt <= due) return;
      clearTimeout(rowsDue);
      rowsDueAt = due;
      rowsDue = setTimeout(rowsDraw, wait, due);
    }
  };
  // (words that keep coming, as in a rebuild, never put it off: they are taken together)
  const rowsSoon = () => { if (!rowsT && !rowsReading) rowsT = setTimeout(() => afterScroll(rowsRead), 1500); };
  ctx.events('rows', (ev) => {
    if (ev.data?.car !== cid) return;
    rowsHeard = mergeRows(rowsHeard, ev.data);
    // (each by its own span: together with a log of now it would reach into today)
    const to = ev.data.to_ms;
    if (to != null && to <= startOf(ctx.api.now(), 'day', tz) && to > ((ctx.periodNow() || ctx.period).from_ms ?? -Infinity)) rowsLate = true;
    rowsSoon();
  });
  ctx.onCleanup(() => { clearTimeout(pend); clearTimeout(rowsT); clearTimeout(rowsDue); });
  // the live stream's pill counts its age each second, and turns amber by itself when frames stop (the server's
  // "stopped" Now follows within a second); only the inputs line is drawn again (without a stream too: the status
  // beside the name counts its ages). As it turns, the whole Now is drawn (the note, the values no longer marked
  // once the stopped Now is in). Should that Now not come (the page's stream lost it, or is down), /now is read
  // once: the page never keeps the stream's last values as if they were current.
  let wasLive = false, overdueRead = -Infinity;
  ctx.every(1000, () => {
    // (without a stream the status's ages count on too, "Not live · newest value 4 min ago": the line is drawn again
    // only when its words change, about once a minute, not each second)
    if (!now?.live || now.live.state === 'hidden') {
      wasLive = false;
      if (!document.hidden && now) {
        const s = liveStatus(now, ctx.api.now(), { prev: statusShown });
        if (s.state !== statusShown || s.text !== statusText) paintInputs();
      }
      return;
    }
    const live = liveShown();
    if (live !== wasLive) { wasLive = live; takeNow(() => {}); }
    if (!document.hidden) paintInputs();
    const t = performance.now();
    if (!document.hidden && liveOverdue(now.live, ctx.api.now()) && t - overdueRead > 10_000) {
      overdueRead = t;
      ctx.api.get(`cars/${encodeURIComponent(cid)}/now`, null, { fresh: true }).then((v) => { if (v && ctx.alive() && liveOverdue(now.live, ctx.api.now())) takeNow(() => mergeNow(now, v)); }).catch(() => {});
    }
  });
  ctx.onCleanup(onUnitsChange(() => { for (const p of ['gauge', 'place', 'live']) paint(p); drawWindow(); }));
}
