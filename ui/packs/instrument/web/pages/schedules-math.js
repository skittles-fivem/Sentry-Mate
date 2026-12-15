// The Schedules page's rules and words, without the page (docs/car-control.md, S): temperatures as the Pi keeps them
// (tenths of a degree C), the days as a bitmask (bit 0 = Sunday), a form's values checked and turned into the arguments
// of a command, whether the list shows what was sent, what can be changed right now and why not, and the sentences for
// all of it. Nothing here touches the page or sends anything. Tests: ui/tools/schedules_math.test.js.

import { ageText, bleText, keyText, mayHaveHappened, NO_SESSION, piRestarted, SERVER_RESTARTED, tookItsPlace, TZ_UNKNOWN } from '../shared/carcommands.js';

/* ------------------------------------------------------------------ temperatures (B.1a) */

const away = (x) => Math.sign(x) * Math.round(Math.abs(x)) + 0;   // .5 goes away from zero, as on the Pi (never -0)
export const fFromDc = (dc) => away((dc * 9) / 50 + 32);
export const dcFromF = (f) => away(((f - 32) * 50) / 9);

/** What a temperature field shows: whole degrees F, or degrees C with one decimal. */
export const dcToField = (dc, unit) => (dc == null ? '' : unit === 'f' ? String(fFromDc(dc)) : (dc / 10).toFixed(1));
/** What was typed, as the Pi keeps it: null for nothing typed, NaN for what is no number. */
export function fieldToDc(text, unit) {
  const s = String(text ?? '').trim().replace(',', '.').replace('−', '-');
  if (!s) return null;
  if (!/^[+-]?(\d+\.?\d*|\.\d+)$/.test(s)) return NaN;
  return unit === 'f' ? dcFromF(away(Number(s))) : away(Number(s) * 10);
}
export const tempText = (dc, unit) => (dc == null ? 'Unknown' : `${dcToField(dc, unit)} ${unit === 'f' ? '°F' : '°C'}`);
/** A reading from the car (not a setting): one decimal in both units, as the Stream Deck shows it (9.0 °C is 48.2 °F). */
export const readingText = (dc, unit) => (dc == null ? 'Unknown' : `${(unit === 'f' ? (dc * 9) / 50 + 32 : dc / 10).toFixed(1).replace(/^-0\.0$/, '0.0')} ${unit === 'f' ? '°F' : '°C'}`);

/* ------------------------------------------------------------------ days and times */

export const DAYS = Object.freeze(['sun', 'mon', 'tue', 'wed', 'thu', 'fri', 'sat']);
const SHORT = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
export const LONG = Object.freeze(['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday']);
/** The days in the order people read them here: Monday first. */
export const WEEK = Object.freeze([1, 2, 3, 4, 5, 6, 0]);
export const hasDay = (days, bit) => (days & (1 << bit)) !== 0;

export function daysText(days) {
  if (days === 127) return 'Every day';
  if (days === 62) return 'Weekdays (Mon to Fri)';
  if (days === 65) return 'Weekends (Sat, Sun)';
  const on = WEEK.filter((b) => hasDay(days, b));
  return on.length === 1 ? `Every ${LONG[on[0]]}` : on.map((b) => SHORT[b]).join(', ');
}

/** Minutes after midnight for a time field ('05:00'), and back (null when it is no time). */
export const minToField = (m) => (m == null ? '' : `${String(Math.floor(m / 60)).padStart(2, '0')}:${String(m % 60).padStart(2, '0')}`);
export function fieldToMin(s) {
  const m = /^([01]\d|2[0-3]):([0-5]\d)(:\d\d)?$/.exec(String(s ?? '').trim());
  return m ? Number(m[1]) * 60 + Number(m[2]) : null;
}

/** A time of one zone in another, for a hint: shiftMin(300, 180) -> { min: 480, day: 0 } (day: -1, 0 or 1). */
export function shiftMin(min, offsetMin) {
  const t = min + offsetMin;
  return { min: ((t % 1440) + 1440) % 1440, day: Math.floor(t / 1440) };
}

const dayWord = (d) => (!d ? '' : d === 1 ? ' the next day' : d === -1 ? ' the day before' : ` ${Math.abs(d)} days ${d > 0 ? 'later' : 'earlier'}`);
/** A time of the Sentry USB for a reader in another zone: '1:00 AM Eastern Time, the next day'. */
export function ownTime(min, offsetMin, clock, zone) {
  const t = shiftMin(min, offsetMin);
  return `${clock(t.min)} ${zone}${t.day ? `,${dayWord(t.day)}` : ''}`;
}
/** The same for a window: '2:00 AM to 5:00 AM the next day' (the day is told against the one the window starts on). */
export function ownHours(start, end, offsetMin, clock) {
  const a = shiftMin(start, offsetMin), b = shiftMin(end + (nextDay(start, end) ? 1440 : 0), offsetMin);
  return `${clock(a.min)}${a.day === b.day ? '' : dayWord(a.day)} to ${clock(b.min)}${dayWord(b.day)}`;
}
/** Whether a window ends on the day after the one it starts on. */
export const nextDay = (start, end) => start != null && end != null && end < start;
/** '11:00 PM to 2:00 AM the next day'. */
export const hoursText = (start, end, clock) => `${clock(start)} to ${clock(end)}${nextDay(start, end) ? ' the next day' : ''}`;

/* ------------------------------------------------------------------ the kinds of schedule */

export const KINDS = Object.freeze({
  charge: { one: 'charge schedule', a: 'a charge schedule', car: true },
  precond: { one: 'precondition schedule', a: 'a precondition schedule', car: true },
  legacy_charge: { one: 'scheduled charging', a: 'scheduled charging', car: true },
  legacy_departure: { one: 'scheduled departure', a: 'scheduled departure', car: true },
  battery_heat: { one: 'battery heat schedule', a: 'a battery heat schedule', car: false },
  warmup: { one: 'battery warm-up', a: 'the battery warm-up', car: false },
});
const OF_ID = { ch: 'charge', pc: 'precond', lc: 'legacy_charge', ld: 'legacy_departure', bh: 'battery_heat', wu: 'warmup' };
export const typeOfId = (id) => OF_ID[String(id ?? '').slice(0, 2)] || null;
export const isCar = (type) => !!KINDS[type]?.car;
const FIXED = { legacy_charge: 'Scheduled charging', legacy_departure: 'Scheduled departure', warmup: 'Battery warm-up' };
export const titleOf = (it) => FIXED[it.type] || it.name || 'Unnamed';

/**
 * When a schedule runs, in words. clock(minutes) writes a time as the reader reads times; own(minutes) adds what a time
 * of the Sentry USB is for a reader in another zone (' (8:00 AM Eastern Time)'), or nothing.
 */
export function whenText(it, clock, own = () => '') {
  switch (it.type) {
    case 'charge':
      if (it.start == null) return `Charging ends at ${clock(it.end)}`;
      return it.end == null ? `Charging starts at ${clock(it.start)}` : `Charges from ${hoursText(it.start, it.end, clock)}`;
    case 'precond': return `Ready at ${clock(it.precondition_time)}`;
    case 'legacy_charge': return `Charging starts at ${clock(it.minutes)}`;
    case 'legacy_departure': return `Ready to leave at ${clock(it.minutes)}`;
    case 'battery_heat':
      return `Starts ${clock(it.start)}${own(it.start)} · ${it.max_minutes == null ? 'until the car finishes (at most 2 h)' : `heats up to ${it.max_minutes} min`}`;
    default: return '';
  }
}

export const MODES = Object.freeze([['off', 'Off'], ['all', 'Every day'], ['weekdays', 'Weekdays only']]);
const MODE = Object.fromEntries(MODES);

/** The smaller facts of a schedule: the days, then what else it says. */
export function factsOf(it, clock, unit, own = () => '') {
  if (it.type === 'legacy_charge') return [];
  if (it.type === 'legacy_departure') {
    return [`Warm or cool the car first: ${MODE[it.precond].toLowerCase()}`,
      `Charge at cheaper hours: ${MODE[it.off_peak].toLowerCase()}${it.off_peak === 'off' ? '' : `, until ${clock(it.off_peak_end)}`}`];
  }
  const out = [it.one_time
    ? it.type === 'battery_heat' || !it.days ? 'Runs once, at the next start' : `Runs once (${daysText(it.days)})`
    : daysText(it.days)];
  if (it.type === 'battery_heat') {
    const at = (k) => WEEK.indexOf(DAYS.indexOf(k));
    for (const [d, m] of Object.entries(it.times || {}).sort((a, b) => at(a[0]) - at(b[0]))) out.push(`${LONG[DAYS.indexOf(d)]} at ${clock(m)}${own(m)}`);
    if (it.start_below_dc != null) out.push(`Only below ${tempText(it.start_below_dc, unit)}`);
    if (it.target_dc != null) out.push(`Heats to ${tempText(it.target_dc, unit)}`);
  }
  return out;
}

const ORIGIN = { sm: 'Set here', pi: 'Set on the Sentry USB', car: 'Changed in the car or Tesla app', app: 'Changed in the Tesla app' };
export const originText = (o) => ORIGIN[o] || 'Changed';

/* ------------------------------------------------------------------ places */

/** Metres between two points. */
export function metres(aLat, aLon, bLat, bLon) {
  const r = Math.PI / 180, s = Math.sin(((bLat - aLat) * r) / 2), t = Math.sin(((bLon - aLon) * r) / 2);
  return 12742000 * Math.asin(Math.min(1, Math.sqrt(s * s + Math.cos(aLat * r) * Math.cos(bLat * r) * t * t)));
}
/** The saved place a schedule's position (micro-degrees) is in, the nearest one, or null. */
export function placeAt(places, lat, lon) {
  let best = null, at = Infinity;
  for (const p of places || []) {
    const d = metres(lat / 1e6, lon / 1e6, p.lat, p.lon);
    // (the car matches a schedule to a place more loosely than the circle drawn here)
    if (d <= Math.max(p.radius_m || 0, 150) && d < at) { best = p; at = d; }
  }
  return best;
}

/**
 * The saved places for the list of a schedule's place: home and work first, then the nearest to the car (here: where it
 * is, or null), else by name. [{ place, label }]: two with the same name are told apart by their town, else by how far
 * away they are (far(metres) writes a distance), else by their position.
 */
export function placeList(places, here = null, far = (m) => `${Math.round(m)} m`) {
  const rank = (p) => (p.kind === 'home' ? 0 : p.kind === 'work' ? 1 : 2), away = (p) => (here ? metres(here.lat, here.lon, p.lat, p.lon) : 0);
  const town = (p) => p.address?.locality || p.address?.short || null;
  const list = [...(places || [])].sort((a, b) => rank(a) - rank(b) || away(a) - away(b) || String(a.name).localeCompare(String(b.name)));
  return list.map((p) => {
    const same = list.filter((x) => x.name === p.name);
    if (same.length < 2) return { place: p, label: p.name };
    const told = town(p) && same.every((x) => x === p || town(x) !== town(p)) ? town(p) : here ? `${far(away(p))} away` : `${p.lat.toFixed(4)}, ${p.lon.toFixed(4)}`;
    return { place: p, label: `${p.name} (${told})` };
  });
}

/** A typed latitude (max 90) or longitude (max 180) in micro-degrees: '37.5', '37.5°', '37.5° S'; null when it is none. */
export function degrees(text, max) {
  const m = /^(-?\d+(?:\.\d+)?)\s*°?\s*([NSEW]?)$/i.exec(String(text ?? '').trim().replace(',', '.').replace('−', '-'));
  if (!m || (m[2] && !(max === 90 ? /[NS]/i : /[EW]/i).test(m[2]))) return null;
  const n = Number(m[1]) * (/[SW]/i.test(m[2]) ? -1 : 1);
  return Math.abs(n) <= max ? Math.round(n * 1e6) + 0 : null;
}

/* ------------------------------------------------------------------ a form's values -> a command's arguments (S.3) */

const FIELDS = {
  charge: ['name', 'days', 'start', 'end', 'one_time', 'enabled', 'lat', 'lon'],
  precond: ['name', 'days', 'precondition_time', 'one_time', 'enabled', 'lat', 'lon'],
  legacy_charge: ['enabled', 'minutes'],
  legacy_departure: ['enabled', 'minutes', 'precond', 'off_peak', 'off_peak_end'],
  battery_heat: ['name', 'days', 'start', 'max_minutes', 'one_time', 'times', 'target_dc', 'start_below_dc', 'enabled'],
  warmup: ['on', 'mode', 'low_dc', 'high_dc', 'target_dc', 'how', 'start', 'end', 'days'],
};

/** The schedule's own fields, for a form: what an item leaves out is null. */
export const draftOf = (type, it = {}) => Object.fromEntries(FIELDS[type].map((k) => [k, it[k] ?? null]));

/** A new schedule as its form opens. */
export function freshDraft(type, at = null) {
  const pos = { lat: at?.lat ?? null, lon: at?.lon ?? null };
  if (type === 'charge') return { ...draftOf(type), days: 127, start: 0, end: 360, one_time: false, enabled: true, ...pos };
  if (type === 'precond') return { ...draftOf(type), days: 62, precondition_time: 450, one_time: false, enabled: true, ...pos };
  return { ...draftOf('battery_heat'), days: 127, start: 300, max_minutes: 30, one_time: false, enabled: true };
}

/**
 * Checks a form's values and gives the command's fields: { args, errors } (errors: field -> sentence, {} when it can be
 * sent). Names are trimmed and in NFC, what is empty is left out, and a battery heat schedule's day times are sent only
 * for its days and where they differ from its start.
 */
export function argsOf(type, d, unit = 'c') {
  const errors = {}, args = {}, has = (k) => FIELDS[type].includes(k);
  const t = (dc) => tempText(dc, unit);
  for (const k of FIELDS[type]) if (d[k] != null) args[k] = d[k];
  if ('name' in args) {
    args.name = String(args.name).trim().normalize('NFC');
    if (!args.name) delete args.name;
    else if ([...args.name].length > 40) errors.name = 'Use 40 characters or fewer.';
    else if (/[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/u.test(args.name)) errors.name = 'The name has a character that can\'t be used. Type it again.';
  }
  for (const k of ['precondition_time', 'minutes', 'off_peak_end']) if (has(k) && args[k] == null) errors[k] = 'Choose a time.';
  if (has('days') && !(args.days >= 1 && args.days <= 127)) {
    if (type === 'warmup' || !args.one_time) errors.days = 'Choose at least one day.';
    else args.days = type === 'battery_heat' ? 127 : 0;   // (the Pi wants days for battery heat, even when it runs once)
  }
  if (has('lat') && (args.lat == null || args.lon == null)) errors.lat = 'Choose where this schedule applies.';
  if (type === 'charge') {
    if (args.start == null && args.end == null) errors.start = 'Set a start time, an end time, or both.';
    else if (args.start === args.end) errors.end = 'The end must differ from the start.';
  }
  const range = (k, lo, hi) => {
    if (args[k] == null) return;
    if (!Number.isInteger(args[k])) errors[k] = 'Type a number.';
    else if (args[k] < lo || args[k] > hi) errors[k] = `Use a temperature from ${t(lo)} to ${t(hi)}.`;
  };
  if (type === 'battery_heat') {
    if (args.start == null) errors.start = 'Choose a time.';
    if (args.max_minutes != null && !(Number.isInteger(args.max_minutes) && args.max_minutes >= 5 && args.max_minutes <= 120)) errors.max_minutes = 'Use 5 to 120 minutes, or leave it empty.';
    range('target_dc', 0, 378); range('start_below_dc', 0, 378);
    if (!errors.target_dc && !errors.start_below_dc && args.target_dc != null && args.start_below_dc != null && args.target_dc < args.start_below_dc) {
      errors.target_dc = `"Heat to" can't be lower than "Only start below" (${t(args.start_below_dc)}).`;
    }
    if (args.times) {
      const kept = Object.entries(args.times).filter(([k, v]) => v != null && v !== args.start && hasDay(args.days || 0, DAYS.indexOf(k)));
      if (kept.length) args.times = Object.fromEntries(kept); else delete args.times;
    }
  }
  if (type === 'warmup') {
    for (const k of ['start', 'end']) if (args[k] == null) errors[k] = 'Choose a time.';
    if (!errors.start && !errors.end && args.start === args.end) errors.end = 'The end must differ from the start.';
    for (const k of ['low_dc', 'high_dc', 'target_dc']) if (args[k] == null) errors[k] = 'Type a temperature.';
    range('low_dc', -289, 267); range('high_dc', -262, 378); range('target_dc', 0, 378);
    if (!errors.low_dc && !errors.high_dc && args.high_dc < args.low_dc + 27) errors.high_dc = `High must be at least ${unit === 'f' ? '5 °F' : '2.7 °C'} above Low.`;
  }
  return { args, errors };
}

/** Whether a schedule on the list has exactly these fields (a position may be off by 20 millionths of a degree). */
export function sameFields(type, it, args) {
  const flat = (t) => JSON.stringify(Object.entries(t || {}).sort());
  return FIELDS[type].every((k) => {
    const a = it[k] ?? null, b = args[k] ?? null;
    if (k === 'lat' || k === 'lon') return a === b || (a != null && b != null && Math.abs(a - b) <= 20);
    return k === 'times' ? flat(a) === flat(b) : a === b;
  });
}

/* ------------------------------------------------------------------ what differs, for a change that met another */

const YES = (v) => (v ? 'Yes' : 'No');
export const HOW = Object.freeze([['manual', 'Manual battery preconditioning'], ['climate', 'Climate'], ['max', 'Max preconditioning (Defrost)']]);
const HOW_TEXT = Object.fromEntries(HOW);

/** The fields that differ between two states of a schedule (a position is one thing, named 'lat'). */
export const changedFields = (type, a, b) => FIELDS[type].filter((k) => k !== 'lon'
  && !sameFields(type, { ...b, ...(k === 'lat' ? { lat: a.lat, lon: a.lon } : { [k]: a[k] }) }, b));

/**
 * A person's change once more, on the schedule as it is now: only what they changed (from: the schedule as it was when
 * they opened it, mine: what they made of it); everything else stays as it is now. Without `from` nobody knows which
 * fields those were, so it is all of theirs.
 */
export function merge(type, from, mine, now) {
  if (!from) return draftOf(type, mine);
  const out = draftOf(type, now);
  // (what they opened in the form a command has, or a name written another way would pass for a change)
  for (const k of changedFields(type, argsOf(type, draftOf(type, from)).args, mine)) { out[k] = mine[k] ?? null; if (k === 'lat') out.lon = mine.lon ?? null; }
  return out;
}

/** field -> [its label, its value in words]. */
function wordsOf(type, { clock, unit }) {
  const time = (v) => (v == null ? 'Not set' : clock(v));
  const temp = (v) => (v == null ? 'Not set' : tempText(v, unit));
  const times = (v) => (v && Object.keys(v).length ? Object.entries(v).map(([d, m]) => `${SHORT[DAYS.indexOf(d)]} ${clock(m)}`).join(', ') : 'None');
  const wu = type === 'warmup';
  return {
    name: ['Name', (v) => v || 'Unnamed'], enabled: ['Turned on', YES], on: ['Automatic warm-up', (v) => (v ? 'On' : 'Off')],
    days: ['Days', (v) => (v ? daysText(v) : 'None')], one_time: ['Run once', YES],
    start: [wu ? 'From' : 'Start', time], end: [wu ? 'Until' : 'End', time],
    precondition_time: ['Ready at', time], minutes: [type === 'legacy_charge' ? 'Start' : 'Leave at', time],
    precond: ['Warm or cool first', (v) => MODE[v]], off_peak: ['Cheaper hours', (v) => MODE[v]], off_peak_end: ['Cheaper hours end', time],
    max_minutes: ['Heat for at most', (v) => (v == null ? 'Until the car finishes' : `${v} min`)], times: ['Other times', times],
    target_dc: [wu ? 'Target' : 'Heat to', temp], start_below_dc: ['Only start below', temp], low_dc: ['Low', temp], high_dc: ['High', temp],
    mode: ['How it works', (v) => (v === 'once' ? 'Warm once' : 'Keep in range')], how: ['How to heat', (v) => HOW_TEXT[v]],
  };
}

/** [[label, now, yours]] for every field that differs between a schedule as it is now and a person's change. */
export function differences(type, now, mine, { clock, unit, place }) {
  const rows = wordsOf(type, { clock, unit }), out = [];
  for (const k of changedFields(type, now, mine)) {
    if (k === 'lat') out.push(['Where', place(now.lat, now.lon), place(mine.lat, mine.lon)]);
    else out.push([rows[k][0], rows[k][1](now[k] ?? null), rows[k][1](mine[k] ?? null)]);
  }
  return out;
}

/* ------------------------------------------------------------------ what can be changed now, and why not */

/**
 * What GET /cars/{car}/control adds to the schedules answer, in the few words this page needs. Every part may be missing:
 * the page then goes by the schedules answer alone, and the server refuses what can't be done.
 */
export function readControl(c) {
  const r = c?.reachability || {}, a = c?.car_state?.asleep;
  return {
    // 'on', or why control is off: 'off' (this server), 'car_off', 'takeover', 'unpaired', 'needs_repair'
    control: r.control ?? null,
    // (values of the car may be days old: one that old says nothing of now)
    asleep: a && a.age_ms <= FRESH_MS ? a.value : null,
    clock_synced: r.clock_synced ?? null, clock_skew_ms: r.clock_skew_ms ?? null,
    // (why there is no Bluetooth link, and why the Sentry USB runs no schedules, where it says so)
    ble: r.ble ?? null, ble_why: r.ble_why ?? null, sched_off: r.sched_off ?? null,
    banners: (c?.banners || []).map((b) => b?.code).filter(Boolean),
  };
}
const FRESH_MS = 75_000;

const NOT_VERIFIED = 'It is paired, but it has not answered yet. Check that it has power and internet. Changes can be made as soon as it answers.';
const CONTROL_OFF = {
  unpaired: 'This car isn\'t paired with its Sentry USB.', needs_repair: 'The Sentry USB in this car must be paired again.',
  off: 'Car control is off on this server.', car_off: 'Car control is off for this car.',
  takeover: 'Car control turned itself off: another device used the Sentry USB\'s link.',
  bad_signature: 'A message came that the Sentry USB did not sign. An admin must check it on the Controls page first. Changes already on their way are finished as usual.',
};

/** The commands that change something, and what each one is called in a sentence. */
const EDITS = Object.freeze({ 'sched-add': 'adding schedules', 'sched-edit': 'changing schedules', 'sched-delete': 'deleting schedules', 'warmup-set': 'the battery warm-up settings' });
const LACK = {
  verb_off: ['Turned off for this car in Settings › Car control', 'An admin turned this off for this car (Settings › Car control).'],
  not_supported: ['This Sentry USB can\'t do this yet (update it)', 'This Sentry USB can\'t do this yet. Update it.'],
  other: ['Turned off for this car in Settings › Car control, or the Sentry USB needs an update', 'An admin turned this off for this car (Settings › Car control), or the Sentry USB needs an update.'],
};
const lackOf = (reason) => (Object.hasOwn(LACK, reason ?? '') ? reason : 'other');
/** Why an account that may change the schedules can't send this one command, as a sentence, or null. (d.why_not: the server's reasons) */
export const lackText = (d, verb) => (d.level !== 'edit' || (d.verbs || []).some((v) => v.verb === verb) ? null : LACK[lackOf(d.why_not?.[verb])][1]);
/** What can't be changed here although other things can: ['Turned off for this car ...: adding schedules.'] */
export function lacking(d) {
  const by = new Map();
  for (const [verb, what] of Object.entries(EDITS)) if (lackText(d, verb)) { const k = lackOf(d.why_not?.[verb]); by.set(k, [...(by.get(k) || []), what]); }
  return [...by].map(([k, list]) => `${LACK[k][0]}: ${list.join(', ')}.`);
}
/** Nothing at all can be changed, though control is on: the server's reason for it. */
function noneText(d) {
  const why = new Set(Object.keys(EDITS).map((v) => lackOf(d.why_not?.[v])));
  if (why.size === 1 && why.has('not_supported')) return 'This Sentry USB can\'t change schedules yet. Update it.';
  if (why.size === 1 && why.has('verb_off')) return 'An admin turned off changing schedules for this car. It can be turned on again in Settings › Car control.';
  return 'Changing schedules is turned off for this car in Settings › Car control, or the Sentry USB needs an update.';
}

/**
 * What stands in the way. d: the schedules answer; c: readControl(). Gives { all, car }: why nothing can be changed, and
 * why nothing kept in the car can be, each { code, title, text } or null.
 */
export function blocks(d, c = {}) {
  const pi = d.pi || {}, verbs = (d.verbs || []).map((v) => v.verb);
  const told = (code) => !!c.banners?.includes(code);
  // (the banner `takeover` is a warning alone; the same word of `control` is control that turned itself off)
  const hit = c.control && c.control !== 'on' ? (c.control in CONTROL_OFF ? c.control : 'car_off') : told('bad_signature') ? 'bad_signature' : null;
  let all = null, car = null;
  // (it then takes no schedule command, and one without any would be told as turned off here)
  const zone = c.sched_off === 'tz_unknown' && pi.online !== false && !hit;
  if (zone) {
    all = { code: 'tz_unknown', ...TZ_UNKNOWN };
  } else if (hit || (d.level === 'edit' && !verbs.some((v) => v.startsWith('sched-') || v === 'warmup-set'))) {
    all = { code: hit || 'off', title: 'Schedules can\'t be changed right now', text: hit ? CONTROL_OFF[hit] : told('not_verified') ? NOT_VERIFIED : c.control === 'on' ? noneText(d) : 'Car control is off for this car, or the car must be paired again. An admin can check Car control in Settings.' };
  } else if (told('broker_off')) {
    all = { code: 'broker_off', title: 'The built-in broker is off', text: 'Sentry Mate reaches the Sentry USB through it. An admin can turn it on in Settings › Integrations.' };
  } else if (told('no_login')) {
    all = { code: 'no_login', title: 'The Sentry USB can\'t sign in', text: 'Its login here is gone. An admin must pair it again in Settings › Car control.' };
  } else if (told('not_verified')) {
    all = { code: 'not_verified', title: 'Waiting for the Sentry USB\'s first answer', text: NOT_VERIFIED };
  } else if (pi.online === false) {
    all = { code: 'offline', title: 'The Sentry USB is offline', text: 'It needs power from the car and an internet connection (a phone hotspot or LTE). This is the list as it was last sent. Changes can be made again when the Sentry USB is back.' };
  } else if (pi.control_on === false) {
    all = { code: 'pi_off', title: 'Control is off on the Sentry USB', text: 'Turn on "Accept commands from Sentry Mate" on the Sentry USB to change schedules here. If that switch is on there already, its Bluetooth key is missing or is for another car: the same page says which.' };
  } else if (c.clock_synced === false || told('clock')) {
    all = { code: 'clock', title: c.clock_synced === false ? 'The Sentry USB\'s clock is not set' : 'The Sentry USB\'s clock is wrong', text: 'It takes no changes until it has the right time. It sets its clock by itself once it has internet.' };
  } else if (told('server_clock')) {
    all = { code: 'server_clock', title: 'This server\'s clock is not set', text: 'Changes can be made again once the server\'s own clock is synced.' };
  }
  if (pi.ble != null && pi.ble !== true && pi.ble !== 'connected') {
    car = { code: 'ble', title: 'No Bluetooth link to the car', text: `${bleText(pi.ble, c.ble === pi.ble ? c.ble_why : null) || 'The Sentry USB has no Bluetooth link to the car right now.'} Schedules kept in the car, and the heating buttons, wait until it is back. Battery heat and warm-up settings can still be changed.` };
  } else if (told('not_in_park')) {
    car = { code: 'gear', title: 'The car is not in Park', text: 'Car schedules can be changed only in Park. Battery heat and warm-up settings can still be changed: they are saved on the Sentry USB, which applies them while you drive.' };
  }
  return { all, car };
}
/** Why this kind ('heat': the heating buttons) can't be changed now (a block), or null. */
export const blockOf = (b, type) => b.all || (isCar(type) || type === 'heat' ? b.car : null);

/* ------------------------------------------------------------------ the warm-up's live state (S.5) */

const WAITING = {
  no_data: 'No battery temperature yet.', unplugged: 'The car isn\'t plugged in.', not_in_park: 'The car must be in Park to heat.',
  outside_window: 'Outside the hours set here.', waiting: 'On, and watching the battery temperature.',
  cooldown: 'Taking a short break before it heats again.', done: 'The battery reached its target.',
};
const WITH = { manual: 'battery preconditioning', climate: 'the climate system', max: 'max preconditioning (Defrost)' };
/** { group: 'off' | 'waiting' | 'heating' | 'error', title, text } of the Pi's warm-up status (null: not told). */
export function heatState(s) {
  if (!s) return { group: 'off', title: 'No live status', text: 'The Sentry USB hasn\'t sent the warm-up\'s status.' };
  const how = WITH[s.how] ? ` with ${WITH[s.how]}` : '';
  if (s.state === 'heating') return { group: 'heating', title: 'Heating', text: s.test ? `Started by hand${how}. It stops by itself after 30 minutes at the latest.` : `Warming the battery${how}.` };
  if (s.state === 'error') return { group: 'error', title: 'Problem', text: s.msg || 'The Sentry USB reports a problem with the warm-up.' };
  if (s.state === 'off') return { group: 'off', title: 'Off', text: 'The battery is not warmed by itself.' };
  if (s.state === 'not_configured') return { group: 'off', title: 'Not set up', text: 'The Sentry USB needs its Sentry Mate connection first. Set it up on the Sentry USB.' };
  if (s.held) return { group: 'waiting', title: 'Stopped', text: 'Stopped by hand. It starts by itself again in the next set hours.' };
  return { group: 'waiting', title: 'Waiting', text: WAITING[s.state] || 'Waiting.' };
}

/** Whether the car is surely not plugged in: a status that is fresh (heard: its age) and says so. Unknown is not "no". */
export const unplugged = (s, heard_ms) => s?.plugged_in === false && heard_ms <= FRESH_MS && (s.age_ms ?? 0) <= 5 * 60_000;

/** What the place of the car is called in the list of places. here: { name, age_ms } (age_ms: how long ago it was there). */
export const hereText = (here) => `${here.age_ms != null && here.age_ms > 10 * 60_000 ? `Where the car was ${ageText(here.age_ms)} ago` : 'Where the car is now'}${here.name ? ` (${here.name})` : ''}`;

/* ------------------------------------------------------------------ what became of a command */

const REASON = {
  // the Pi's answers (D.6)
  control_off: 'Control is off on the Sentry USB.', group_off: 'Schedules are not allowed on the Sentry USB.', rate_limited: 'Too many changes in a short time. Wait a little, then try again.',
  busy: 'Other commands are waiting already. Try again in a moment.', not_in_park: 'The car is not in Park.',
  gear_unknown: 'The Sentry USB could not read whether the car is in Park.', car_refused: 'The car did not accept it.',
  clock_unsynced: 'The Sentry USB\'s clock is not set yet.', clock_skew: 'The clocks of the server and the Sentry USB differ too much.',
  ble_down: 'The Sentry USB has no Bluetooth link to the car.', no_session: NO_SESSION, wake_failed: 'The car did not wake up.',
  timeout: 'The car did not answer in time.', ble_error: 'The Bluetooth link to the car failed.', expired: 'The Sentry USB got it too late, so nothing was changed.',
  cancelled: 'It was cancelled.', waited_too_long: 'It waited too long behind another command, so it was not sent. Try again.', internal: 'The Sentry USB had a problem.', bad_args: 'The Sentry USB did not accept these values.',
  blocked_verb: 'The Sentry USB does not allow this.', unknown_verb: 'This Sentry USB can\'t do this yet. Update it.',
  // the server's own (G.2)
  bad_signature: 'A message came that the Sentry USB did not sign, and an admin must check it on the Controls page first. Your change is kept here: send it again after that.',
  pi_offline: 'The Sentry USB is offline.', pi_control_off: 'Control is off on the Sentry USB.', sched_sharing_off: 'The Sentry USB doesn\'t share its schedules.',
  pending_unknown: 'The last try has no answer yet. Wait two minutes, then look at the list.', server_clock: 'This server\'s clock is wrong.',
  network: 'No answer from the server. It may have been saved: look at the list.',
  idempotency_mismatch: 'It arrived the first time, so nothing was sent again. Look at the list.',
};
const DENIED = {
  control_off: 'Car control is off on this server.', car_off: 'Car control is off for this car.', unpaired: 'This car isn\'t paired with its Sentry USB.',
  verb_off: LACK.verb_off[1], not_supported: LACK.not_supported[1],
  group_not_granted: 'Your account may not change this.', admin_only: 'Only an admin may do this.', expired_grant: 'Your access to this car has ended.',
};
const NO_PERMISSION = 'It was cancelled, because your account may not do this any more.';
const WHY_CANCELLED = { control_off: 'It was cancelled, because control was turned off.', permission: NO_PERMISSION, no_permission: NO_PERMISSION, pairing: 'It was cancelled, because the pairing with the Sentry USB ended.' };
const sentence = (s) => `${s}${/[.!?]$/.test(s) ? '' : '.'}`;
/** Why a command did not go through, as a sentence. msg is the car's or the Pi's own words (shown as text only). */
export function reasonText(code, { msg = null, reason = null, cancel_why = null } = {}) {
  if (code === 'not_allowed') return DENIED[reason] || 'Your account may not change this.';
  if (code === 'changed_on_pi') return 'This changed on the Sentry USB or in the car since you opened it. Your change was not applied.';
  if (mayHaveHappened({ msg })) return piRestarted(msg) ? 'The Sentry USB restarted meanwhile, so it may have happened. Check the list.' : 'The car did not reply, so it may have happened. Check the list.';
  if (code === 'precondition') return msg ? sentence(msg) : 'The Sentry USB can\'t do this right now.';
  if (code === 'gear_unknown' && msg) return 'The Sentry USB could not read the car, so it did nothing. Try again.';
  if (code === 'internal' && msg) return `The Sentry USB had a problem: ${sentence(msg)}`;
  if (code === 'control_off' && msg) return keyText(msg) || REASON.control_off;
  if (code === 'server_restarted' || (code === 'waited_too_long' && /server was restarted/i.test(msg || ''))) return SERVER_RESTARTED;
  if (code === 'cancelled') return WHY_CANCELLED[cancel_why] || REASON.cancelled;
  if (code === 'car_refused') return msg ? `The car said: ${msg}` : REASON.car_refused;
  if (/^duplicate_of/.test(code || '')) return 'This was sent already.';
  return REASON[code] || msg || 'It did not work. Try again.';
}

const FINAL = new Set(['refused', 'failed', 'expired', 'cancelled']);
export const isHeat = (verb) => verb === 'warmup-test-start' || verb === 'warmup-test-stop';
export const isSched = (verb) => isHeat(verb) || verb === 'warmup-set' || /^sched-/.test(verb || '');
export const isFailed = (job) => FINAL.has(job.status);
/** It ended badly and may have been carried out all the same: the Sentry USB restarted, or the car did not reply. */
export const mayHave = (job) => isFailed(job) && mayHaveHappened(job);
/** It waited on the server, and a press after it took its place: meant so by who pressed, and nothing to do about it. */
export const replaced = (job) => !mayHave(job) && tookItsPlace(job);
const UNDER_WAY = new Set(['sending', 'queued', 'accepted']);
/**
 * Whether a command keeps its row from being changed: while it is under way, and shortly after it is done, until the list
 * shows it. One the car has not been read for again, or that got no answer, holds nothing: the Sentry USB itself refuses
 * a change made on an old list.
 */
export const holds = (job, now) => !isHeat(job.verb) && !job.outcome
  && (UNDER_WAY.has(job.status) || (job.status === 'done' && job.read_back !== false && now - (job.ended_ms ?? job.sent_ms) < 30_000));

/** Whether the list shows what a command asked for. */
export function shows(job, items) {
  const it = items.find((x) => x.id === job.item);
  if (job.verb === 'sched-delete') return !it;
  // (an add that ended without its id: one like it that is newer than the list it was made on)
  if (job.verb === 'sched-add' && !job.item && job.args) return items.some((x) => x.type === job.type && (job.base == null || x.ver > job.base) && sameFields(x.type, x, job.args));
  if (!it) return false;
  return job.verb === 'sched-add' || !job.args || sameFields(it.type, it, job.args);
}

/**
 * A command's outcome once the list (d) has caught up with it (S.4): 'saved', 'changed_again', 'not_seen',
 * 'cleared' (no answer came, and the list now tells what is true), 'not_there' (it may have happened, and a newer list
 * does not show it), or null while it is open. now: the server's clock.
 * job: { verb, item, type, args, base, status, code, msg, ver, read_back, at_ms, sent_ms, ended_ms, deadline_ms }.
 */
export function outcome(job, d, now) {
  const items = d.items || [];
  if (mayHave(job) && !isHeat(job.verb) && job.args) {
    // (a schedule of the car: the list tells only once the car was read again)
    const told = isCar(job.type || typeOfId(job.item)) ? d.car_read?.as_of_ms : d.recv_ms;
    return told > (job.ended_ms ?? Infinity) ? shows(job, items) ? 'saved' : 'not_there' : null;
  }
  if (isHeat(job.verb) || isFailed(job)) return null;
  if (job.status === 'unknown') return d.recv_ms > (job.deadline_ms ?? job.sent_ms) ? 'cleared' : null;
  if (job.status !== 'done') return null;
  if (job.read_back === false) {
    if (job.at_ms != null && d.car_read?.ok_ms > job.at_ms) return shows(job, items) ? 'saved' : 'changed_again';
    return now - job.sent_ms > 30 * 60_000 ? 'not_seen' : null;
  }
  if (job.ver == null ? !shows(job, items) : !(d.ver >= job.ver)) return null;
  return shows(job, items) ? 'saved' : 'changed_again';
}

/** What to say about a command: { tone: 'busy' | 'ok' | 'warn' | 'bad', text }. */
export function jobText(job, { asleep = false } = {}) {
  const car = isCar(job.type || typeOfId(job.item));
  const waiting = job.waiting ? { tone: 'busy', text: 'Waiting for the command before it…' } : { tone: job.slow ? 'warn' : 'busy', text: job.slow ? 'The Sentry USB hasn\'t answered yet.' : isHeat(job.verb) ? 'Sent to the Sentry USB…' : 'Saving…' };
  if (job.status === 'sending') return { tone: 'busy', text: 'Sending…' };
  if (job.status === 'unknown') return { tone: 'warn', text: isHeat(job.verb) ? 'No answer in time. It may have happened: look at what the warm-up does.' : 'No answer in time. It may have been saved: the next list from the Sentry USB shows it. The same change can be sent again after two minutes.' };
  // (the answer was lost, not the change: it is not called a failure)
  if (isFailed(job) && job.code === 'network' && job.superseded) return { tone: 'warn', text: 'No answer from the server, and it was not sent again because you pressed another command after it. It may or may not have arrived: look at what the warm-up does.' };
  if (isFailed(job) && job.code === 'network') return { tone: 'warn', text: isHeat(job.verb) ? 'No answer from the server. It may have happened: look at what the warm-up does.' : REASON.network };
  if (mayHave(job) && job.outcome !== 'saved') {
    if (job.outcome === 'not_there') return { tone: 'bad', text: 'Not saved: the newest list does not show it.' };
    const why = piRestarted(job.msg) ? 'the Sentry USB restarted meanwhile' : 'the car did not reply';
    return { tone: 'warn', text: isHeat(job.verb) ? `We can't tell if it was done: ${why}. Look at what the warm-up does.` : `We can't tell if it was saved: ${why}. Look at the list once it is newer.` };
  }
  if (replaced(job)) return { tone: 'ok', text: job.verb === 'warmup-test-start' ? 'Not sent: you pressed Stop after it.' : 'Not sent: what you pressed after it took its place.' };
  if (isFailed(job) && job.outcome !== 'saved') {
    const why = reasonText(job.code, job);
    return { tone: 'bad', text: `${isHeat(job.verb) ? 'Not done' : 'Not saved'}. ${why}` };
  }
  if (isHeat(job.verb)) {
    const stop = job.verb === 'warmup-test-stop';
    if (job.status === 'queued') return waiting;
    if (job.status === 'accepted') return { tone: 'busy', text: asleep && !stop ? 'The Sentry USB is waking the car…' : 'The Sentry USB is sending it to the car…' };
    // (nothing was sent for this press: what the one before it did is of then)
    if ((job.earlier_ms != null || job.either) && job.code !== 'already') return { tone: 'warn', text: stop ? 'The car accepted the stop then.' : 'The car accepted it then.' };
    if (job.code === 'already') return { tone: 'ok', text: stop ? 'No change: the warm-up was not heating.' : 'No change: it is heating already.' };
    return { tone: 'ok', text: stop ? 'The car accepted the stop.' : 'The car accepted it. Heating starts now.' };
  }
  if (job.outcome === 'saved') return { tone: 'ok', text: car ? 'Saved. It is in the car.' : 'Saved. It is on the Sentry USB.' };
  if (job.outcome === 'changed_again') return { tone: 'warn', text: 'Changed again on the Sentry USB or in the car after your edit. The list shows how it is now.' };
  if (job.outcome === 'not_seen') return { tone: 'warn', text: 'Not seen in the car\'s list yet. Check the car or the Tesla app.' };
  if (job.status === 'queued') return waiting;
  if (job.status === 'accepted') return { tone: 'busy', text: car ? asleep ? 'Saving… The Sentry USB is waking the car first.' : 'Saving in the car…' : 'Saving…' };
  if (job.read_back === false) return { tone: 'warn', text: 'Sent to the car. The list shows it once the Sentry USB has read the car again.' };
  return { tone: 'busy', text: `Saved ${car ? 'in the car' : 'on the Sentry USB'}, waiting for the updated list.` };
}

/** What a command is called while it is under way: 'Delete "Home"'. */
export function jobTitle(job) {
  if (job.verb === 'warmup-test-start') return 'Start heating';
  if (job.verb === 'warmup-test-stop') return 'Stop heating';
  if (job.verb === 'warmup-set') return 'Battery warm-up settings';
  const type = job.type || typeOfId(job.item);
  const what = job.name ? `"${job.name}"` : KINDS[type]?.one || 'schedule';
  return `${{ 'sched-add': 'New', 'sched-delete': 'Delete' }[job.verb] || 'Change'} ${what}`;
}

/* ------------------------------------------------------------------ recent changes */

/**
 * What changed in one schedule, in a few words: 'turned off, Start 1:00 AM (was 12:30 AM)'. x: { was, now (the fields that
 * changed, with their values; null: not set), moved (another place) } of the server; '' when it says nothing.
 */
function changeWords(type, x, how) {
  const rows = wordsOf(type, how), out = [], now = x?.now || {}, was = x?.was || {};
  for (const k of FIELDS[type] || []) {
    if (!(k in now) || !rows[k]) continue;
    if (k === 'enabled' || k === 'on') out.unshift(now[k] ? 'turned on' : 'turned off');
    else if (k === 'one_time') out.push(now[k] ? 'runs once now' : 'runs every week now');
    else if (k === 'name') out.push(was[k] ? `was named "${was[k]}"` : 'got a name');
    else out.push(`${rows[k][0]} ${rows[k][1](now[k])}${k in was ? ` (was ${rows[k][1](was[k])})` : ''}`.replace(/Not set|None/g, (w) => w.toLowerCase()));
  }
  if (x?.moved) out.push('another place');
  return out.length > 4 ? `${out.slice(0, 3).join(', ')} and ${out.length - 3} more` : out.join(', ');
}

/**
 * One version of the list as sentences: ['Changed "Home" (charge schedule): turned off']. names: id -> name, for what is
 * still there. how: { clock, unit }. v.details (id -> { was, now, moved, at }, newer servers only) tells what changed,
 * and by `at` (its times) which one it is when it has no name.
 */
export function changeLines(v, names = new Map(), how = { clock: minToField, unit: 'c' }) {
  const told = (id) => v.details?.[id];
  const one = (id) => {
    const type = typeOfId(id), k = KINDS[type], n = names.get(id);
    if (!k) return 'a schedule';
    if (!FIXED[type] && n) return `"${n}" (${k.one})`;
    const at = told(id)?.at, when = at && !FIXED[type] ? whenText({ type, ...at }, how.clock).split(' · ')[0] : '';
    return when ? `${k.a} (${when.charAt(0).toLowerCase()}${when.slice(1)})` : k.a;
  };
  if (v.first) return ['The first list from the Sentry USB'];
  const out = [];
  for (const [key, word] of [['added', 'Added'], ['changed', 'Changed'], ['removed', 'Deleted']]) {
    const ids = v[key] || [], type = ids.length === 1 && key === 'changed' ? typeOfId(ids[0]) : null;
    const what = type ? changeWords(type, told(ids[0]), how) : '';
    if (ids.length) out.push(`${word} ${ids.slice(0, 3).map(one).join(', ')}${ids.length > 3 ? ` and ${ids.length - 3} more` : ''}${what ? `: ${what}` : ''}`);
  }
  return out.length ? out : ['The list\'s own settings changed'];
}
