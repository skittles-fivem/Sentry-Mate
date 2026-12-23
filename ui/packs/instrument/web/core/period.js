// The shared period picker in the top bar: presets (24 h, 7 days, 30 days, this year, all), this and last month and last
// year, a custom span of whole days, and steps back and forward. Days are the car's own days (its time zone), or the
// account's when it chose a zone of its own. The
// choice goes into the address (?preset= or ?from=&to=) and stays with the browser tab, so every page
// that shows a period opens with it. The frame shows it only on pages with a period.

import * as api from '../shared/api.js';
import * as state from '../shared/state.js';
import { h, replace } from '../shared/dom.js';
import { PRESETS, presetLabel, shiftPeriod, isWholeYear, dayRange, periodDays, formatDateRange, zoneName, zoneOwner, dayKey, startOf, addPeriod } from '../shared/time.js';
import { icon } from './icons.js';
import { placePopover } from './popover.js';

let root = null, btn = null, pop = null, prevBtn = null, nextBtn = null;
let cur = null; // { period (resolved), tz }

const SHORT = { '24h': '24 h', '7d': '7 days', '30d': '30 days', year: 'This year', all: 'All', custom: 'Custom' };

/** The picker's element (the frame puts it in the top bar once). */
export function periodPicker() {
  btn = h('button', { class: 'period-btn', type: 'button', 'aria-haspopup': 'dialog', 'aria-expanded': 'false', onclick: toggle },
    icon('calendar'), h('span', { class: 'period-text' }, h('span', { class: 'period-label' }), h('span', { class: 'period-sub' })),
    icon('chev-d', 'ico--sm'));
  prevBtn = h('button', { class: 'btn btn--ghost btn--icon period-step', type: 'button', 'aria-label': 'Earlier period', title: 'Earlier period', onclick: () => step(-1) }, icon('chev-l'));
  nextBtn = h('button', { class: 'btn btn--ghost btn--icon period-step', type: 'button', 'aria-label': 'Later period', title: 'Later period', onclick: () => step(1) }, icon('chev-r'));
  pop = h('div', { class: 'popover period-pop', popover: 'auto', role: 'dialog', 'aria-label': 'Choose the period' });
  pop.addEventListener('toggle', (e) => { btn.setAttribute('aria-expanded', String(e.newState === 'open')); });
  root = h('div', { class: 'period', role: 'group', 'aria-label': 'Period' }, prevBtn, btn, nextBtn, pop);
  return root;
}

/** Show the period of the page now (resolved, in tz), or hide the picker (null). tz null: whose days they are is not
 *  known yet, so the picker names the period and cannot be pressed. */
export function setPeriodShown(period, tz) {
  if (!root) return;
  root.hidden = !period;
  cur = period && tz ? { period, tz } : null;
  if (!cur && pop.matches(':popover-open')) pop.hidePopover();
  if (!period) return;
  const label = period.preset === 'custom' ? 'Custom' : presetLabel(period.preset);
  btn.disabled = !tz;
  if (!tz) {
    btn.querySelector('.period-label').textContent = label;
    btn.querySelector('.period-sub').textContent = '';
    btn.title = '';
    prevBtn.disabled = nextBtn.disabled = true;
    return;
  }
  const now = api.now();
  const span = period.from_ms != null ? formatDateRange(period.from_ms, Math.max(period.from_ms, (period.to_ms ?? now) - 1), tz, { year: true }) : 'Since the first data';
  btn.querySelector('.period-label').textContent = period.preset === 'custom' ? span : label;
  btn.querySelector('.period-sub').textContent = `${period.preset === 'custom' ? 'Custom' : span} · ${zoneName(now, tz)}`;
  btn.title = `${label}: ${span}, in ${zoneOwner()} (${tz.replace(/_/g, ' ')})`;
  const back = shiftPeriod(period, -1, { tz, now });
  const fwd = shiftPeriod(period, 1, { tz, now });
  prevBtn.disabled = !back;
  nextBtn.disabled = !fwd || (period.to_ms != null && period.to_ms >= now - 1000);
}

// the period now shown, as state.setPeriod takes it
function shown() {
  const p = cur?.period;
  if (!p) return null;
  return p.preset && p.preset !== 'custom' ? { preset: p.preset } : { from: p.from_ms, to: p.to_ms ?? null };
}

function step(n) {
  if (!cur) return;
  const p = shiftPeriod(cur.period, n, { tz: cur.tz, now: api.now() });
  if (!p) return;
  const to = p.to_ms ?? p.to;
  const from = p.from_ms ?? p.from;
  const now = api.now();
  // a step to the year that now is in is "This year" again, so that the next step back is a whole year too
  if (isWholeYear(from, to, cur.tz) && from <= now && to > now) { state.setPeriod({ preset: 'year' }, { push: true, was: shown() }); return; }
  // a step that reaches now becomes "until now" again
  state.setPeriod({ from, to: to != null && to >= now ? null : to }, { push: true, was: shown() });
}

function toggle() {
  if (pop.matches(':popover-open')) pop.hidePopover();
  else { fill(); pop.showPopover(); placePopover(pop, btn, { align: 'end' }); }
}

/** Open the shared period picker from a button on a page (it is the same picker as in the top bar). */
export function openPeriodPicker(anchor = null) {
  if (!pop || !cur) return;
  if (pop.matches(':popover-open')) { pop.hidePopover(); return; }
  fill();
  pop.showPopover();
  placePopover(pop, anchor || btn, { align: anchor ? 'start' : 'end' });
}

const FIRST_DAY = '1970-01-02';

function fill() {
  if (!cur) return;
  const { period, tz } = cur;
  // the address state.setPeriod goes to: a press on the button warms the page with that period (shared/prefetch.js)
  const { page, car, drive, charge, query, period: chosen } = state.current();
  const hrefOf = (p) => (page && page !== 'not-found' ? state.buildUrl(page, { car, drive, charge, period: { preset: p }, query }) : null);
  const presets = h('div', { class: 'period-presets' }, PRESETS.map((p) => h('button', {
    class: 'period-preset', type: 'button', 'aria-pressed': String(period.preset === p), dataset: { href: hrefOf(p) },
    onclick: () => { pop.hidePopover(); state.setPeriod({ preset: p }, { push: true, was: shown() }); },
  }, h('span', null, presetLabel(p)), h('span', { class: 'faint' }, SHORT[p]))));
  // whole months and the year before, as plain first and last days
  const month = startOf(api.now(), 'month', tz), year = startOf(api.now(), 'year', tz);
  const spans = h('div', { class: 'period-presets' }, [
    ['This month', { from: month, to: null }],
    ['Last month', { from: addPeriod(month, 'month', -1, tz), to: month }],
    ['Last year', { from: addPeriod(year, 'year', -1, tz), to: year }],
  ].map(([label, p]) => h('button', {
    class: 'period-preset', type: 'button', 'aria-pressed': String(chosen?.from === p.from && (chosen.to ?? null) === p.to),
    onclick: () => { pop.hidePopover(); state.setPeriod(p, { push: true, was: shown() }); },
  }, h('span', null, label))));
  spans.style.setProperty('grid-template-columns', 'repeat(3, minmax(0, 1fr))');
  spans.style.setProperty('margin-top', '0.375rem');

  const days = period.from_ms != null ? periodDays(period, tz) : { from: dayKey(api.now() - 29 * 86400000, tz), to: dayKey(api.now(), tz) };
  const today = dayKey(api.now(), tz);
  // no day before 1970 (a year mistyped as 0206): the API has no such time; the day after, so it holds in every zone
  const fromIn = h('input', { class: 'input', type: 'date', value: days.from, min: FIRST_DAY, max: today, id: 'period-from', required: true });
  const toIn = h('input', { class: 'input', type: 'date', value: days.to, min: FIRST_DAY, max: today, id: 'period-to', required: true });
  const err = h('p', { class: 'form-error', role: 'alert', hidden: true });
  const apply = (e) => {
    e.preventDefault();
    if (e.type === 'click') toIn.value = fromIn.value; // (Only the first day)
    let a = fromIn.value, b = toIn.value;
    if (!a || !b) { err.hidden = false; replace(err, icon('warn'), 'Pick a first and a last day.'); return; }
    if (a > b) [a, b] = [b, a];
    if (a < FIRST_DAY) { err.hidden = false; replace(err, icon('warn'), 'Pick days from 1970 on.'); (fromIn.value < FIRST_DAY ? fromIn : toIn).focus(); return; }
    const r = dayRange(a, b, tz);
    pop.hidePopover();
    state.setPeriod({ from: r.from ?? r.from_ms, to: b >= today ? null : (r.to ?? r.to_ms) }, { push: true, was: shown() });
  };
  const custom = h('form', { class: 'period-custom', onsubmit: apply },
    h('label', { class: 'form-label', for: 'period-from' }, 'First day'),
    h('label', { class: 'form-label', for: 'period-to' }, 'Last day'),
    fromIn, toIn, err,
    h('div', { class: 'form-actions' }, h('button', { class: 'btn btn--primary btn--sm', type: 'submit' }, 'Show these days'),
      h('button', { class: 'btn btn--sm', type: 'button', onclick: apply }, 'Only the first day')));
  replace(pop,
    h('div', { class: 'account-menu-label' }, 'Period'),
    presets, spans, custom,
    h('p', { class: 'period-tz' }, `Days start at midnight in ${zoneOwner()}, ${tz.replace(/_/g, ' ')} (${zoneName(api.now(), tz)}).`));
}
