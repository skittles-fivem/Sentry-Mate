// The Schedules page's fields and dialogs (docs/car-control.md, S.6): the days, a temperature in the person's unit (kept
// exactly while nobody touches it), a place, a whole schedule, and a change that met another one. They hold values and
// ask; sending is the page's (pages/schedules.js).

import * as api from '../shared/api.js';
import { h, replace } from '../shared/dom.js';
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
 * The value is { lat, lon } in micro-degrees, or nulls.
 */
function placeField({ ctx, places, here, lat, lon }) {
  const micro = (x) => Math.round(x * 1e6);
  const opts = [];
  const at = lat == null ? null : M.placeAt(places, lat, lon);
  if (lat != null) opts.push(['keep', at ? `${at.name} (as it is now)` : 'Other location (as it is now)', { lat, lon }]);
  if (here) opts.push(['here', M.hereText(here), { lat: micro(here.lat), lon: micro(here.lon) }]);
  for (const p of places) if (p !== at) opts.push([`p-${p.id}`, p.name, { lat: micro(p.lat), lon: micro(p.lon) }]);
  opts.push(['pin', 'A point on the map…', null]);
  const f = field({ name: 'lat', label: 'Where', type: 'select', value: opts[0][0], options: opts.map(([v, t]) => [v, t]),
    hint: 'The car follows this schedule only when it is parked there.' });
  const num = (name, label, v) => field({ name, label, value: v, attrs: { inputmode: 'text', autocomplete: 'off' } });
  const start = opts[0][2];   // (null: nothing is known to start from, so no point is chosen yet)
  const fLat = num('pin_lat', 'Latitude', ''), fLon = num('pin_lon', 'Longitude', '');
  const mapEl = h('div', { class: 'map sc-map' });
  const pinBox = h('div', { class: 'sc-pin', hidden: true }, mapEl, h('p', { class: 'form-hint' }, 'Press the map, or drag the point, to choose the place.'),
    h('div', { class: 'sc-two' }, fLat.el, fLon.el));
  f.el.append(pinBox);
  const deg = (x, max) => { const s = x.input.value.trim().replace(',', '.').replace('−', '-'); const n = /^-?\d+(\.\d+)?$/.test(s) ? Number(s) : NaN; return Math.abs(n) <= max ? micro(n) : null; };
  const picked = () => opts.find(([v]) => v === f.input.value);
  f.value = () => (f.input.value === 'pin' ? { lat: deg(fLat, 90), lon: deg(fLon, 180) } : { ...picked()[2] });
  let map = null, mark = null;
  function point(a, o) {
    if (!map) return;
    if (mark) { mark.setLngLat([o, a]); return; }
    mark = new map.ml.Marker({ element: h('div', { class: 'sc-handle' }), draggable: true }).setLngLat([o, a]).addTo(map.map);
    mark.on('dragend', () => { const p = mark.getLngLat(); put(p.lat, p.lng); });
  }
  const put = (a, o) => { fLat.input.value = a.toFixed(6); fLon.input.value = o.toFixed(6); point(a, o); f.setError(null); };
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
    return [name(), placeField({ ...o, lat: d.lat, lon: d.lon }), timeField({ name: 'start', label: 'Start charging at', value: d.start, hint: `${car} Leave it empty to start when plugged in.` }),
      timeField({ name: 'end', label: 'Stop charging at', value: d.end, hint: `${car} Leave it empty to charge until the limit.` }), daysField({ value: d.days }),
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
  const once = check('one_time', 'Run once', 'Runs once, at the next start on any day, then turns itself off.');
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
  return d;
}

/**
 * The dialog of one schedule. opts: ctx, type, draft (its values), isNew, unit, places, here, piTime (the hint under a
 * Pi time), save(args) (sends it; throws an ApiError the dialog shows), confirmOff() (asks before it is turned off).
 * Resolves with what save() gave, or null.
 */
export async function itemDialog(opts) {
  const { type, draft, isNew } = opts, K = M.KINDS[type];
  let out = null;
  const fields = itemFields(type, draft, opts);
  const f = form({
    fields, submit: isNew ? 'Add' : 'Save', cls: 'sc-form',
    secondary: h('button', { class: 'btn', type: 'button', onclick: (e) => { const dlg = e.currentTarget.closest('dialog'); if (!dlg.hasAttribute('data-busy')) dlg.close(); } }, 'Cancel'),
    onSubmit: async () => {
      const times = fields.find((x) => x.half), half = times && !times.fold.hidden ? times.half() : null;
      if (half) {
        times.fold.setAttribute('open', '');
        times.setError(`${M.LONG[half.bit]}’s start is not a whole time. Finish it, or clear it.`);
        half.input.focus();
        return;
      }
      const { args, errors } = M.argsOf(type, draftFrom(fields), opts.unit);
      if (Object.keys(errors).length) {
        if (errors.times || errors.target_dc || errors.start_below_dc) fields.find((x) => x.fold)?.fold.setAttribute('open', '');
        f.setErrors(errors);
        fields.find((x) => errors[x.path])?.input.focus();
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
  await openDialog({ title: `${isNew ? 'New' : 'Change'} ${K.one}`, body: f.el, actions: [], cls: 'sc-dialog' });
  fields.find((x) => x.map)?.map.remove();
  return out;
}

/* ------------------------------------------------------------------ a change that met another */

/**
 * A change was not applied because the schedule is another one now. rows: [[field, now, yours]] (differences()).
 * Resolves 'apply' (the change again, on the schedule as it is now), 'edit' (open it with the change in it) or null.
 */
export function conflictDialog({ name, rows, verb, deleted }) {
  if (deleted) {
    return openDialog({ title: 'This schedule is gone', body: h('p', null, 'This schedule was deleted on the Sentry USB or in the car.'), actions: [{ label: 'Close', value: null, kind: 'primary', focus: true }] });
  }
  const intro = h('p', null, `This changed on the Sentry USB or in the car since you opened it. Your change was not applied.`);
  if (verb === 'sched-delete') {
    return openDialog({ title: `"${name}" changed`, body: h('div', { class: 'stack' }, intro, h('p', null, 'The page now shows it as it is. Delete it all the same?')),
      actions: [{ label: 'Keep it', value: null, focus: true }, { label: 'Delete it', value: 'apply', kind: 'danger' }] });
  }
  const table = rows.length ? h('table', { class: 'sc-diff' },
    h('thead', null, h('tr', null, h('th', { scope: 'col' }, ''), h('th', { scope: 'col' }, 'Now'), h('th', { scope: 'col' }, 'Your change'))),
    h('tbody', null, rows.map(([k, a, b]) => h('tr', null, h('th', { scope: 'row' }, k), h('td', null, a), h('td', null, b))))) : h('p', null, 'It already is the way you wanted it.');
  return openDialog({ title: `"${name}" changed`, wide: true, cls: 'sc-dialog sc-conflict', body: h('div', { class: 'stack' }, intro, table),
    actions: rows.length ? [{ label: 'Keep it as it is now', value: null }, { label: 'Edit my change', value: 'edit' }, { label: 'Apply my change again', value: 'apply', kind: 'primary', focus: true }]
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
