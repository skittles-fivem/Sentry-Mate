// Car overview, the Vehicle info panel (#vehicle-info): everything the server knows of the car's build
// (GET /cars/{car} `vehicle`). A row shows the label, the value and Change; where the fact came from (the car's CAN
// configuration, the VIN, the Tesla API, the owner, an import), how sure it is and the evidence are in the row's
// hover title, the info toggle (touch screens) and the Change dialog. A low-confidence value is muted with a faint ?. Two inputs that disagree are listed; a fact nothing says
// is "unknown", never guessed. An admin can type a value over any fact the server takes from the owner
// (PATCH /cars/{car} { version, config: { key: value } }; null forgets the typed value). Wheels is picked from the
// common factory wheels of the car's model and year (`vehicle.wheel_choices`), or typed under Other with its own
// size; one PATCH saves the wheel and its size, and the Wheel size row then follows the wheel (no Change of its own).

import { h, replace } from '../shared/dom.js';
import { format, convert, toMetric, unitLabel } from '../shared/units.js';
import { formatNumber } from '../shared/i18n.js';
import { icon } from '../core/icons.js';
import { panel, tag } from '../core/page.js';
import { field, form } from '../core/form.js';
import { openDialog } from '../core/dialog.js';
import { flash } from '../core/flash.js';
import { buildUrl } from '../shared/state.js';
import { formatDate } from '../shared/time.js';

const enc = encodeURIComponent;

// where a fact came from: [short word, the whole line]
export const FACT_SOURCE = {
  can: ['CAN', 'The car\'s own configuration, read from its CAN bus (SMO)'],
  vin: ['VIN', 'The VIN prefix, through Tesla\'s and the EPA\'s tables'],
  tesla_api: ['Tesla API', 'Tesla\'s own vehicle configuration, from the Tesla API'],
  owner: ['Owner', 'Typed by an admin here'],
  teslamate: ['Import', 'The car row of a TeslaMate import'],
  teslafi: ['Import', 'A TeslaFi import'],
};
const CONFIDENCE = {
  high: ['high', 'live', 'Tesla\'s filing or service manual, the EPA\'s data, the car\'s own configuration, or the owner'],
  medium: ['medium', 'plain', 'Several sources agree'],
  low: ['low', 'warm', 'One source only: worth checking'],
};

const yesNo = (v) => (v ? 'Yes' : 'No');
const kwh = (v) => (v == null ? null : v.min === v.max ? format(v.min, 'energy') : `${format(v.min, 'energy')} to ${format(v.max, 'energy')}`);
let regions = null;
const country = (c) => { try { regions ||= new Intl.DisplayNames(undefined, { type: 'region' }); return `${regions.of(c)} (${c})`; } catch { return c; } };

// [fact, label, words(value), edit] edit: { key, type: text|whole|number|select|distance, options, lo, hi }
const GROUPS = [
  ['Build', 'car', [
    ['model', 'Model', null, { key: 'model', type: 'text' }],
    ['model_year', 'Year', null, { key: 'model_year', type: 'whole', lo: 2008, hi: 2045 }],
    ['maker', 'Maker'],
    ['plant', 'Plant', null, { key: 'plant', type: 'text' }],
    ['built_in', 'Built in', country],
    ['platform', 'Platform', (v) => ({ legacy: 'Legacy (before the 2021 refresh)', refresh: 'Refresh (2021 on)' }[v] || v)],
    ['body', 'Body', null, { key: 'body', type: 'text' }],
    ['restraint', 'Restraints', null, { key: 'restraint', type: 'text' }],
    ['seats', 'Seats', (v) => formatNumber(v), { key: 'seats', type: 'whole', lo: 1, hi: 9 }],
  ]],
  ['Battery', 'battery', [
    ['chemistry', 'Chemistry', (v) => ({ lfp: 'LFP (iron phosphate)', nca_nmc: 'NCA / NMC (nickel)' }[v] || v), { key: 'chemistry', type: 'select', options: [['lfp', 'LFP (iron phosphate)'], ['nca_nmc', 'NCA / NMC (nickel)']] }],
    ['battery_type', 'Battery type (VIN)', null, { key: 'battery_type', type: 'text' }],
    ['pack', 'Pack'],
    ['pack_code', 'Pack code', null, { key: 'pack_kwh_code', type: 'text' }],
    ['nominal_kwh', 'Pack when new (full)', kwh, { key: 'nominal_kwh', type: 'number', lo: 5, hi: 300, unit: 'kWh', from: (v) => v?.min }],
    ['usable_kwh', 'Usable when new', kwh, { key: 'usable_kwh', type: 'number', lo: 5, hi: 300, unit: 'kWh', from: (v) => v?.min }],
    // the pack's own readings today: not build facts (a pack loses capacity with age)
    ['full_pack_now_kwh', 'Full pack today (BMS)', kwh],
    ['usable_now_kwh', 'Usable today (BMS)', kwh],
    ['epa_range_km', 'EPA range when new', (v) => format(v, 'distance'), { key: 'epa_range_km', type: 'distance' }],
  ]],
  ['Drive', 'steer', [
    ['trim', 'Trim', null, { key: 'trim', type: 'text' }],
    ['drive', 'Drive', null, { key: 'drivetrain', type: 'select', options: [['RWD', 'RWD'], ['AWD', 'AWD']] }],
    ['motors', 'Motors', (v) => formatNumber(v), { key: 'motors', type: 'whole', lo: 1, hi: 4 }],
    ['performance', 'Performance', yesNo, { key: 'performance_package', type: 'select', options: [['true', 'Yes'], ['false', 'No']], to: (v) => v === 'true', from: (v) => (v == null ? '' : String(v)) }],
  ]],
  ['Look', 'car', [
    ['paint', 'Paint', null, { key: 'paint', type: 'text' }],
    ['wheel', 'Wheels', null, { key: 'wheel', type: 'wheel' }],
    // follows the wheel picked (Change on Wheels; a size of its own only for a wheel typed under Other)
    ['wheel_in', 'Wheel size', (v) => `${formatNumber(v)} in`],
    ['roof', 'Roof', null, { key: 'roof', type: 'text' }],
    ['spoiler', 'Spoiler', null, { key: 'spoiler', type: 'text' }],
  ]],
  ['Market', 'globe', [
    ['steering', 'Steering', (v) => ({ left: 'Left-hand drive', right: 'Right-hand drive' }[v] || v), { key: 'right_hand_drive', type: 'select', options: [['false', 'Left-hand drive'], ['true', 'Right-hand drive']], to: (v) => v === 'true', from: (v) => (v == null ? '' : String(v === 'right')) }],
    ['region', 'Region', null, { key: 'map_region', type: 'text' }],
    ['supercharging_access', 'Supercharging', null, { key: 'supercharging_access', type: 'text' }],
  ]],
];
const LABEL = Object.fromEntries(GROUPS.flatMap(([, , rows]) => rows.map(([k, l]) => [k, l])));
const WORDS = Object.fromEntries(GROUPS.flatMap(([, , rows]) => rows.map(([k, , w]) => [k, w])));
const words = (k, v) => (v == null ? null : WORDS[k] ? WORDS[k](v) : typeof v === 'boolean' ? yesNo(v) : typeof v === 'object' ? JSON.stringify(v) : String(v));
// an input's value in a disagreement: the server says it as text there ("19", "true", "82 kWh"), so a number or a
// yes or no is read back before its row's own words
const said = (k, v) => {
  if (typeof v !== 'string' || k.endsWith('_kwh')) return String(v ?? '');
  const x = v === 'true' ? true : v === 'false' ? false : v.trim() !== '' && Number.isFinite(Number(v)) ? Number(v) : v;
  return words(k, x) || v;
};
// wheel names compared as the server does: letters and digits only, lower case
const wheelKey = (s) => String(s ?? '').toLowerCase().replace(/[^a-z0-9]/g, '');
const OTHER = '__other__';
// a wheel of the picker in words: "Uberturbine 21 in (Performance, this car's)": its name, its size, then what
// sets it apart
const wheelLabel = (c) => {
  const base = String(c.name).replace(new RegExp(`\\s*${c.wheel_in}$`), '');
  const marks = [
    c.performance === true ? 'Performance' : null,
    c.detected ? 'this car’s' : null,
    c.guess ? 'name not checked' : null,
  ].filter(Boolean);
  return `${base} ${formatNumber(c.wheel_in)} in${marks.length ? ` (${marks.join(', ')})` : ''}`;
};

// where a fact came from, how sure and the evidence, as sentences (the hover title, the info toggle, the dialog)
const howLines = (f, dis) => {
  if (!f || f.value == null) return ['Nothing says it.'];
  const conf = CONFIDENCE[f.confidence];
  return [
    f.source === 'owner' ? 'Typed by an admin here.' : `From ${FACT_SOURCE[f.source]?.[1]?.replace(/^The /, 'the ') || f.source || 'a source not known'}.`,
    conf ? `${conf[0][0].toUpperCase()}${conf[0].slice(1)} confidence: ${conf[2]}.` : null,
    f.note ? `${f.note.replace(/\.?$/, '.')}` : null,
    dis ? 'Two inputs disagree on it (see above).' : null,
  ].filter(Boolean);
};

/**
 * The panel. ctx: the car page's. Returns the panel element; it paints from ctx.car and reads the car again
 * after a change. onCar(car): the car as the server has it after a change made here (the page's own head names its
 * model, year and trim too).
 */
export function vehicleInfoPanel(ctx, { onCar = null } = {}) {
  const cid = ctx.car.id;
  let car = ctx.car;
  const body = h('div', { class: 'vi-body' });
  const el = panel({ title: 'Vehicle info', icon: 'car', cls: 'vi', id: 'vehicle-info',
    side: h('span', { class: 'vi-fw-links' },
      h('a', { class: 'panel-link', href: `${buildUrl('software', { car: cid })}#firmware` }, 'Car firmware', icon('chev-r', 'ico--sm')),
      h('a', { class: 'panel-link', href: `${buildUrl('software', { car: cid })}#firmware-history`, title: 'Every fingerprint each module has had, over time' }, 'Firmware history', icon('chev-r', 'ico--sm'))) }, body);

  function paint() {
    const v = car.vehicle || {};
    const dis = v.disagreements || [];
    const disOf = new Map(dis.map((d) => [d.field, d]));
    const unknownCodes = v.unknown_codes || [];
    // (the info buttons stand where there is no pointer to hover with: car.css .vi-info)
    const touch = !!document.documentElement.dataset.phone || matchMedia('(hover: none)').matches;
    replace(body,
      h('p', { class: 'note vi-intro' }, `How this car was built, as the server works it out. ${touch ? 'Press the info button beside a fact for its source' : 'Hover a fact for its source'}${ctx.admin ? '; Change types the right value' : ''}.`),
      dis.length ? h('div', { class: 'vi-alert', role: 'note' }, icon('warn', 'ico--sm'), h('div', null,
        h('b', null, dis.length === 1 ? 'Two inputs disagree. ' : `Inputs disagree on ${dis.length} facts. `),
        h('ul', { class: 'vi-dis-list' }, dis.map((d) => h('li', null, h('b', null, `${LABEL[d.field] || d.field}: `),
          (d.values || []).map((x, i) => [i ? ', ' : '', `${said(d.field, x.value)} (${FACT_SOURCE[x.source]?.[0] || x.source}${i === 0 ? ', shown' : ''})`])))))) : null,
      h('div', { class: 'vi-groups' }, GROUPS.map(([title, ic, rows]) => h('section', { class: 'vi-group', 'aria-label': title },
        h('h3', { class: 'vi-group-title' }, icon(ic, 'ico--sm'), title),
        h('dl', { class: 'vi-list' }, rows.map(([k, label, , edit]) => factRow(k, label, v[k], edit, disOf.get(k),
          k === 'wheel_in' && v.wheel_in_from_wheel && v.wheel_in?.value != null ? ' (from the wheel)' : null)))))),
      h('div', { class: 'vi-foot' },
        h('p', { class: 'vi-meta' }, h('span', { class: 'faint' }, 'VIN prefix '), h('span', { class: 'key-chip' }, v.vin_prefix || car.vin_prefix || '—'),
          v.year_kind === 'build_year' ? h('span', { class: 'faint' }, ' · the year is the calendar year built (Shanghai and Berlin cars)') : null),
        v.trim_candidates?.length ? h('p', { class: 'vi-meta' }, h('span', { class: 'faint' }, 'The trim can be one of: '), v.trim_candidates.join(', ')) : null,
        v.epa_name ? h('p', { class: 'vi-meta' }, h('span', { class: 'faint' }, 'EPA listing: '), v.epa_name) : null,
        v.wheel_options_in?.length ? h('p', { class: 'vi-meta' }, h('span', { class: 'faint' }, 'Factory wheel sizes: '), v.wheel_options_in.map((x) => `${x} in`).join(', ')) : null,
        // (the car's own wheel setting, set on its screen: bolting on other wheels alone does not change it)
        v.wheel_changed ? h('p', { class: 'vi-meta vi-wheel-changed', title: 'The car\'s Wheels setting (GTW_wheelType), as its logs show it. It changes when the setting is changed on the car\'s screen, not when other wheels are fitted.' },
          `Wheels setting changed on ${formatDate(v.wheel_changed.at_ms, 'UTC', { weekday: false })} (was ${v.wheel_changed.from || `CAN code ${v.wheel_changed.from_code}`})`) : null,
        unknownCodes.length ? h('p', { class: 'vi-meta' }, h('span', { class: 'faint' }, 'Codes the tables do not know (no value given for them): '),
          unknownCodes.map((u, i) => [i ? '; ' : '', `${LABEL[u.field] || u.field}: ${u.code} at ${u.at} (${FACT_SOURCE[u.source]?.[0] || u.source})`])) : null,
        (v.notes || []).map((n) => h('p', { class: 'vi-meta' }, n))));
  }

  function factRow(k, label, f, edit, dis, after = null) {
    const has = f && f.value != null;
    const low = has && f.confidence === 'low';
    const how = howLines(f, dis);
    const wheel = edit?.type === 'wheel';
    const btn = ctx.admin && edit ? h('button', { class: 'btn btn--ghost btn--sm vi-edit', type: 'button', 'aria-label': `Change ${label}`, title: wheel ? 'Pick the wheels (their size follows)' : `Type the right ${label.toLowerCase()}`, onclick: () => (wheel ? changeWheel(label, f) : change(k, label, f, edit)) }, icon('settings', 'ico--sm'), 'Change') : null;
    const detail = h('p', { class: 'vi-detail', hidden: true }, how.join(' '));
    const info = h('button', { class: 'btn btn--ghost btn--sm vi-info', type: 'button', 'aria-expanded': 'false', 'aria-label': `Where the ${label.toLowerCase()} comes from`,
      onclick: (e) => { const open = detail.hidden; detail.hidden = !open; e.currentTarget.setAttribute('aria-expanded', String(open)); } }, icon('info', 'ico--sm'));
    return h('div', { class: ['vi-row', dis && 'has-dis'], title: how.join('\n') },
      h('dt', { class: 'vi-label' }, label),
      h('dd', { class: 'vi-val' },
        h('span', { class: ['vi-value', !has && 'is-unknown', low && 'is-low'] }, has ? words(k, f.value) : 'unknown', after ? h('span', { class: 'vi-from' }, after) : null,
          low ? h('span', { class: 'vi-q', 'aria-hidden': 'true' }, '?') : null, low ? h('span', { class: 'sr-only' }, ' (low confidence)') : null,
          dis ? [' ', tag('disagree', 'warm')] : null),
        detail),
      h('span', { class: 'vi-acts' }, info, btn));
  }

  // one PATCH of the car's config; a stale version reads the car again and says so
  async function patchConfig(config) {
    try {
      car = await ctx.api.patch(`cars/${enc(cid)}`, { version: car.version, config });
      if (ctx.alive()) onCar?.(car);
    } catch (e) {
      if (e?.code === 'stale_version' || e?.status === 409) {
        car = await ctx.api.get(`cars/${enc(cid)}`).catch(() => car);
        paint();
        if (ctx.alive()) onCar?.(car);
        e.message = 'Someone else changed this car a moment ago, so nothing was saved. The panel now shows their change: make yours again if it is still needed.';
      }
      throw e;
    }
  }

  // (the page was left: a note says why already, core/router.js, and the dialog goes)
  const refused = (fl, e) => { if (e?.name === 'AbortError') { fl.busy(false); fl.el.closest('dialog')?.close(); } else fl.setMessage(e?.message || 'That did not work.'); };

  // Wheels: a select of the common factory wheels of the car's model and year with their sizes (the one the car
  // names chosen to start with), then Other… (a name and a size); saved with its size in one change
  async function changeWheel(label, f) {
    const v = car.vehicle || {};
    const choices = v.wheel_choices || [];
    const size = v.wheel_in;
    const typed = f?.source === 'owner';
    const picked = typed ? choices.find((c) => wheelKey(c.name) === wheelKey(f.value)) : null;
    // a wheel typed before under a name of its own (with or without a size of its own) is Other
    const start = typed ? (picked ? picked.name : OTHER) : (choices.find((c) => c.detected)?.name ?? null);
    const other = typed && !picked;
    const pick = field({ label: 'Wheels', name: 'wheel_pick', path: 'config.wheel', type: 'select', value: start ?? '', required: true,
      options: [['', 'Choose…'], ...choices.map((c) => [c.name, wheelLabel(c)]), [OTHER, 'Other…']] });
    const nameF = field({ label: 'Wheel name', name: 'wheel_name', path: 'config.wheel', value: other ? f.value : '', attrs: { maxlength: '100', autocomplete: 'off' } });
    const sizeF = field({ label: 'Wheel size (in)', name: 'wheel_size', path: 'config.wheel_in', type: 'number', hint: 'From 14 to 24. Leave it empty to keep the size the car says.',
      value: other && size?.source === 'owner' ? size.value : '', attrs: { step: '1', min: '14', max: '24', inputmode: 'numeric' } });
    const otherBox = h('div', { class: 'vi-wheel-other' });
    const showOther = (on) => { otherBox.hidden = !on; nameF.input.disabled = !on; sizeF.input.disabled = !on; };
    pick.input.addEventListener('change', () => { const on = pick.input.value === OTHER; showOther(on); if (on) nameF.input.focus(); });
    let done = false;
    const save = async (config, said) => {
      await patchConfig(config);
      done = true;
      if (ctx.alive()) paint();
      flash(said);
      fl.el.closest('dialog')?.close();
    };
    const forget = typed || size?.source === 'owner' ? h('button', { class: 'btn btn--ghost', type: 'button', onclick: async () => {
      fl.busy(true);
      try { await save({ wheel: null, wheel_in: null }, 'Wheels: the typed wheel and size are forgotten.'); } catch (e) { refused(fl, e); } finally { fl.busy(false); }
    } }, 'Forget the typed wheels') : null;
    const fl = form({
      fields: [pick, nameF, sizeF], submit: 'Save', secondary: forget,
      async onSubmit(vals) {
        const chosen = vals.wheel_pick;
        if (!chosen) { pick.setError('Choose a wheel, or Other.'); pick.input.focus(); return; }
        if (chosen !== OTHER) {
          const c = choices.find((x) => x.name === chosen);
          await save({ wheel: c.name, wheel_in: c.wheel_in }, `Wheels saved: ${c.name}, so the wheel size is ${formatNumber(c.wheel_in)} in.`);
          return;
        }
        const name = String(vals.wheel_name ?? '').trim();
        if (!name) { nameF.setError('Type the wheel’s name.'); nameF.input.focus(); return; }
        const inch = vals.wheel_size;
        if (inch != null && !(Number.isInteger(inch) && inch >= 14 && inch <= 24)) { sizeF.setError('A whole number from 14 to 24.'); sizeF.input.focus(); return; }
        await save({ wheel: name, wheel_in: inch ?? null }, inch != null ? `Wheels saved: ${name}, ${formatNumber(inch)} in.` : `Wheels saved: ${name}.`);
      },
    });
    otherBox.append(nameF.el, sizeF.el);
    pick.el.after(otherBox);
    showOther(start === OTHER);
    const now = f?.value != null ? `Now ${words('wheel', f.value)}${size?.value != null ? `, ${formatNumber(size.value)} in` : ''}.` : 'Now unknown: no source says it.';
    await openDialog({ title: `${label} of ${car.name}`, body: [
      h('p', { class: 'note vi-dlg-note' }, now, ' The wheel you pick beats every other source until you forget it, and the wheel size, the door placard’s tyre pressure and the EPA range follow it.'),
      choices.length ? null : h('p', { class: 'note vi-dlg-note' }, 'No factory wheels are listed for this car’s model: type yours under Other.'),
      f?.value != null ? h('p', { class: 'note vi-dlg-how' }, howLines(f).join(' ')) : null, fl.el], actions: [] });
    return done;
  }

  async function change(k, label, f, edit) {
    const cur = f?.value ?? null;
    const typed = f?.source === 'owner';
    let fld;
    const start = edit.from ? edit.from(cur) : cur;
    if (edit.type === 'select') {
      fld = field({ label, name: 'v', path: `config.${edit.key}`, type: 'select', value: start ?? '', options: [['', 'Choose…'], ...edit.options], required: true });
    } else if (edit.type === 'text') {
      fld = field({ label, name: 'v', path: `config.${edit.key}`, value: start ?? '', required: true, attrs: { maxlength: '100', autocomplete: 'off' } });
    } else {
      const dist = edit.type === 'distance';
      const shown = dist && start != null ? Math.round(convert(start, 'distance')) : start;
      const lo = dist ? 10 : edit.lo, hi = dist ? 2000 : edit.hi;
      fld = field({ label: `${label} (${dist ? unitLabel('distance') : edit.unit || 'number'})`, name: 'v', path: `config.${edit.key}`, type: 'number', value: shown ?? '', required: true,
        attrs: { step: edit.type === 'whole' ? '1' : 'any', min: dist ? null : String(lo), max: dist ? null : String(hi), inputmode: edit.type === 'whole' ? 'numeric' : 'decimal' } });
    }
    let done = false;
    const save = async (value) => {
      await patchConfig({ [edit.key]: value });
      done = true;
      if (ctx.alive()) paint();
      flash(value == null ? `${label}: the typed value is forgotten.` : `${label} saved. It beats every other source.`);
      fl.el.closest('dialog')?.close();
    };
    const forget = typed ? h('button', { class: 'btn btn--ghost', type: 'button', onclick: async () => { fl.busy(true); try { await save(null); } catch (e) { refused(fl, e); } finally { fl.busy(false); } } }, 'Forget the typed value') : null;
    const fl = form({
      fields: [fld], submit: 'Save', secondary: forget,
      async onSubmit(vals) {
        let x = vals.v;
        if (edit.type === 'text') { x = String(x).trim(); if (!x) { fld.setError('Type a value, or use Forget.'); return; } }
        else if (edit.type === 'select') { if (x === '') { fld.setError('Choose one.'); return; } if (edit.to) x = edit.to(x); }
        else if (edit.type === 'distance') { x = toMetric(x, 'distance'); x = Math.round(x * 10) / 10; if (!(x >= 10 && x <= 2000)) { fld.setError(`From ${format(10, 'distance')} to ${format(2000, 'distance')}.`); return; } }
        else if (edit.type === 'whole' && !Number.isInteger(x)) { fld.setError('A whole number.'); return; }
        await save(x);
      },
    });
    const now = f?.value != null ? `Now ${words(k, f.value)}.` : 'Now unknown: no source says it.';
    await openDialog({ title: `${label} of ${car.name}`, body: [h('p', { class: 'note vi-dlg-note' }, now, ' A value you type beats every other source until you forget it.'),
      f?.value != null ? h('p', { class: 'note vi-dlg-how' }, howLines(f).join(' ')) : null, fl.el], actions: [] });
    return done;
  }

  paint();
  return el;
}
