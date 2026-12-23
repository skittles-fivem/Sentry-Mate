// Signals over time: any decoded signal of one car on a timeline you drag, wheel and pinch.
// A picker over the car's signals (search, add, remove); a number becomes a line, a signal with named values bands.
// With none chosen it shows the usual four stored series (battery %, battery temperature, pack power, charging
// power). The chosen signals and the view are in the address (?series=a,b&start=<ms>&end=<ms>), so a link opens
// the same view. The signals a person chose are kept for the car on this device too (not the view), for an address that
// names none.
// API: GET cars/{car}/signals/latest (the picker), cars/{car}/signals (decoded; takes turns on the server),
// cars/{car}/series (stored, fast; also the car's first data, for how far back the timeline goes).

import { h, replace } from '../shared/dom.js';
import { zoneOwner } from '../shared/time.js';
import { pageHead, panel } from '../core/page.js';
import { icon } from '../core/icons.js';
import { emptyState, errorWords } from '../core/states.js';
import { watchEdges } from '../core/table.js';
import { mountScrub } from '../core/scrub.js';
import { allSignals, signalLane, unknownSignalLane, seriesLane, laneLoader, dataBounds, DEFAULT_FIELDS, MAX_LANES, firstView } from '../core/signals.js';

export const id = 'signals-chart';
export const css = true;

const enc = encodeURIComponent;
// rows of the picker drawn at once; on a phone the list is a plain part of the page (no box to scroll inside the page),
// so it starts short and grows by a press
const SHOWN = 60, SHOWN_PHONE = 10;
const onPhone = () => !!document.documentElement.dataset.phone;
const int = (v) => (v != null && /^-?\d{1,16}$/.test(String(v)) ? Number(v) : null);
const parseNames = (q) => [...new Set(String(q?.series || '').split(',').map((s) => s.trim()).filter(Boolean))].slice(0, MAX_LANES);

const KEPT = (cid) => `sentry-mate:signals:${cid}`;
const keptNames = (cid) => { try { return parseNames({ series: localStorage.getItem(KEPT(cid)) }); } catch { return []; } };
const keepNames = (cid, names) => {
  try { if (names.length) localStorage.setItem(KEPT(cid), names.join(',')); else localStorage.removeItem(KEPT(cid)); } catch { /* storage blocked: the address has them */ }
};

export async function mount(ctx) {
  const car = ctx.car, cid = ctx.carId, tz = ctx.tz;
  const base = `cars/${enc(cid)}`;
  const now = ctx.api.now();

  let names = parseNames(ctx.query);
  if (!names.length && (names = keptNames(cid)).length) ctx.setQuery({ series: names.join(',') });
  let rows = [], rowsError = null;
  const loadRows = async () => {
    try {
      rows = await allSignals(ctx, base);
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
    return a != null && b != null && b > a ? [a, b] : firstView(bounds, car.now?.at_ms);
  };

  /* ---------- the timeline */
  const box = h('div', { class: 'sig-box' });
  const scrub = mountScrub(box, ctx, {
    tz, bounds, view: startView(), lanes,
    label: `${car.name}: signals over time`,
    load: laneLoader(ctx, base, () => lanes),
    onView: (a, b) => ctx.setQuery({ start: Math.round(a), end: Math.round(b) }),
  });
  const note = h('p', { class: 'note sig-note' },
    'Drag to move, scroll or pinch to zoom, tap or point for the values. A line is the mean of each stretch with its lowest and highest values shaded, so short spikes stay visible. ',
    'Named signals show as coloured bands, with a gap where nothing was read.');

  /* ---------- the picker */
  const search = h('input', { class: 'input', type: 'search', placeholder: 'Signal, message or value', 'aria-label': 'Find a signal' });
  const chips = h('div', { class: 'scrub-chips', 'aria-label': 'Signals on the timeline', role: 'list' });
  const hint = h('p', { class: 'note sig-hint' });
  const list = h('ul', { class: 'sig-list', 'aria-label': 'Signals of this car' });
  watchEdges(list, ctx);
  const count = h('span', { class: 'faint sig-count' });
  const pickerPanel = panel({ title: 'Choose signals', icon: 'signals', cls: 'sig-picker', side: [count, h('label', { class: 'field field--search' }, icon('search', 'ico--sm'), search)] }, list);
  const timelinePanel = panel({ title: 'Timeline', icon: 'timeline', cls: 'sig-panel', id: 'timeline' }, chips, hint, box, note);

  const lanesColor = (l) => `var(${l.color})`;
  function paintChips() {
    const custom = names.length > 0;
    replace(chips, ...lanes.map((l) => h('span', { class: 'scrub-chip', role: 'listitem', dataset: { lane: l.id } },
      l.type === 'bands' ? h('span', { class: 'scrub-swatch scrub-swatch--bands', 'aria-hidden': 'true' }) : h('i', { class: 'scrub-swatch', style: { '--c': lanesColor(l) }, 'aria-hidden': 'true' }),
      h('span', { class: 'scrub-chip-name' }, l.label),
      custom ? h('button', { class: 'scrub-chip-x', type: 'button', title: `Take ${l.label} off the timeline`, 'aria-label': `Take ${l.label} off the timeline`, onclick: () => setNames(names.filter((n) => n !== l.id)) }, icon('x', 'ico--sm')) : null)));
    replace(hint, custom
      ? [`${names.length} of ${MAX_LANES} signals. `, h('button', { class: 'link sig-reset', type: 'button', onclick: () => setNames([]) }, 'Show the usual four again'), '.']
      : 'The usual four, from the stored series. Add signals from the list under the chart to choose your own.');
  }
  let pressed = 0; // (how often "Show more" was pressed for these rows)
  function paintList() {
    if (rowsError) {
      const w = errorWords(rowsError);
      replace(list, h('li', { class: 'sig-empty' }, `${w.title}. ${w.text} `, h('button', { class: 'btn btn--sm', type: 'button', onclick: async () => { await loadRows(); if (ctx.alive()) { byName.clear(); rows.forEach((r) => byName.set(r.series, r)); if (names.length) setNames(names, { address: false }); else paintList(); } } }, 'Try again')));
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
      replace(list, h('li', { class: 'sig-empty' }, rows.length ? `Nothing holds “${search.value}”. Clear the search to see all ${rows.length}.` : 'No signals yet. They show once the first log of this car has been decoded.'));
      return;
    }
    const full = names.length >= MAX_LANES;
    const phone = onPhone(), most = phone ? SHOWN_PHONE * (1 + 2 * pressed) : SHOWN * (1 + pressed);
    replace(list, ...found.slice(0, most).map((s) => {
      const on = names.includes(s.series);
      return h('li', { class: ['sig-row', on && 'is-on'], dataset: { signal: s.series } },
        h('span', { class: 'sig-row-text' },
          h('span', { class: 'sig-row-name' }, s.comment || s.series),
          h('span', { class: 'sig-row-sub' }, s.comment && s.comment !== s.series ? h('span', { class: 'mono' }, s.series) : null, h('span', null, s.kind === 'named' ? 'named values' : s.unit || 'number'))),
        h('button', {
          class: ['btn', 'btn--sm', on ? 'btn--primary' : 'btn--ghost'], type: 'button', 'aria-pressed': on ? 'true' : 'false', disabled: !on && full,
          title: on ? `Take ${s.comment || s.series} off the timeline` : full ? `At most ${MAX_LANES} signals` : `Put ${s.comment || s.series} on the timeline`,
          onclick: () => setNames(on ? names.filter((n) => n !== s.series) : [...names, s.series]),
        }, on ? icon('check', 'ico--sm') : icon('plus', 'ico--sm'), on ? 'Added' : 'Add'));
    }), found.length <= most ? null
      // (the list is a box that scrolls on a desktop: it stays where it was; the focus goes on to the first row that came)
      : h('li', { class: 'sig-empty' }, h('button', { class: 'btn btn--sm', type: 'button', onclick: () => { const y = list.scrollTop; pressed += 1; paintList(); list.scrollTop = y; list.querySelectorAll('.sig-row button')[most]?.focus({ preventScroll: true }); } }, icon('chev-d', 'ico--sm'), `Show more (${found.length - most} left)`)));
  }

  function setNames(next, { address = true } = {}) {
    names = next.slice(0, MAX_LANES);
    lanes = lanesFor(names);
    scrub.setLanes(lanes);
    paintChips(); paintList();
    if (address) { ctx.setQuery({ series: names.length ? names.join(',') : null }); keepNames(cid, names); }
  }

  let timer = null;
  ctx.on(search, 'input', () => { clearTimeout(timer); timer = setTimeout(() => { if (!ctx.alive()) return; pressed = 0; paintList(); }, 150); });
  ctx.onCleanup(() => clearTimeout(timer));

  const head = pageHead({ eyebrow: car.name, title: 'Signals over time', sub: [`Times in ${zoneOwner()}`], purpose: ctx.info.purpose });
  replace(ctx.view, h('div', { class: 'sig-page' }, head, timelinePanel, pickerPanel));
  paintChips(); paintList();

  await scrub.ready;
  if (!ctx.alive()) return;
  ctx.ready();
  return {
    unmount() {},
    // back, forward or a link to the same page with other signals or another view: taken in place. One that names no
    // signals shows the kept ones, as opening the page does
    onQuery(query) {
      let next = parseNames(query);
      if (!next.length && (next = keptNames(cid)).length) ctx.setQuery({ series: next.join(',') });
      if (next.join(',') !== names.join(',')) setNames(next, { address: false });
      const a = int(query.start), b = int(query.end);
      if (a != null && b != null && b > a) scrub.setView(a, b);
    },
  };
}
