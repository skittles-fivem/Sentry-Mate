// Formatting in the person's units and the car's time zone, as text or as elements. Thin wrappers over
// shared/units.js and shared/time.js, so every page writes numbers, dates and states the same way.

import * as api from '../shared/api.js';
import { h, quantity } from '../shared/dom.js';
import { format, parts, formatMoney, formatMoneyList, unitLabel, possible } from '../shared/units.js';
import { formatNumber } from '../shared/i18n.js';
import {
  formatTime, formatDate, formatDateTime, formatWhen, formatRelative, formatDuration, zoneName, shownZone,
} from '../shared/time.js';
import { preferredCar } from '../shared/state.js';
import { icon } from './icons.js';

export const SEP = ' · ';
export const DASH = '—';

/** A value with its unit, as an element (number and unit never part at a line break). */
export const q = (value, kind, opts) => quantity(value, kind, opts);
/** The same as text: q(7.6, 'distance') -> '7.6 mi'. */
export const qt = (value, kind, opts) => format(value, kind, opts);
/** The unit of a kind in the person's units: unit('speed') -> 'mph'. */
export const unit = (kind) => unitLabel(kind);
/** A plain number in the locale (counts): num(1234) -> '1,234'. */
export const num = (v, digits = 0) => (v == null || Number.isNaN(v) ? DASH : formatNumber(v, { minimumFractionDigits: digits, maximumFractionDigits: digits }));
/** Money per currency, never added across currencies: money([{ currency, amount }]) -> '$12.40 + CA$3.10'. */
export const money = (list) => (Array.isArray(list) && list.length ? formatMoneyList(list) : DASH);
/**
 * A charge's cost as text: its amount, "Free" for one that cost nothing, a dash without one. A place's price comes to 0
 * on a charge of next to nothing too (rounded to a cent): that is no free one.
 */
export const costText = (c) => (!c?.cost ? DASH
  : c.cost.amount === 0 && (c.cost.source !== 'tariff' || c.energy_added_kwh >= 1) ? 'Free' : formatMoney(c.cost.amount, c.cost.currency));
/** The value of a live { value, at_ms } pair, or the plain value. */
export const val = (x) => (x && typeof x === 'object' && 'value' in x ? x.value : x ?? null);
/**
 * The battery % to show for a car's Now (or its place in the list of cars): what can be used now, as the car's screen
 * and the Tesla app show it (lower than the stored % while the battery is cold), else the stored %. Show it as a whole
 * number, rounded once to the nearest, from this figure: 78.46 is 78, where a 78.5 made of it first would be 79. (How
 * the Tesla app rounds is not known.)
 */
export const batteryNow = (n) => possible(val(n?.usable_soc_pct), 0, 100) ?? possible(val(n?.soc_pct), 0, 100);

/** '5:30 PM' in the zone. */
export const time = (ms, tz) => (ms == null ? DASH : formatTime(ms, tz));
/** 'Mon, Nov 16' in the zone. */
export const date = (ms, tz, opts) => (ms == null ? DASH : formatDate(ms, tz, { now: api.now(), ...opts }));
/** 'Mon, Nov 16, 5:30 PM' in the zone. */
export const dateTime = (ms, tz, opts) => (ms == null ? DASH : formatDateTime(ms, tz, { now: api.now(), ...opts }));
/** A date and time ('Mon, Nov 16, 5:30 PM PST') for a narrow cell: it wraps only between the date and the time. */
export const wrapAtTime = (text) => {
  const i = text.lastIndexOf(', ');
  return i < 0 ? text : [text.slice(0, i + 1), text.slice(i + 2)].map((s) => s.replaceAll(' ', '\u00a0')).join(' ');
};
/** 'Today, 5:30 PM', 'Yesterday, 9:02 AM', or the date and time. */
export const when = (ms, tz) => (ms == null ? DASH : formatWhen(ms, tz, api.now()));
/** '2 h 05 min' from milliseconds. */
export const dur = (ms) => (ms == null ? DASH : formatDuration(ms));
/** '5 min ago' against the server's clock. */
export const ago = (ms) => (ms == null ? DASH : formatRelative(ms, api.now()));
/** A period's name inside a sentence: 'last 30 days'; days picked by hand keep their capitals ('Nov 1 – 16, 2026'). */
export const periodInWords = (p) => (p.preset && p.preset !== 'custom' ? p.label.toLowerCase() : p.label);
/** The zone's short name now: 'PST'. */
export const tzName = (tz) => zoneName(api.now(), tz);
/** ' EST' after a clock time in the zone tz, where the page's own zone (base) is another; '' where it is the same. */
export const zoneTail = (ms, tz, base) => {
  const name = ms == null || !tz ? '' : zoneName(ms, tz);
  return name && name !== zoneName(ms, base) ? ` ${name}` : '';
};
/** The zone of the clock at the top on a page without a car: the account's own, else the one of the car it shows
 * (`cars`: the car list), else `fallback` (ctx.tz). */
export const clockZone = (cars, fallback) => {
  const id = preferredCar(cars);
  return shownZone((cars || []).find((c) => c.id === id)?.time_zone || fallback) || Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
};

/**
 * '5 min ago' as an element that stays right: the frame refreshes every [data-ago] element every 15 s.
 * opts.title: a tooltip with the exact time in the zone.
 */
export function agoEl(ms, tz = null) {
  const el = h('span', { class: 'ago', dataset: { ago: ms ?? '' }, title: ms != null && tz ? dateTime(ms, tz) : null }, ago(ms));
  return el;
}
/** Refresh every [data-ago] element under root (the frame calls this every 15 s). */
export function refreshAgo(root = document) {
  for (const el of root.querySelectorAll('[data-ago]')) {
    const ms = Number(el.dataset.ago);
    if (el.dataset.ago === '' || !Number.isFinite(ms)) continue;
    // only when the words changed: a text written again, even the same, counts as a change in a table, and the
    // whole-pixel snap would measure every list on the page again each time (a long signal list, every 15 s)
    const t = ago(ms);
    if (el.textContent !== t) el.textContent = t;
  }
}

/**
 * Whether a car's state is only the last one known: nothing arrived for over an hour (stale), or what arrives holds
 * nothing newer than a day (the bridge still sends older logs, as Data health says of it).
 */
export const lastKnown = (n, now) => !!n?.stale || (n?.at_ms != null && now - n.at_ms > 24 * 3600000);

/** Parts joined with ' · ', each kept on one line when short: joinParts(['1.3 mi', '5 min']). No line begins with the dot. */
export function joinParts(list) {
  const out = [];
  for (const p of list.filter((x) => x != null && x !== '' && x !== false)) {
    if (out.length) out.push('\u00a0· ');
    out.push(typeof p === 'string' && p.length <= 28 ? h('span', { class: 'nowrap' }, p) : p);
  }
  return out;
}

/* ------------------------------------------------------------------ car states */

/** The five car states of the API, with their word and icon. */
export const STATES = Object.freeze({
  driving: { label: 'Driving', icon: 'steer' },
  charging: { label: 'Charging', icon: 'bolt' },
  parked: { label: 'Parked', icon: 'park' },
  asleep: { label: 'Asleep', icon: 'moon' },
  unknown: { label: 'Unknown', icon: 'question' },
});
export const stateLabel = (s) => (STATES[s] || STATES.unknown).label;

/** A state pill: statePill('driving', { stale, lg, text }). Stale draws it dashed and says so. */
export function statePill(state, { stale = false, lg = false, text = null } = {}) {
  return h('span', { class: ['pill', lg && 'pill--lg', stale && 'is-stale'], dataset: { state: STATES[state] ? state : 'unknown' } },
    h('span', { class: 'dot', 'aria-hidden': 'true' }), text || stateLabel(state),
    stale ? h('span', { class: 'sr-only' }, ' (last known, no upload for over an hour)') : null);
}

/** Tyre names, in the API's order: front left, front right, rear left, rear right. */
export const TYRES = Object.freeze([['fl', 'Front left'], ['fr', 'Front right'], ['rl', 'Rear left'], ['rr', 'Rear right']]);

/** What a place point shows: the place name, else the label or short address. */
export function placeName(p) {
  if (!p) return null;
  if (typeof p === 'string') return p;
  return p.place?.name || p.label || (typeof p.address === 'string' ? p.address : p.address?.short) || null;
}
/**
 * The location a charger's name holds, without the words for the charger (its type has a tag of its own):
 * 'Tesla Supercharger, Testville, XA' -> 'Testville, XA', 'Testville Supercharger' -> 'Testville'. A name of nothing else stays.
 */
export function chargerLocation(name) {
  const m = /^(.*?)(?:\btesla\s+)?\bsupercharger\b(.*)$/i.exec(name || '');
  if (!m) return name ?? null;
  const before = m[1].replace(/^tesla\b/i, '').replace(/^[\s,:–-]+|[\s,:–(-]+$/g, '');
  const bare = m[2].replace(/^[\s,:–)-]+|[\s,:–-]+$/g, '');
  const after = /^\(.*\)$/.test(bare) ? bare.slice(1, -1).trim() : bare;
  // ('Testville Supercharger, Testville, XA' names the town twice)
  if (!before || after.toLowerCase().includes(before.toLowerCase())) return after || before || name;
  return after ? `${before}${/^\s*[,:–-]/.test(m[2]) ? ', ' : ' '}${after}` : before;
}
/** The kinds of charger, as the tags say them (the server's `charger_type`). */
export const CHARGER_TYPES = Object.freeze({ supercharger: 'Supercharger', service_center: 'Service center', destination: 'Destination', home: 'Home', work: 'Work', other: 'Other' });
/**
 * A saved place's name as a charge shows it, with the word "Supercharger" beside it when the charge was at one (chargerLocation
 * takes that word off the name). `c`: the charge. An own name that says it itself is shown as it was written, as on every other
 * page; a spot that is not saved stays as it is.
 */
export function chargePlace(name, c) {
  if (c?.charger_type !== 'supercharger' || !c.place) return name;
  const own = c.place.full ?? c.place.name;
  if (/\bsupercharger\b/i.test(own || '')) return own;
  return h('span', null, name, ' ', h('span', { class: 'place-word' }, CHARGER_TYPES.supercharger));
}
/** Where a point is when it has no place and no address (address lookup is off): its position, '0.3000, 0.2180'. */
export function spotText(p) {
  if (!p || typeof p !== 'object') return null;
  const lat = p.lat ?? p.position?.lat, lon = p.lon ?? p.position?.lon;
  return Number.isFinite(lat) && Number.isFinite(lon) ? `${lat.toFixed(4)}, ${lon.toFixed(4)}` : null;
}
/** What a place point shows where one with no place, no address and no position says so (NO_PLACE): its name, else its position, else null. */
export const placeText = (p) => placeName(p) || spotText(p);
export const NO_PLACE = 'Place not known';
/** Whether nothing says where a finished drive began or ended: it is then named once, never as two empty ends with an arrow. */
export const noPlaces = (d) => d?.end_ms != null && !placeText(d.start) && !placeText(d.end);
/** The address line under a place name ('Sanchez St, Noe Valley'), or null when it would repeat the name. */
export function placeDetail(p) {
  if (!p || typeof p !== 'object') return null;
  const a = typeof p.address === 'string' ? p.address : p.address?.short;
  return a && a !== placeName(p) ? a : null;
}

/** 'Model Y · 2025' */
export const carMeta = (c) => [c.model, c.year].filter(Boolean).join(SEP);

const CAR_COLORS = ['--live', '--c-power', '--c-soc', '--c-regen'];
/**
 * The line colour of each car (ids) on a page with several: Map(id -> CSS name). It goes by the car, not by its place
 * in a list, so a car has the same one on every page, whatever the order there. Two cars that would share one (more
 * cars than colours): the later car gets one not used yet, while there is one. warm: false leaves the warm one out.
 */
export function carColors(ids, { warm = true } = {}) {
  const all = [...CAR_COLORS, ...(warm ? ['--c-charge'] : []), '--c-elev'];
  const num = (id) => Number(String(id).slice(1)) || 1;
  const out = new Map(), used = new Set();
  for (const id of [...new Set(ids)].sort((a, b) => num(a) - num(b))) {
    const own = CAR_COLORS[(num(id) - 1) % CAR_COLORS.length];
    const color = used.has(own) ? all.find((c) => !used.has(c)) || own : own;
    used.add(color);
    out.set(id, color);
  }
  return out;
}

/** An icon and text in one inline element: withIcon('warn', 'Low'). */
export const withIcon = (id, text, cls) => h('span', { class: ['with-icon', cls] }, icon(id, 'ico--sm'), text);

/** The pieces of a formatted value, for pages that place number and unit themselves. */
export { parts };
