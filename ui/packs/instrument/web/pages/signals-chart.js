// Signals over time: any decoded signal of one car on a timeline you drag, wheel and pinch.
// A picker over the car's signals (search, add, remove); a number becomes a line, a signal with named values bands.
// With none chosen it shows the usual four stored series (battery %, pack power, battery temperature, charging
// power). The chosen signals and the view are in the address (?series=a,b&start=<ms>&end=<ms>), so a link opens
// the same view.
// API: GET cars/{car}/signals/latest (the picker), cars/{car}/signals (decoded; takes turns on the server),
// cars/{car}/series (stored, fast; also the car's first data, for how far back the timeline goes).

import { h, replace } from '../shared/dom.js';
import { HOUR, zoneOwner } from '../shared/time.js';
import { pageHead, panel } from '../core/page.js';
import { icon } from '../core/icons.js';
import { emptyState, errorWords } from '../core/states.js';
import { mountScrub } from '../core/scrub.js';
import { signalLane, unknownSignalLane, seriesLane, laneLoader, dataBounds, DEFAULT_FIELDS, MAX_LANES } from '../core/signals.js';

export const id = 'signals-chart';
export const css = true;

const enc = encodeURIComponent;
const SHOWN = 60; // rows of the picker drawn at once
const int = (v) => (v != null && /^-?\d{1,16}$/.test(String(v)) ? Number(v) : null);
const parseNames = (q) => [...new Set(String(q?.series || '').split(',').map((s) => s.trim()).filter(Boolean))].slice(0, MAX_LANES);

export async function mount(ctx) {
  const car = ctx.car, cid = ctx.carId, tz = ctx.tz;
  const base = `cars/${enc(cid)}`;
  const now = ctx.api.now();

  let names = parseNames(ctx.query);
  let rows = [], rowsError = null;
  const loadRows = async () => {
    try {
      rows = await ctx.api.list(`${base}/signals/latest`, {}, { limit: 500 }).all({ max: 20000 });
      rowsError = null;
    } catch (e) {
      if (!ctx.alive()) return;
      rows = []; rowsError = e;
    }
  };
  const [bounds] = await Promise.all([dataBounds(ctx, base, now), loadRows()]);
  if (!ctx.alive()) return;
  const byName = new Map(rows.map((r) => [r.series, r]));

  const lanesFor = (list) => (list.length
    ? list.map((n, i) => (byName.has(n) ? signalLane(byName.get(n), i) : unknownSignalLane(n, i)))
    : DEFAULT_FIELDS.map((f, i) => seriesLane(f, i)));
  let lanes = lanesFor(names);
  const startView = () => {
    const a = int(ctx.query.start), b = int(ctx.query.end);
    return a != null && b != null && b > a ? [a, b] : [bounds[1] - 6 * HOUR, bounds[1]];
  };

  /* ---------- the timeline */
  const box = h('div', { class: 'sc-box' });
  const scrub = mountScrub(box, ctx, {
    tz, bounds, view: startView(), lanes,
    label: `${car.name}: signals over time`,
    load: laneLoader(ctx, base, () => lanes),
    onView: (a, b) => ctx.setQuery({ start: Math.round(a), end: Math.round(b) }),
  });
  const note = h('p', { class: 'note sc-note' },
    'Drag to move, scroll or pinch to zoom, tap or point for the values. A line is the mean of each stretch with its lowest and highest values shaded, so short spikes stay visible. ',
    'Named signals show as coloured bands, with a gap where nothing was read.');

  /* ---------- the picker */
  const search = h('input', { class: 'input', type: 'search', placeholder: 'Find a signal, message or value', 'aria-label': 'Find a signal' });
  const chips = h('div', { class: 'scrub-chips', 'aria-label': 'Signals on the timeline', role: 'list' });
  const hint = h('p', { class: 'note sc-hint' });
  const list = h('ul', { class: 'sc-list', 'aria-label': 'Signals of this car' });
  const count = h('span', { class: 'faint sc-count' });
  const pickerPanel = panel({ title: 'Choose signals', icon: 'signals', cls: 'sc-picker', side: [count, h('label', { class: 'field field--search' }, icon('search', 'ico--sm'), search)] }, list);
  const timelinePanel = panel({ title: 'Timeline', icon: 'timeline', cls: 'sc-panel', id: 'timeline' }, chips, hint, box, note);

  const lanesColor = (l) => `var(${l.color})`;
  function paintChips() {
    const custom = names.length > 0;
    replace(chips, ...lanes.map((l) => h('span', { class: 'scrub-chip', role: 'listitem', dataset: { lane: l.id } },
      l.type === 'bands' ? h('span', { class: 'scrub-swatch scrub-swatch--bands', 'aria-hidden': 'true' }) : h('i', { class: 'scrub-swatch', style: { '--c': lanesColor(l) }, 'aria-hidden': 'true' }),
      h('span', { class: 'scrub-chip-name' }, l.label),
      custom ? h('button', { class: 'scrub-chip-x', type: 'button', title: `Take ${l.label} off the timeline`, 'aria-label': `Take ${l.label} off the timeline`, onclick: () => setNames(names.filter((n) => n !== l.id)) }, icon('x', 'ico--sm')) : null)));
    replace(hint, custom
      ? [`${names.length} of ${MAX_LANES} signals. `, h('button', { class: 'link sc-reset', type: 'button', onclick: () => setNames([]) }, 'Show the usual four again'), '.']
      : 'The usual four, from the stored series. Add signals from the list under the chart to choose your own.');
  }
  function paintList() {
    if (rowsError) {
      const w = errorWords(rowsError);
      replace(list, h('li', { class: 'sc-empty' }, `${w.title}. ${w.text} `, h('button', { class: 'btn btn--sm', type: 'button', onclick: async () => { await loadRows(); if (ctx.alive()) { byName.clear(); rows.forEach((r) => byName.set(r.series, r)); if (names.length) setNames(names, { address: false }); else paintList(); } } }, 'Try again')));
      replace(count, '');
      return;
    }
    const words = search.value.trim().toLowerCase().split(/\s+/).filter(Boolean);
    const found = !words.length ? rows : rows.filter((s) => {
      const hay = [s.series, s.comment, s.message_id, s.bus, s.unit, s.value_name].filter(Boolean).join(' ').toLowerCase();
      return words.every((w) => hay.includes(w));
    });
    replace(count, words.length ? `${found.length} of ${rows.length}` : `${rows.length} signals`);
    if (!found.length) {
      replace(list, h('li', { class: 'sc-empty' }, rows.length ? `Nothing holds “${search.value}”. Clear the search to see all ${rows.length}.` : 'No signals yet. They show once the first log of this car has been decoded.'));
      return;
    }
    const full = names.length >= MAX_LANES;
    replace(list, ...found.slice(0, SHOWN).map((s) => {
      const on = names.includes(s.series);
      return h('li', { class: ['sc-row', on && 'is-on'], dataset: { signal: s.series } },
        h('span', { class: 'sc-row-text' },
          h('span', { class: 'sc-row-name' }, s.comment || s.series),
          h('span', { class: 'sc-row-sub' }, h('span', { class: 'mono' }, s.series), h('span', null, s.kind === 'named' ? 'named values' : s.unit || 'number'))),
        h('button', {
          class: ['btn', 'btn--sm', on ? 'btn--primary' : 'btn--ghost'], type: 'button', 'aria-pressed': on ? 'true' : 'false', disabled: !on && full,
          title: on ? `Take ${s.comment || s.series} off the timeline` : full ? `At most ${MAX_LANES} signals` : `Put ${s.comment || s.series} on the timeline`,
          onclick: () => setNames(on ? names.filter((n) => n !== s.series) : [...names, s.series]),
        }, on ? icon('check', 'ico--sm') : icon('plus', 'ico--sm'), on ? 'Added' : 'Add'));
    }), found.length > SHOWN ? h('li', { class: 'sc-empty' }, `${found.length - SHOWN} more: narrow the search to find them.`) : null);
  }

  function setNames(next, { address = true } = {}) {
    names = next.slice(0, MAX_LANES);
    lanes = lanesFor(names);
    scrub.setLanes(lanes);
    paintChips(); paintList();
    if (address) ctx.setQuery({ series: names.length ? names.join(',') : null });
  }

  let timer = null;
  ctx.on(search, 'input', () => { clearTimeout(timer); timer = setTimeout(() => ctx.alive() && paintList(), 150); });
  ctx.onCleanup(() => clearTimeout(timer));

  const head = pageHead({ eyebrow: car.name, title: 'Signals over time', sub: [`Times in ${zoneOwner()}`], purpose: ctx.info.purpose });
  replace(ctx.view, h('div', { class: 'sc-page' }, head, timelinePanel, pickerPanel));
  paintChips(); paintList();

  await scrub.ready;
  if (!ctx.alive()) return;
  ctx.ready();
  return {
    unmount() {},
    // back, forward or a link to the same page with other signals or another view: taken in place
    onQuery(query) {
      const next = parseNames(query);
      if (next.join(',') !== names.join(',')) setNames(next, { address: false });
      const a = int(query.start), b = int(query.end);
      if (a != null && b != null && b > a) scrub.setView(a, b);
    },
  };
}
