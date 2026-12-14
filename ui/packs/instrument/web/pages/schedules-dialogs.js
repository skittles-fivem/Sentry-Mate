// The Schedules page's fields and dialogs (docs/car-control.md, S.6): the days, a temperature in the person's unit (kept
// exactly while nobody touches it), a place, a whole schedule, and a change that met another one. They hold values and
// ask; sending is the page's (pages/schedules.js).

import * as api from '../shared/api.js';
import { h, replace } from '../shared/dom.js';
import { format } from '../shared/units.js';
import { createMap, mapFallback } from '../core/map.js';
import { dialogBusy, openDialog } from '../core/dialog.js';
import { field, form } from '../core/form.js';
import { icon } from '../core/icons.js';
import { commandSender } from '../shared/carcommands.js';
import * as M from './schedules-math.js';

const SHORT = ['Su', 'Mo', 'Tu', 'We', 'Th', 'Fr', 'Sa'];

/* ------------------------------------------------------------------ fields */

// a field made of several controls, with the shape form() wants (core/form.js field())
function group({ name, label, hint = null, body, first, read, set = () => {} }) {
  const id = `g-${name}-${Math.random().toString(36).slice(2, 7)}`;
  const err = h('p', { class: 'form-error', id: `${id}-err`, hidden: true });
  const el = h('div', { class: 'form-row', role: 'group', 'aria-labelledby': id, 'aria-describedby': `${id}-err` },
    h('span', { class: 'form-label', id }, label), body, hint ? h('p', { class: 'form-hint' }, hint) : null, err);
  return {
    el, input: first, name, path: name, value: read, set,
    setError(text) {
      err.hidden = !text;
      if (text) { replace(err, icon('warn'), text); first.setAttribute('aria-invalid', 'true'); } else { err.replaceChildren(); first.removeAttribute('aria-invalid'); }
    },
    error: () => (err.hidden ? null : err.textContent), reset() {},
  };
}

/** The days of the week as seven buttons, with the usual choices beside them. The value is the bitmask. */
export function daysField({ name = 'days', label = 'Days', value = 127, hint = null, onChange = () => {} } = {}) {
  let days = value || 0;
  const btns = M.WEEK.map((bit) => h('button', { class: 'seg-btn sc-day', type: 'button', 'aria-label': M.LONG[bit], onclick: () => put(days ^ (1 << bit)) }, SHORT[bit]));
  const quick = [['Every day', 127], ['Weekdays', 62], ['Weekends', 65]].map(([t, v]) => h('button', { class: 'btn btn--ghost btn--sm', type: 'button', onclick: () => put(v) }, t));
  const paint = () => btns.forEach((b, i) => b.setAttribute('aria-pressed', String(M.hasDay(days, M.WEEK[i]))));
  const f = group({ name, label, hint, first: btns[0], read: () => days, set: (v) => { days = v || 0; paint(); },
    body: h('div', { class: 'sc-days' }, h('div', { class: 'seg' }, btns), h('div', { class: 'sc-days-quick' }, quick)) });
  function put(v) { days = v; paint(); f.setError(null); onChange(days); }
  paint();
  return f;
}

/** A temperature typed in the person's unit. While it is not touched its value stays the one it was given. */
export function tempField({ name, label, value, unit, hint = null }) {
  let given = value;
  const u = unit === 'f' ? '°F' : '°C';
  const f = field({ name, label: `${label} (${u})`, value: M.dcToField(value, unit), hint, attrs: { inputmode: unit === 'f' ? 'numeric' : 'decimal', autocomplete: 'off', class: 'input sc-temp' } });
  let shown = f.input.value;
  f.value = () => (f.input.value === shown ? given : M.fieldToDc(f.input.value, unit));
  f.set = (v) => { given = v; f.input.value = shown = M.dcToField(v, unit); };
  return f;
}

export function timeField({ name, label, value, hint = null }) {
  const f = field({ name, label, type: 'time', value: M.minToField(value), hint });
  f.value = () => M.fieldToMin(f.input.value);
  f.set = (v) => { f.input.value = M.minToField(v); };
  return f;
}

export function choiceField({ name, label, value, options, hint = null, onChange = () => {} }) {
  let v = value;
  const btns = options.map(([k, t]) => h('button', { class: 'seg-btn', type: 'button', onclick: () => { v = k; paint(); f.setError(null); onChange(v); } }, t));
  const paint = () => btns.forEach((b, i) => b.setAttribute('aria-pressed', String(options[i][0] === v)));
  const f = group({ name, label, hint, first: btns[0], read: () => v, set: (x) => { v = x; paint(); }, body: h('div', { class: 'seg sc-choice' }, btns) });
  paint();
  return f;
}

/**
 * Where a car's schedule applies: where the car is now, a saved place, where it is set already, or a point on the map.
 * The value is { lat, lon } in micro-degrees, or nulls. A new schedule (isNew) has no place yet: the one given is only
 * what the list starts with.
 */
function placeField({ ctx, places, here, lat, lon, isNew = false }) {
  const micro = (x) => Math.round(x * 1e6);
  const opts = [];
  const at = lat == null || isNew ? null : M.placeAt(places, lat, lon);
  if (here) opts.push(['here', M.hereText(here), { lat: micro(here.lat), lon: micro(here.lon) }]);
  for (const { place: p, label } of M.placeList(places, here, (m) => format(m / 1000, 'distance'))) if (p !== at) opts.push([`p-${p.id}`, label, { lat: micro(p.lat), lon: micro(p.lon) }]);
  opts.push(['pin', 'A point on the map…', null]);
  let first = isNew && lat != null ? [...opts].reverse().find(([, , p]) => p && p.lat === lat && p.lon === lon) : null;
  // (the place it has; or, for a new one that is filled in once more, a point that was chosen before)
  if (lat != null && !first) opts.unshift(first = ['keep', isNew ? 'The point you chose' : at ? `${at.name} (as it is now)` : 'Other location (as it is now)', { lat, lon }]);
  first ||= opts[0];
  const f = field({ name: 'lat', label: 'Where', type: 'select', value: first[0], options: opts.map(([v, t]) => [v, t]),
    hint: 'The car follows this schedule only when it is parked there.' });
  const num = (name, label, v) => field({ name, label, value: v, attrs: { inputmode: 'text', autocomplete: 'off' } });
  const start = first[2];   // (null: nothing is known to start from, so no point is chosen yet)
  const fLat = num('pin_lat', 'Latitude', ''), fLon = num('pin_lon', 'Longitude', '');
  const mapEl = h('div', { class: 'map sc-map' });
  const pinBox = h('div', { class: 'sc-pin', hidden: true }, mapEl, h('p', { class: 'form-hint' }, 'Press the map, or drag the point, to choose the place.'),
    h('div', { class: 'sc-two' }, fLat.el, fLon.el));
  f.el.append(pinBox);
  const deg = (x, max) => M.degrees(x.input.value, max);
  const picked = () => opts.find(([v]) => v === f.input.value);
  f.value = () => (f.input.value === 'pin' ? { lat: deg(fLat, 90), lon: deg(fLon, 180) } : { ...picked()[2] });
  /** What is wrong with a typed point, said at its field; gives that field, or null (nothing typed at all: the list says it). */
  f.wrong = () => {
    if (f.input.value !== 'pin' || (!fLat.input.value.trim() && !fLon.input.value.trim())) return null;
    const bad = [[fLat, 90, 'Use a latitude from -90 to 90, for example 37.7749.'], [fLon, 180, 'Use a longitude from -180 to 180, for example -122.4194.']].filter(([x, max, t]) => { const no = deg(x, max) == null; x.setError(no ? t : null); return no; });
    return bad[0]?.[0] || null;
  };
  let map = null, mark = null;
  function point(a, o) {
    if (!map) return;
    if (mark) { mark.setLngLat([o, a]); return; }
    mark = new map.ml.Marker({ element: h('div', { class: 'sc-handle' }), draggable: true }).setLngLat([o, a]).addTo(map.map);
    mark.on('dragend', () => { const p = mark.getLngLat(); put(p.lat, p.lng); });
  }
  const put = (a, o) => { fLat.input.value = a.toFixed(6); fLon.input.value = o.toFixed(6); point(a, o); for (const x of [f, fLat, fLon]) x.setError(null); };
  async function buildMap() {
    if (!mapEl.isConnected) return;
    const a = start ? start.lat / 1e6 : 0, o = start ? start.lon / 1e6 : 0;
    if (start) put(a, o);
    let m = null;
    try { m = await createMap(mapEl, ctx, { center: [o, a], zoom: start ? 15 : 2 }); } catch { m = null; }
    if (!mapEl.isConnected) { m?.map.remove(); return; }   // closed meanwhile
    if (!m) { replace(mapEl, mapFallback('The map could not be drawn here. Type the latitude and longitude instead.')); return; }
    map = m;
    const typed = () => { const p = f.value(); if (f.input.value !== 'pin' || p.lat == null || p.lon == null) return false; point(p.lat / 1e6, p.lon / 1e6); return [p.lon / 1e6, p.lat / 1e6]; };
    typed();   // (the start, or what was typed while the map was drawn)
    m.map.on('click', (e) => put(e.lngLat.lat, e.lngLat.lng));
    for (const x of [fLat, fLon]) x.input.addEventListener('change', () => { const at = typed(); if (at) m.map.setCenter(at); });
    f.map = m.map;
  }
  let built = false;
  const picking = () => {
    const pin = f.input.value === 'pin';
    pinBox.hidden = !pin;
    // (drawn once the dialog stands: with nothing else to choose, the map is there from the start)
    if (pin && !built) { built = true; setTimeout(buildMap, 0); }
  };
  f.input.addEventListener('change', picking);
  picking();
  return f;
}

/** A line under a window's end that says it is on the next day, following the two times as they are typed. */
export function nextDayHint(start, end) {
  const line = h('p', { class: 'form-hint sc-nextday', role: 'status' });
  const paint = () => { const on = M.nextDay(start.value(), end.value()); line.hidden = !on; line.textContent = on ? 'This is on the next day.' : ''; };
  end.el.append(line);
  for (const x of [start, end]) x.input.addEventListener('input', paint);
  paint();
  return paint;
}

/** Other start times on some days: one time field a day, empty for the usual start. */
function timesField({ value, days }) {
  let on = days;
  const cells = M.WEEK.map((bit) => {
    const input = h('input', { class: 'input', type: 'time', 'aria-label': `${M.LONG[bit]}'s start`, value: M.minToField(value?.[M.DAYS[bit]] ?? null), oninput: () => f.setError(null) });
    return { bit, input, el: h('label', { class: 'sc-daytime' }, h('span', null, M.LONG[bit]), input) };
  });
  const paint = () => cells.forEach((c) => { c.input.disabled = !M.hasDay(on, c.bit); });
  const f = group({ name: 'times', label: 'Another start on some days', first: cells[0].input, hint: 'Leave a day empty to use the usual start.',
    body: h('div', { class: 'sc-daytimes' }, cells.map((c) => c.el)),
    read: () => Object.fromEntries(cells.filter((c) => !c.input.disabled && c.input.value).map((c) => [M.DAYS[c.bit], M.fieldToMin(c.input.value)])) });
  f.setDays = (d) => { on = d; paint(); };
  // (a time typed half gives the field no value at all: it must not pass for an empty one)
  cells[0].input.checkValidity = () => true;   // (form() would stop at the first day, in the browser's words, hidden or not)
  f.half = () => cells.find((c) => !c.input.disabled && c.input.validity?.badInput) || null;
  paint();
  const fold = h('details', { class: 'sc-fold', open: !!value && Object.keys(value).length > 0 }, h('summary', null, 'Different times on some days'), f.el);
  f.fold = fold;
  return f;
}

/* ------------------------------------------------------------------ a schedule */

// the fields of each kind, as form() takes them, and what they give
function itemFields(type, d, o) {
  const name = () => field({ name: 'name', label: 'Name', value: d.name ?? '', hint: 'Optional. Up to 40 characters.', attrs: { autocomplete: 'off' } });
  const on = (hint = null) => field({ name: 'enabled', label: 'Turned on', type: 'checkbox', value: d.enabled, hint });
  const check = (n, label, hint = null) => field({ name: n, label, type: 'checkbox', value: d[n], hint });
  const car = 'In the car\'s own time.';
  if (type === 'charge') {
    const start = timeField({ name: 'start', label: 'Start charging at', value: d.start, hint: `${car} Leave it empty to start when plugged in.` });
    const end = timeField({ name: 'end', label: 'Stop charging at', value: d.end, hint: `${car} Leave it empty to charge until the limit.` });
    nextDayHint(start, end);
    return [name(), placeField({ ...o, lat: d.lat, lon: d.lon }), start, end, daysField({ value: d.days, hint: 'The day it starts on.' }),
      check('one_time', 'Run once', 'The car turns the schedule off after it ran. With no day chosen it runs at the next start.'), on()];
  }
  if (type === 'precond') {
    return [name(), placeField({ ...o, lat: d.lat, lon: d.lon }), timeField({ name: 'precondition_time', label: 'Ready at', value: d.precondition_time, hint: `${car} The car starts early enough to be warm (or cool) by then.` }),
      daysField({ value: d.days }), check('one_time', 'Run once', 'The car turns the schedule off after it ran. With no day chosen it runs at the next such time.'), on()];
  }
  if (type === 'legacy_charge') return [timeField({ name: 'minutes', label: 'Start charging at', value: d.minutes, hint: car }), on('Turning this on turns off scheduled departure.')];
  if (type === 'legacy_departure') {
    return [timeField({ name: 'minutes', label: 'Ready to leave at', value: d.minutes, hint: car }),
      field({ name: 'precond', label: 'Warm or cool the car before', type: 'select', value: d.precond, options: M.MODES }),
      field({ name: 'off_peak', label: 'Charge at cheaper (off-peak) hours', type: 'select', value: d.off_peak, options: M.MODES }),
      timeField({ name: 'off_peak_end', label: 'Cheaper hours end at', value: d.off_peak_end, hint: car }), on('Turning this on turns off scheduled charging.')];
  }
  const times = timesField({ value: d.times, days: d.days });
  const days = daysField({ value: d.days, onChange: times.setDays });
  const once = check('one_time', 'Run once', 'Runs once, at the next start on any day, then turns itself off. Every day uses the start above.');
  const max = field({ name: 'max_minutes', label: 'Heat for at most (minutes)', value: d.max_minutes ?? '', hint: '5 to 120. Leave it empty to heat until the car finishes by itself (2 hours at most).', attrs: { inputmode: 'numeric', autocomplete: 'off' } });
  max.value = () => { const s = max.input.value.trim(); return !s ? null : /^\d+$/.test(s) ? Number(s) : NaN; };
  const below = tempField({ name: 'start_below_dc', label: 'Only start below', value: d.start_below_dc, unit: o.unit, hint: 'Optional: skip the run when the battery is warmer than this. The Sentry USB needs its Sentry Mate connection for it, which tells it the battery\'s temperature.' });
  const target = tempField({ name: 'target_dc', label: 'Heat to', value: d.target_dc, unit: o.unit, hint: 'Optional: stop once the coldest part of the battery is this warm. It needs the same connection.' });
  const again = () => { days.el.hidden = times.fold.hidden = once.input.checked; };
  once.input.addEventListener('change', again);
  again();
  return [name(), timeField({ name: 'start', label: 'Start at', value: d.start, hint: o.piTime }), once, days, times, max, below, target, on()];
}

/** What the fields hold, as a draft (schedules-math.js). */
function draftFrom(fields) {
  const d = {};
  for (const f of fields) { if (f.name === 'lat') Object.assign(d, f.value()); else d[f.name] = f.value(); }
  // (times on some days are not shown for a run that happens once, so none go with it)
  if (d.one_time && 'times' in d) d.times = null;
  return d;
}

/**
 * Asks before a dialog with something typed in it is closed: Escape, its x, and its Cancel (ask(), given back). dirty():
 * whether there is anything to lose. Closing it from here (a save, the page being left) asks nothing.
 */
function guardClose(dlg, dirty) {
  let asking = false;
  const ask = async () => {
    if (asking || dlg.hasAttribute('data-busy')) return;
    if (!dirty()) { dlg.close(); return; }
    asking = true;
    const yes = await openDialog({ title: 'Close without saving?', body: h('p', null, 'What you entered here is lost.'),
      actions: [{ label: 'Keep editing', value: false, focus: true }, { label: 'Close without saving', value: true, kind: 'danger' }] });
    asking = false;
    if (yes === true && dlg.isConnected) dlg.close();
  };
  dlg.addEventListener('keydown', (e) => { if (e.key === 'Escape' && !e.defaultPrevented && dirty()) { e.preventDefault(); ask(); } });
  dlg.addEventListener('cancel', (e) => { if (e.target === dlg && !dlg.hasAttribute('data-busy') && dirty()) { e.preventDefault(); ask(); } });
  dlg.querySelector('.dialog-head button')?.addEventListener('click', (e) => { e.stopImmediatePropagation(); ask(); }, true);
  return ask;
}

/**
 * The dialog of one schedule. opts: ctx, type, draft (its values), isNew, unit, places, here, piTime (the hint under a
 * Pi time), typed (the draft is a change that is not saved yet), check (press Save at once: it says what does not fit), save(args) (sends it; throws an ApiError the dialog shows), confirmOff() (asks before it is turned off).
 * Resolves with what save() gave, or null.
 */
export async function itemDialog(opts) {
  const { type, draft, isNew } = opts, K = M.KINDS[type];
  let out = null, ask = null;
  const fields = itemFields(type, draft, opts);
  const f = form({
    fields, submit: isNew ? 'Add' : 'Save', cls: 'sc-form',
    onSubmit: async () => {
      const times = fields.find((x) => x.half), half = times && !times.fold.hidden ? times.half() : null;
      if (half) {
        times.fold.setAttribute('open', '');
        times.setError(`${M.LONG[half.bit]}’s start is not a whole time. Finish it, or clear it.`);
        half.input.focus();
        return;
      }
      const { args, errors } = M.argsOf(type, draftFrom(fields), opts.unit);
      const wrong = fields.find((x) => x.wrong)?.wrong();
      if (wrong) delete errors.lat;   // (said at the latitude or the longitude)
      if (wrong || Object.keys(errors).length) {
        if (errors.times || errors.target_dc || errors.start_below_dc) fields.find((x) => x.fold)?.fold.setAttribute('open', '');
        f.setErrors(errors);
        (fields.find((x) => errors[x.path]) || wrong)?.input.focus();
        return;
      }
      if (!isNew && draft.enabled && !args.enabled && !(await opts.confirmOff())) return;
      out = await opts.save(args);
      dialogBusy(f.el, false);
      f.el.closest('dialog').close();
    },
  });
  // the other times stand in their fold (form() put them on their own)
  for (const x of fields) if (x.fold) { x.el.replaceWith(x.fold); x.fold.append(x.el); }
  // Cancel stands before the button that saves, as in every question (and Enter in a field still saves)
  f.el.querySelector('.form-actions').prepend(h('button', { class: 'btn', type: 'button', onclick: () => ask() }, 'Cancel'));
  const now = () => JSON.stringify(fields.map((x) => (x.name === 'lat' ? [x.input.value, x.value()] : x.name === 'times' && x.half() ? 'half' : x.value() ?? null))), opened = now();
  const closed = openDialog({ title: `${isNew ? 'New' : 'Change'} ${K.one}`, body: f.el, actions: [], cls: 'sc-dialog' });
  ask = guardClose(f.el.closest('dialog'), () => !!opts.typed || now() !== opened);
  if (opts.check) f.el.requestSubmit();   // (what does not fit is said at once)
  await closed;
  fields.find((x) => x.map)?.map.remove();
  return out;
}

/* ------------------------------------------------------------------ a change that met another */

/**
 * A change was not applied because the schedule is another one now. rows: [[field, now, yours]] (differences()). sure:
 * the rows are what this person changed, and nothing else; without it (a change sent from elsewhere, or before this page
 * was loaded) they may hold fields nobody touched, so they are not sent again at one press. fields: the change has a form
 * to open again.
 * Resolves 'apply' (the change again, on the schedule as it is now), 'edit' (open it with the change in it) or null.
 */
export function conflictDialog({ name, rows, verb, deleted, sure = true, fields = true }) {
  if (deleted) {
    return openDialog({ title: 'This schedule is gone', body: h('p', null, 'This schedule was deleted on the Sentry USB or in the car.'), actions: [{ label: 'Close', value: null, kind: 'primary', focus: true }] });
  }
  const intro = h('p', null, `This changed on the Sentry USB or in the car since you opened it. Your change was not applied.`);
  if (verb === 'sched-delete') {
    return openDialog({ title: `"${name}" changed`, body: h('div', { class: 'stack' }, intro, h('p', null, 'The page now shows it as it is. Delete it all the same?')),
      actions: [{ label: 'Keep it', value: null, focus: true }, { label: 'Delete it', value: 'apply', kind: 'danger' }] });
  }
  const table = rows.length ? h('table', { class: 'sc-diff' },
    h('thead', null, h('tr', null, h('th', { scope: 'col' }, ''), h('th', { scope: 'col' }, 'Now'), h('th', { scope: 'col' }, sure ? 'Your change' : 'What was sent'))),
    h('tbody', null, rows.map(([k, a, b]) => h('tr', null, h('th', { scope: 'row' }, k), h('td', null, a), h('td', null, b))))) : h('p', null, 'It already is the way you wanted it.');
  return openDialog({ title: `"${name}" changed`, wide: true, cls: 'sc-dialog sc-conflict', body: h('div', { class: 'stack' }, intro, table, rows.length && sure ? h('p', null, 'Everything else stays as it is now.') : null),
    actions: rows.length ? [{ label: 'Keep it as it is now', value: null, focus: !sure }, ...(!fields ? [] : [sure ? { label: 'Edit my change', value: 'edit' } : { label: 'Open what was sent', value: 'edit', kind: 'primary' }]),
      ...(sure ? [{ label: 'Apply my change again', value: 'apply', kind: 'primary', focus: true }] : [])]
      : [{ label: 'Close', value: null, kind: 'primary', focus: true }] });
}

/* ------------------------------------------------------------------ sending */

/** A new Idempotency-Key: one for each thing a person does (crypto.randomUUID is missing on plain http). */
export function newKey() {
  return Array.from(crypto.getRandomValues(new Uint8Array(16)), (b) => b.toString(16).padStart(2, '0')).join('');
}

/**
 * Sends the schedules' commands (not with the page's own client: one under way ends by itself when the page is left).
 * Without an answer the same key goes out once more, and again when the person sends the same thing again, so what
 * arrived after all is not done twice (shared/carcommands.js commandSender()).
 */
export const commands = commandSender({ post: (...a) => api.post(...a), newKey, now: () => api.now() });
