// Reports: Wall Connector (/reports/wall-connector): the energy the Wall Connector gave the cars, the wall side of each
// charge, which the car cannot measure. For every signed-in account (GET /wall-connector-report):
// - controls: a connector (or all) in the head, one bar per day or week in the chart's panel, the sessions as CSV in the
//   sessions panel; the period is the top bar's (no strip of its own);
// - totals: energy from the wall, sessions, cost of that energy, charging efficiency (pack energy in / wall energy);
// - per car: kWh, sessions, share, cost and efficiency, with "Unknown car" (sessions no car could be matched to; admins
//   and accounts that see every car); nothing of the cars this account may not see (the totals are its cars' alone);
// - a chart of the energy per day or week stacked by car, the peak power, and the hottest handle and electronics;
// - the sessions: start, end, car, kWh from the wall and into the pack, efficiency, peak current, phases, hottest handle and electronics.
//   An admin can say which car a session was (PUT .../sessions/{session}/car, no password) or have it worked out again;
// - each connector's temperatures now (handle, electronics, processor), lifetime counters, thermal foldbacks and alerts.
// Every figure says where it came from: "Data from the Wall Connector". Live: a charge that starts or ends ("rows" events)
// loads the report again; the temperatures and
// each connector's state are read every 5 s (GET /wall-connector-report/live), as the connector is while a car is plugged in.

import * as state from '../shared/state.js';
import { h, replace, cssVar } from '../shared/dom.js';
import { format, formatMoney, unitLabel } from '../shared/units.js';
import { formatNumber } from '../shared/i18n.js';
import { wcPercent, WC_SOURCE, WC_STATE } from '../shared/wallconnector.js';
import { icon } from '../core/icons.js';
import { pageHead, panel, metric, csvButton, pill } from '../core/page.js';
import { dataTable } from '../core/table.js';
import { emptyState, errorState, errorWords } from '../core/states.js';
import { flash } from '../core/flash.js';
import { loadUPlot, mountPlot, valueAxis, colors, hexA, chartFont, toUnits } from '../core/chart.js';
import { rpx } from '../core/display.js';
import { dateTime, ago, dur, carColors } from '../core/fmt.js';

export const id = 'wall-connector-report';
export const css = true;

const enc = encodeURIComponent;
const PATH = 'wall-connector-report';
const LIVE_PATH = 'wall-connector-report/live';
const LIVE_MS = 5000;
// an idle connector is read once a minute: temperatures up to this old are its temperatures now
const FRESH_MS = 120_000;
// they are called "now" while "last read" over them says "just now" (shared/time.js formatRelative), then by their age
const JUST_MS = 45_000;
// the temperatures' colours, as on the other pages' temperature charts
const TEMPS = [['handle_temp_max_c', 'Handle', '--warm'], ['pcba_temp_max_c', 'Electronics', '--c-power']];
const DAY = 86_400_000;
const GROUPS = [['day', 'Day', 'One bar per day'], ['week', 'Week', 'One bar per week, Monday to Sunday']];
// each car has its colour of every page (carColors); the unknown car has its own
const UNKNOWN_COLOR = '--text-3';
const SETTINGS = () => `${state.buildUrl('settings-integrations')}#wall-connector`;

const pct = (frac, d = 1) => (frac == null ? null : format(wcPercent(frac), 'percent', { digits: d }));
const money = (v, cur) => (v == null ? null : formatMoney(v, cur));
// what a sum or a session cost: a line per currency where there are several (they are never added)
const costOf = (x) => {
  const by = (x.cost_by_currency || []).filter((c) => c.amount != null);
  return by.length > 1 ? h('span', null, by.map((c, i) => [i ? h('br') : null, formatMoney(c.amount, c.currency), h('small', { class: 'faint' }, ` ${c.currency}`)])) : money(x.cost, x.currency);
};
// how many days the period has: null for all time, whose start the server finds
const daysOf = (period) => (period?.from_ms == null ? null : (period.to_ms - period.from_ms) / DAY);
// (a report has at most 1000 bars, a day at either end may be a part of one)
const fitsDays = (period) => (daysOf(period) ?? 0) <= 998;
const defaultGroup = (period) => ((daysOf(period) ?? Infinity) > 75 ? 'week' : 'day');
// why there is no efficiency: no session has a car's pack energy, or it cannot be that of the wall's energy
const noEfficiency = (packKwh) => (packKwh > 0 ? 'The pack energy does not fit the wall energy' : 'Needs sessions matched to a car');

export async function mount(ctx) {
  const { tz, period } = ctx;
  const admin = !!ctx.admin;
  const q = ctx.query;
  let group = GROUPS.some(([g]) => g === q.group) && (q.group === 'week' || fitsDays(period)) ? q.group : defaultGroup(period);
  let connector = q.connector || '';
  const params = () => ({ ...ctx.params, group, ...(connector ? { connector } : {}) });

  // the cars an admin may pick for a session
  const fleetRead = admin ? ctx.api.page('cars', { sort: 'name' }, { limit: 200 }).then((x) => x.items || []).catch(() => []) : [];
  let rep;
  try { rep = await ctx.api.get(PATH, params()); } catch (e) {
    if (e?.name === 'AbortError') return;
    if (e.status === 404 && connector) { connector = ''; ctx.setQuery({ connector: null }); try { rep = await ctx.api.get(PATH, params()); } catch (e2) { ctx.fail(e2); return; } } else { ctx.fail(e); return; }
  }
  const fleet = await fleetRead;
  if (!ctx.alive()) return;

  const root = h('div', { class: 'wcr-page' });
  replace(ctx.view, root);
  const subSlot = h('span');
  /* ---------- the controls, each where it belongs: the connector in the page head, "One bar per" in the chart
     panel's head, the CSV in the sessions panel's head (the period is the top bar's) */
  const connSel = h('select', { class: 'select', 'aria-label': 'Which Wall Connector', title: 'Show one Wall Connector or all of them' });
  const groupSeg = h('span', { class: 'seg', role: 'group', 'aria-label': 'One bar per' },
    GROUPS.map(([g, label, help]) => h('button', { class: 'seg-btn', type: 'button', dataset: { group: g }, 'aria-pressed': String(group === g),
      disabled: g === 'day' && !fitsDays(period), title: g === 'day' && !fitsDays(period) ? 'Too many days for a bar each: pick a shorter period' : help,
      onclick: async () => {
        if (group === g) return;
        group = g; for (const b of groupSeg.children) b.setAttribute('aria-pressed', String(b.dataset.group === g)); ctx.setQuery({ group: g });
        await load();
        // the chart panel is drawn again with the new bars: the focus stays on the button pressed
        if (ctx.alive() && !groupSeg.contains(document.activeElement)) groupSeg.querySelector(`[data-group="${g}"]`)?.focus();
      } }, label)));
  const csvSlot = h('span', { class: 'wcr-csv' });
  connSel.addEventListener('change', () => { connector = connSel.value; ctx.setQuery({ connector: connector || null }); load(); });
  const actions = [connSel, h('a', { class: 'btn', href: SETTINGS(), title: 'Add, change or pause the Wall Connector (admins)' }, icon('settings', 'ico--sm'), 'Settings')];
  const head = pageHead({ eyebrow: 'Reports', title: 'Wall Connector', sub: [period.label, subSlot, WC_SOURCE], actions });

  const totalsSlot = h('div'), carsSlot = h('div'), chartSlot = h('div'), sessionsSlot = h('div'), connSlot = h('div');
  root.append(head, totalsSlot, carsSlot, chartSlot, sessionsSlot, connSlot);

  let loads = 0;
  async function load() {
    const my = ++loads;
    let got;
    try { got = await ctx.api.get(PATH, params()); } catch (e) { if (my !== loads) return; if (e?.name !== 'AbortError') flash(errorWords(e).text, { kind: 'error' }); return; }
    if (!ctx.alive() || my !== loads) return; // (an answer overtaken by a newer read)
    rep = got;
    paint();
  }

  /* ---------- paint */
  const carColor = new Map();
  function paint() {
    // (all time with more days than a chart has bars comes by week, whatever was asked)
    if (rep.group !== group) { group = rep.group; for (const b of groupSeg.children) b.setAttribute('aria-pressed', String(b.dataset.group === group)); }
    for (const [id, color] of carColors(rep.cars.map((c) => c.car))) carColor.set(id, color);
    // the picker lists every connector this account sees, even while one is chosen (`all_connectors`; `connectors`
    // holds the chosen one alone)
    const all = (rep.all_connectors || rep.connectors).map((c) => [c.id, c.name]);
    replace(connSel, h('option', { value: '' }, 'All connectors'), all.map(([v, l]) => h('option', { value: v, selected: v === connector }, l)));
    connSel.value = connector;
    connSel.hidden = all.length < 2 && !connector;
    replace(subSlot, `${rep.group === 'week' ? 'a bar per week' : 'a bar per day'}, ${rep.time_zone === 'UTC' ? 'UTC' : String(rep.time_zone).replace(/_/g, ' ')}`);
    replace(csvSlot, csvButton({ href: ctx.api.csvUrl(PATH, params()), filename: 'wall-connector-sessions.csv', label: 'Download sessions (CSV)' }));
    if (!rep.connectors.length) {
      replace(totalsSlot, panel({ title: 'Totals', icon: 'plug' }, emptyState({ icon: 'plug', title: 'No Wall Connector yet',
        text: 'Add a Tesla Wall Connector (Gen 3) on your network and this page shows the energy it gave each car.',
        action: admin ? h('a', { class: 'btn', href: SETTINGS() }, 'Add a Wall Connector') : null })));
      for (const s of [carsSlot, chartSlot, sessionsSlot, connSlot]) replace(s);
      ctx.ready();
      return;
    }
    paintTotals(); paintCars(); paintChart(); paintSessions(); paintConnectors();
  }

  function paintTotals() {
    const t = rep.totals;
    replace(totalsSlot, panel({ title: 'Totals', icon: 'plug', cls: 'wcr-totals', side: h('span', { class: 'faint' }, rep.source || WC_SOURCE) },
      h('div', { class: 'wcr-figs' },
        metric('Energy from the wall', t.energy_kwh, 'energy', { why: 'No session in this period', explain: 'what the supply gave the cars' }),
        metric('Sessions', t.sessions, 'count', { why: 'No session in this period' }),
        metric('Cost of that energy', t.sessions ? costOf(t) : null, null, { why: t.sessions ? 'No price is known for these sessions' : 'No session in this period', explain: t.sessions ? 'at the place\'s price per kWh' : null }),
        metric('Charging efficiency', t.efficiency == null ? null : pct(t.efficiency), null, { why: noEfficiency(rep.cars.reduce((n, c) => n + (c.pack_kwh || 0), 0)), explain: 'pack energy in ÷ wall energy' }))));
  }

  function paintCars() {
    const rows = rep.cars.map((c) => ({ key: c.car, name: c.name, kind: 'car', ...c }));
    // (no row for an unknown car without sessions)
    if (rep.unknown?.sessions) rows.push({ key: 'unknown', name: 'Unknown car', kind: 'unknown', car: null, ...rep.unknown });
    // (the sessions an admin said were none of the cars here)
    if (rep.guest?.sessions) rows.push({ key: 'guest', name: 'Not one of our cars', kind: 'guest', car: null, ...rep.guest });
    const swatch = (r) => h('i', { class: 'wcr-swatch', vars: { '--c': `var(${r.kind === 'car' ? carColor.get(r.car) : UNKNOWN_COLOR})` } });
    const t = dataTable(ctx, {
      title: 'Per car', icon: 'car', label: 'Energy from the Wall Connector per car', rows, csv: false,
      columns: [
        { key: 'name', label: 'Car', sort: true, value: (r) => r.name, render: (r) => h('span', { class: 'wcr-carcell' }, swatch(r), r.kind === 'car'
          ? h('a', { class: 'link', href: state.buildUrl('charges', { car: r.car, period: state.current().period }) }, r.name) : h('span', { class: r.kind === 'unknown' ? 'warn' : 'faint' }, r.name)) },
        { key: 'energy_kwh', label: 'From the wall', num: true, sort: true, value: (r) => r.energy_kwh, render: (r) => format(r.energy_kwh, 'energy') },
        { key: 'sessions', label: 'Sessions', num: true, sort: true, value: (r) => r.sessions, render: (r) => formatNumber(r.sessions) },
        { key: 'share_pct', label: 'Share', num: true, sort: true, value: (r) => r.share_pct, render: (r) => format(r.share_pct, 'percent', { digits: 1 }) },
        { key: 'cost', label: 'Cost', num: true, sort: true, value: (r) => r.cost, render: (r) => costOf(r) || '—' },
        { key: 'efficiency', label: 'Efficiency', num: true, sort: true, value: (r) => r.efficiency ?? -1, render: (r) => (r.efficiency == null ? h('span', { class: 'faint', title: r.kind === 'car' ? noEfficiency(r.pack_kwh) : null }, '—') : pct(r.efficiency)) },
      ],
      sort: { key: 'energy_kwh', dir: 'desc' },
      empty: () => emptyState({ icon: 'car', title: 'No session in this period', text: 'Pick a longer period.' }),
    });
    replace(carsSlot, t.el);
  }

  /* ---------- the chart */
  function paintChart() {
    const bs = rep.buckets;
    const keys = [...rep.cars.map((c) => c.car), ...(rep.unknown?.sessions ? ['unknown'] : []), ...(rep.guest?.sessions ? ['guest'] : [])]
      .filter((k) => bs.some((b) => (b.by_car[k] || 0) > 0));
    const nameOf = (k) => (k === 'unknown' ? 'Unknown car' : k === 'guest' ? 'Not one of our cars' : rep.cars.find((c) => c.car === k)?.name || k);
    const colorOf = (k) => (k === 'unknown' || k === 'guest' ? UNKNOWN_COLOR : carColor.get(k) || '--live');
    const xs = bs.map((_, i) => i);
    // (a bucket starts at midnight in the report's zone, which need not be the page's)
    const repTz = rep.time_zone || 'UTC';
    const label = (i) => {
      const b = bs[i];
      return rep.group === 'week' ? `Week of ${dateTime(b.start_ms, repTz).split(',').slice(0, 2).join(',')}` : dateTime(b.start_ms, repTz).split(',').slice(0, 2).join(',');
    };
    const short = (i) => new Intl.DateTimeFormat(undefined, { timeZone: repTz, month: 'short', day: 'numeric' }).format(bs[i].start_ms);
    const cum = keys.map((_, k) => bs.map((b) => keys.slice(0, k + 1).reduce((a, key) => a + (b.by_car[key] || 0), 0)));
    const box = h('div', { class: 'wcr-chart', role: 'img', 'aria-label': `Energy from the Wall Connector per ${rep.group}, stacked by car` });
    const peakBox = h('div', { class: 'wcr-chart wcr-chart--peak', role: 'img', 'aria-label': `Peak power per ${rep.group}` });
    // (a finger does not point)
    const touch = !!document.documentElement.dataset.phone;
    const dayHint = touch ? `Slide a finger along the chart for a ${rep.group}.` : 'Point at a bar for its day.';
    const peakHint = touch ? 'Slide a finger along the chart for the peak power.' : 'Point at a bar for its peak power.';
    const tempHint = touch ? 'Slide a finger along the chart for the highest temperatures.' : `Point at a ${rep.group} for its highest temperatures.`;
    const read = h('p', { class: 'wcr-readout', 'aria-live': 'polite' }, dayHint);
    const readPeak = h('p', { class: 'wcr-readout', 'aria-live': 'polite' }, peakHint);
    const tempBox = h('div', { class: 'wcr-chart wcr-chart--peak wcr-chart--temp', role: 'img', 'aria-label': `Hottest handle and electronics per ${rep.group}` });
    const readTemp = h('p', { class: 'wcr-readout', 'aria-live': 'polite' }, tempHint);
    const anyTemp = bs.some((b) => TEMPS.some(([k]) => b[k] != null));
    const temps = [h('h3', { class: 'wcr-sub' }, `Hottest per ${rep.group} (${unitLabel('temperature')})`),
      ...(anyTemp ? [h('div', { class: 'legend', role: 'group', 'aria-label': 'Temperatures in the chart' },
        TEMPS.map(([, name, col]) => h('span', { class: 'legend-chip wcr-chip' }, h('i', { class: 'legend-swatch', vars: { '--c': `var(${col})` } }), name))), tempBox, readTemp]
        : [h('p', { class: 'note' }, 'No temperature was read in this period.')])];
    const legend = h('div', { class: 'legend', role: 'group', 'aria-label': 'Cars in the chart' },
      keys.map((k) => h('span', { class: 'legend-chip wcr-chip' }, h('i', { class: 'legend-swatch', vars: { '--c': `var(${colorOf(k)})` } }), h('span', { class: 'name-cut' }, nameOf(k)))));
    const draw = (...inside) => replace(chartSlot, panel({ title: `Energy per ${rep.group}`, icon: 'stats', cls: 'wcr-chart-panel',
      side: h('span', { class: 'wcr-filter' }, h('span', { class: 'faint' }, 'kWh from the wall, by car.'),
        h('span', { class: 'wcr-per' }, h('span', { class: 'faint' }, 'One bar per'), groupSeg)) }, ...inside));
    draw(bs.length && keys.length ? [legend, box, read, h('h3', { class: 'wcr-sub' }, `Peak power (${unitLabel('power')})`), peakBox, readPeak, ...temps]
      : emptyState({ icon: 'stats', title: 'Nothing to draw', text: 'No session in this period.' }));
    if (!bs.length || !keys.length) { ctx.ready(); return; }
    // (the chart's own files did not come: the figures and the sessions are there all the same)
    const noCharts = (e) => {
      if (!ctx.alive()) return;
      draw(errorState(e, { retry: paintChart, home: false, compact: true }));
      ctx.ready();
    };
    loadUPlot().then(() => {
      if (!ctx.alive()) return;
      const uPlot = window.uPlot;
      const axis = () => {
        const c = colors();
        return { show: true, size: rpx(24), gap: rpx(4), stroke: c.axis, font: chartFont(), grid: { show: false }, ticks: { show: false },
          splits: (u) => { const n = xs.length; const step = Math.max(1, Math.ceil(n / Math.max(3, u.width / rpx(70)))); return xs.filter((i) => (n - 1 - i) % step === 0); },
          values: (_, sp) => sp.map((i) => short(i)) };
      };
      const xScale = { time: false, range: () => [-0.6, xs.length - 0.4] };
      mountPlot(box, (width, height) => {
        const bars = uPlot.paths.bars({ size: [0.68, rpx(36), rpx(2)], radius: [0.15, 0], gap: 0 });
        // the tallest stack first: the lower ones are drawn over it
        const order = keys.map((_, k) => k).reverse();
        return {
          width, height, padding: [rpx(10), rpx(26), 0, 0], legend: { show: false },
          cursor: { y: false, points: { show: false }, drag: { x: false, y: false } },
          scales: { x: xScale, y: { range: (_, a, b) => [0, Math.max(1, (b || 0) * 1.12)] } },
          axes: [axis(), valueAxis({ digits: 0, size: 52 })],
          series: [{}, ...order.map((k) => { const col = cssVar(colorOf(keys[k])); return { label: nameOf(keys[k]), stroke: col, fill: hexA(col, 0.85), width: 0, paths: bars, points: { show: false } }; })],
          hooks: { setCursor: [(u) => {
            const i = u.cursor.idx;
            if (i == null || u.cursor.left < 0) { read.textContent = dayHint; return; }
            const b = bs[i];
            replace(read, h('b', null, label(i)), h('span', { class: 'wcr-read-item' }, `${format(b.energy_kwh, 'energy')} in all`),
              ...keys.filter((k) => b.by_car[k]).map((k) => h('span', { class: 'wcr-read-item' }, h('i', { class: 'wcr-swatch', vars: { '--c': `var(${colorOf(k)})` } }), `${nameOf(k)} ${format(b.by_car[k], 'energy')}`)));
          }] },
        };
      }, [xs, ...keys.map((_, k) => cum[keys.length - 1 - k])], ctx);
      mountPlot(peakBox, (width, height) => {
        const col = cssVar('--c-power');
        const bars = uPlot.paths.bars({ size: [0.5, rpx(24), rpx(2)], radius: [0.15, 0], gap: 0 });
        return {
          width, height, padding: [rpx(10), rpx(26), 0, 0], legend: { show: false },
          cursor: { y: false, points: { show: false }, drag: { x: false, y: false } },
          scales: { x: xScale, y: { range: (_, a, b) => [0, Math.max(1, (b || 0) * 1.12)] } },
          axes: [axis(), valueAxis({ digits: 0, size: 52 })],
          series: [{}, { label: 'Peak power', stroke: col, fill: hexA(col, 0.8), width: 0, paths: bars, points: { show: false } }],
          hooks: { setCursor: [(u) => {
            const i = u.cursor.idx;
            if (i == null || u.cursor.left < 0) { readPeak.textContent = peakHint; return; }
            replace(readPeak, h('b', null, label(i)), h('span', { class: 'wcr-read-item' }, bs[i].power_peak_kw ? `${format(bs[i].power_peak_kw, 'power')} at most` : 'no session'));
          }] },
        };
      }, [xs, bs.map((b) => b.power_peak_kw || null)], ctx);
      if (anyTemp) {
        mountPlot(tempBox, (width, height) => {
          const dot = rpx(xs.length > 120 ? 3 : 6);
          return {
            width, height, padding: [rpx(10), rpx(26), 0, 0], legend: { show: false },
            cursor: { y: false, points: { size: rpx(9), width: rpx(2), stroke: colors().cursor }, drag: { x: false, y: false } },
            // (a temperature has no zero to start from: the axis is fitted to what was read)
            scales: { x: xScale, y: { range: (_, a, b) => { const pad = Math.max(3, ((b ?? 0) - (a ?? 0)) * 0.15); return [(a ?? 0) - pad, (b ?? 0) + pad]; } } },
            axes: [axis(), valueAxis({ digits: 0, size: 52 })],
            // (a day without a session breaks the line: its temperature is not known)
            series: [{}, ...TEMPS.map(([, name, c]) => { const col = cssVar(c); return { label: name, stroke: col, width: rpx(2), spanGaps: false, points: { show: true, space: 0, size: dot, width: 0, stroke: col, fill: col } }; })],
            hooks: { setCursor: [(u) => {
              const i = u.cursor.idx;
              if (i == null || u.cursor.left < 0) { readTemp.textContent = tempHint; return; }
              const known = TEMPS.filter(([k]) => bs[i][k] != null);
              replace(readTemp, h('b', null, label(i)), ...(known.length
                ? known.map(([k, name, c]) => h('span', { class: 'wcr-read-item' }, h('i', { class: 'wcr-swatch', vars: { '--c': `var(${c})` } }), `${name} ${format(bs[i][k], 'temperature')}`))
                : [h('span', { class: 'wcr-read-item' }, bs[i].power_peak_kw ? 'no temperature' : 'no session')]));
            }] },
          };
        }, [xs, ...TEMPS.map(([k]) => toUnits(bs.map((b) => b[k] ?? null), 'temperature'))], ctx);
      }
      ctx.ready();
    }, noCharts);
  }

  /* ---------- the sessions */
  // why no car could be told (given only to an account that sees every car)
  const WHY = {
    no_charge: 'No car\'s AC charge or live charging fits this session.',
    several: 'Several cars charged then alike: their power and energy do not tell them apart. Pick the one it was.',
  };
  // how the car was told, beside it
  function how(s) {
    if (s.car_by === 'auto') return h('span', { class: 'tag tag--plain', title: 'Found from the cars\' charges (and, while it goes on, their live charging): no admin said it' }, 'auto');
    if (!s.car && s.unknown_why) return h('span', { class: 'faint wcr-why', title: WHY[s.unknown_why] || '' }, s.unknown_why === 'several' ? (admin ? 'several cars fit, pick one' : 'several cars fit') : 'no matching charge found');
    return null;
  }
  function carCell(s) {
    if (!admin) {
      if (s.guest) return h('span', { class: 'faint' }, 'Not one of our cars');
      return s.car ? h('span', null, s.car_name || s.car, ' ', how(s)) : h('span', null, h('span', { class: 'warn' }, 'Unknown car'), ' ', how(s));
    }
    const opts = [];
    // (a car found without an admin can be taken back too: it is worked out again from the charges)
    if (s.assigned || !s.car || s.car_by === 'auto') opts.push(h('option', { value: '' }, s.car || s.guest ? 'Work it out again' : 'Unknown car'));
    for (const c of fleet) opts.push(h('option', { value: c.id, selected: c.id === s.car }, c.name));
    if (s.car && !fleet.some((c) => c.id === s.car)) opts.push(h('option', { value: s.car, selected: true }, s.car_name || s.car));
    // a guest's car: none of the cars here (no car is looked for again)
    opts.push(h('option', { value: 'none' }, 'Not one of our cars'));
    const sel = h('select', { class: 'select wcr-assign', 'aria-label': `Car of the session at ${dateTime(s.start_ms, tz)}` }, opts);
    sel.value = s.guest ? 'none' : s.car || '';
    sel.addEventListener('change', async () => {
      sel.disabled = true;
      try {
        await ctx.api.put(`integrations/wall-connectors/${enc(s.connector)}/sessions/${enc(s.session)}/car`, { car: sel.value || null });
        flash(sel.value === 'none' ? 'Set as none of your cars: no car is looked for again.' : sel.value ? 'Car set for that session.' : 'It is worked out from the charges again.');
        await load();
      } catch (e) { if (e?.name !== 'AbortError') flash(errorWords(e).text, { kind: 'error' }); sel.disabled = false; }
    });
    return h('span', { class: 'wcr-carpick' }, sel, s.assigned ? h('span', { class: 'tag tag--plain', title: 'Set by an admin; "Work it out again" gives it back to the charges' }, 'by hand') : how(s));
  }
  function paintSessions() {
    const many = new Set(rep.items.map((s) => s.connector)).size > 1 || (!connector && rep.connectors.length > 1);
    const t = dataTable(ctx, {
      title: 'Sessions', icon: 'bolt', label: 'Wall Connector sessions', rows: rep.items, csv: false, box: 'Wall Connector sessions', side: csvSlot,
      note: `Each line is one plug-in at a Wall Connector, with what the wall gave and what went into the pack. The car is found from the cars' charges at that time (and, while a session goes on, from the car charging now); "auto" marks it. ${admin ? 'A session no car could be told for is "Unknown car", with why: pick the car it was. ' : ''}`,
      columns: [
        { key: 'start', label: 'Start', sort: true, value: (s) => s.start_ms, render: (s) => (s.car && s.charge && !s.in_progress
          ? h('a', { class: 'link nowrap', href: state.buildUrl('charge', { car: s.car, charge: s.charge }), title: 'Open the charge' }, dateTime(s.start_ms, tz))
          : h('span', { class: 'nowrap' }, dateTime(s.start_ms, tz))) },
        { key: 'end', label: 'End', sort: true, value: (s) => s.end_ms ?? Infinity, render: (s) => (s.end_ms ? h('span', { class: 'nowrap' }, dateTime(s.end_ms, tz)) : h('span', { class: 'tag tag--warm' }, 'Under way')) },
        many ? { key: 'connector', label: 'Connector', sort: true, value: (s) => s.connector_name, render: (s) => s.connector_name } : null,
        { key: 'car', label: 'Car', sort: true, value: (s) => s.car_name || '~', render: carCell },
        { key: 'energy_kwh', label: 'From the wall', num: true, sort: true, value: (s) => s.energy_kwh, render: (s) => format(s.energy_kwh, 'energy') },
        { key: 'pack_kwh', label: 'Into the pack', num: true, sort: true, value: (s) => s.pack_kwh ?? -1, render: (s) => (s.pack_kwh == null ? h('span', { class: 'faint' }, '—') : format(s.pack_kwh, 'energy')) },
        { key: 'efficiency', label: 'Efficiency', num: true, sort: true, value: (s) => s.efficiency ?? -1, render: (s) => (s.efficiency == null ? h('span', { class: 'faint' }, '—') : pct(s.efficiency)) },
        { key: 'current_peak_a', label: 'Peak current', num: true, sort: true, value: (s) => s.current_peak_a ?? -1, render: (s) => (s.current_peak_a == null ? '—' : format(s.current_peak_a, 'current')) },
        { key: 'phases', label: 'Phases', num: true, sort: true, value: (s) => s.phases ?? 0, render: (s) => (s.phases == null ? '—' : formatNumber(s.phases)) },
        { key: 'handle_temp_max_c', label: 'Hottest handle', num: true, sort: true, value: (s) => s.handle_temp_max_c ?? -Infinity, render: (s) => (s.handle_temp_max_c == null ? '—' : format(s.handle_temp_max_c, 'temperature')) },
        { key: 'pcba_temp_max_c', label: 'Hottest electronics', num: true, sort: true, value: (s) => s.pcba_temp_max_c ?? -Infinity, render: (s) => (s.pcba_temp_max_c == null ? '—' : format(s.pcba_temp_max_c, 'temperature')) },
        { key: 'cost', label: 'Cost', num: true, sort: true, value: (s) => s.cost ?? -1, render: (s) => costOf(s) || '—' },
      ].filter(Boolean),
      sort: { key: 'start', dir: 'desc' },
      empty: () => emptyState({ icon: 'bolt', title: 'No session in this period', text: 'Pick a longer period, or another Wall Connector.' }),
    });
    replace(sessionsSlot, t.el);
  }

  /* ---------- the connectors */
  // what changes by itself of a connector while the page is open: its state, when it was last read, its temperatures
  // (each drawn again only when it says something else)
  const liveParts = new Map();
  function partsOf(c) {
    const p = { state: h('span', { class: 'wcr-live' }), last: h('span', { class: 'faint' }), age: h('span', { class: 'faint' }), figs: h('div', { class: 'wcr-temps-figs' }), was: {} };
    p.temps = c.temps && c.state !== 'no_api' ? h('div', { class: 'wcr-temps', role: 'group', 'aria-label': `Temperatures of ${c.name}` },
      h('p', { class: 'wcr-temps-head' }, h('b', null, 'Temperatures'), p.age), p.figs) : null;
    liveParts.set(c.id, p);
    return p;
  }
  function paintLive(c) {
    const p = liveParts.get(c.id);
    if (!p) return;
    const draw = (what, key, f) => { if (p.was[what] !== key) { p.was[what] = key; f(); } };
    const st = WC_STATE[c.state] || [c.state, 'plain', ''];
    draw('state', c.state, () => replace(p.state, pill(st[0], { tone: st[1] })));
    const last = c.last_contact_ms ? `last read ${ago(c.last_contact_ms)}` : '';
    draw('last', last, () => { p.last.textContent = last; });
    p.last.title = c.last_contact_ms ? dateTime(c.last_contact_ms, tz) : '';
    const t = c.temps;
    if (!t || !p.temps) return;
    const old = t.at_ms != null && ctx.api.now() - t.at_ms > FRESH_MS;
    const age = t.at_ms == null ? 'not read yet' : ctx.api.now() - t.at_ms < JUST_MS ? 'now' : `as read ${ago(t.at_ms)}`;
    draw('age', age, () => { p.age.textContent = age; });
    p.temps.classList.toggle('is-old', old);
    draw('figs', [t.handle_c, t.pcba_c, t.mcu_c].join(), () => replace(p.figs,
      metric('Handle', t.handle_c, 'temperature', { size: 'sm' }),
      metric('Electronics', t.pcba_c, 'temperature', { size: 'sm' }),
      metric('Processor', t.mcu_c, 'temperature', { size: 'sm' })));
  }
  let reading = false;
  async function readLive() {
    if (reading || document.hidden || !liveParts.size) return;
    reading = true;
    try {
      const got = await ctx.api.get(LIVE_PATH, connector ? { connector } : {});
      if (!ctx.alive()) return;
      let api = false; // one that had no API answers now (another one at its address), or the other way round
      for (const x of got.connectors || []) {
        const c = rep.connectors.find((y) => y.id === x.id);
        if (!c) continue;
        if ((c.state === 'no_api') !== (x.state === 'no_api')) api = true;
        Object.assign(c, { state: x.state, last_contact_ms: x.last_contact_ms, temps: x.temps });
      }
      if (api) paintConnectors();
    } catch { /* (the ages below go on counting from the last answer) */ } finally { reading = false; }
    if (ctx.alive()) for (const c of rep.connectors) paintLive(c);
  }

  function paintConnectors() {
    liveParts.clear();
    replace(connSlot, panel({ title: rep.connectors.length === 1 ? 'The Wall Connector' : 'The Wall Connectors', icon: 'plug', cls: 'wcr-conns',
      side: admin ? h('a', { class: 'link', href: SETTINGS() }, 'Settings') : null },
    h('div', { class: 'wcr-conn-list' }, rep.connectors.map((c) => {
      const l = c.lifetime;
      const p = partsOf(c);
      paintLive(c);
      return h('div', { class: 'wcr-conn', dataset: { connector: c.id } },
        h('div', { class: 'wcr-conn-head' }, h('h3', null, c.name), p.state,
          c.place ? h('span', { class: 'faint' }, c.place.name) : null,
          p.last),
        (c.alerts || []).length ? h('div', { class: 'wc-alerts' }, c.alerts.map((a) => h('p', { class: 'wc-alert', role: 'alert' }, icon('warn', 'ico--sm'), h('span', null, h('b', null, 'Alert: '), a)))) : null,
        c.thermal_foldbacks_since_added ? h('p', { class: 'wc-alert' }, icon('warn', 'ico--sm'), h('span', null, `It slowed charging for heat ${c.thermal_foldbacks_since_added} ${c.thermal_foldbacks_since_added === 1 ? 'time' : 'times'} since it was added (a thermal foldback).`)) : null,
        p.temps,
        l ? h('div', { class: 'wcr-life' },
          metric('Energy, lifetime', l.energy_kwh, 'energy', { size: 'sm' }),
          metric('Charge starts', l.charge_starts, 'count', { size: 'sm' }),
          metric('Contactor cycles', l.contactor_cycles, 'count', { size: 'sm' }),
          metric('Connector cycles', l.connector_cycles, 'count', { size: 'sm' }),
          metric('Thermal foldbacks', l.thermal_foldbacks, 'count', { size: 'sm', cls: l.thermal_foldbacks > 0 ? 'wc-warn' : null }),
          metric('Alerts', l.alert_count, 'count', { size: 'sm' }),
          metric('Charging time', l.charging_time_s != null ? dur(l.charging_time_s * 1000) : null, null, { size: 'sm', why: '—' }))
          : h('p', { class: 'note' }, c.state === 'no_api' ? 'A Gen 2 Wall Connector has no API, so its temperatures and counters cannot be read.' : 'No lifetime counters read yet.'));
    })),
    h('p', { class: 'note' }, `The connector's own counters, ${WC_SOURCE.replace('Data from', 'from')}. Read over plain HTTP on the local network; nothing here changes the Wall Connector.`)));
  }

  paint();
  ctx.every(LIVE_MS, readLive);
  ctx.on(document, 'visibilitychange', readLive);
  // (a burst loads once, and words that keep coming, as in a rebuild, never put it off)
  let rowsT = 0;
  ctx.events('rows', (ev) => {
    if (rowsT || !(ev.data?.kinds || []).includes('charges')) return;
    rowsT = setTimeout(() => { rowsT = 0; if (!ctx.alive()) return; ctx.movePeriod(); load(); }, 2000);
  });
  ctx.onCleanup(() => clearTimeout(rowsT));
}
