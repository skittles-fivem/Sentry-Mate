// Charts on uPlot (vendor/uplot, loaded on first use). Canvases draw in device pixels, so:
// - a chart fills a box that CSS sizes in rem; it follows the box (ResizeObserver);
// - it is built again when the pixel ratio or the Interface size changes (uPlot draws text, lines and
//   gaps in pixels and takes its pixel ratio when it is built), and after other root-size changes once
//   they settle; a rebuild keeps the cursor where it was;
// - sizes handed to uPlot come from rpx() (px at the 16 px design size -> px now), so chart text keeps
//   the 10 px floor and grows with the interface;
// - colours come from the theme's CSS custom properties, read again on every build (a theme change
//   rebuilds the chart).
// Values are converted to the person's units here (shared/units.js convert), and null stays null, so a
// line breaks where there was no data instead of carrying a value across unknown time.

import { convert, unitLabel, format } from '../shared/units.js';
import { formatTime, formatDate, formatDateTime } from '../shared/time.js';
import { cssVar, styleSheet } from '../shared/dom.js';
import { formatNumber } from '../shared/i18n.js';
import { rpx, onChange, onTheme, uplotRatio } from './display.js';
import { whenNear } from '../shared/lazy.js';

let load = null;
/**
 * Load uPlot once (its script and its style sheet, both relative to this file); resolves to window.uPlot once the
 * style sheet applies too, so no chart is laid out without it. Pages without a chart never load either. A script that
 * did not come (a connection that dropped) is asked for twice more before a chart is given up.
 */
export function loadUPlot() {
  load ??= Promise.all([
    window.uPlot ? window.uPlot : new Promise((resolve, reject) => {
      const waits = [500, 3000];
      const ask = () => {
        const s = document.createElement('script');
        s.src = new URL('../vendor/uplot/uPlot.iife.min.js', import.meta.url).href;
        s.onload = () => { uplotRatio.release(); resolve(window.uPlot); };
        s.onerror = () => {
          uplotRatio.release();
          s.remove();
          if (waits.length) { setTimeout(ask, waits.shift()); return; }
          load = null;
          reject(new Error('The chart library did not load.'));
        };
        uplotRatio.capture(); // uPlot asks for its pixel-ratio media query while its script runs
        document.head.append(s);
      };
      ask();
    }),
    styleSheet(new URL('../vendor/uplot/uPlot.min.css', import.meta.url).href, { first: true }),
  ]).then(([u]) => u);
  return load;
}

/** The font for axis text: whole pixels, never under 10 px. */
export const chartFont = (size = 11, weight = 500) => `${weight} ${Math.max(10, Math.round(rpx(size)))}px "SM Inter"`;

/** A colour with alpha: '#3FE0D0' or 'rgb(...)' -> rgba. */
export function hexA(color, a) {
  const c = String(color).trim();
  const m = /^#([0-9a-f]{6})$/i.exec(c);
  if (m) { const n = parseInt(m[1], 16); return `rgba(${(n >> 16) & 255}, ${(n >> 8) & 255}, ${n & 255}, ${a})`; }
  const r = /^rgba?\(([^)]+)\)$/i.exec(c);
  if (r) { const p = r[1].split(',').map((x) => x.trim()); return `rgba(${p[0]}, ${p[1]}, ${p[2]}, ${a})`; }
  return c;
}

/** Theme colours for charts, read now. */
export const colors = () => ({
  axis: cssVar('--text-3'), grid: cssVar('--chart-grid'), zero: cssVar('--chart-zero'), cursor: cssVar('--bg-1'),
  text: cssVar('--text'), live: cssVar('--live'), warm: cssVar('--warm'),
});

/**
 * A uPlot chart that fills its box: make(width, height) returns the uPlot options (called again on
 * every build), data is uPlot's [x, ...ys]. onBuild(u) runs after each build. Cleaned up with the page.
 * A chart below the fold is built when it comes within a screen of view (shared/lazy.js); its box has its
 * height from CSS already, so nothing moves. Until then u is null and setData keeps the newest data.
 * label: what the chart shows, for a screen reader (the box gets role="img" and this aria-label); without one the
 * name is made from the nearest panel or chart title and the names of the series. Returns { get u(), setData(data) }.
 */
export function mountPlot(target, make, data, ctx, onBuild = null, label = null) {
  const uPlot = window.uPlot;
  // a chart drawn again into the same box (a live refresh) takes the old one's place at once, never a second one under it
  const again = !!target.__smPlot;
  target.__smPlot?.destroy();
  let u = null, later = 0, cur = data, ro = null, off = null, offTheme = null;
  const box = () => ({ width: Math.max(10, Math.floor(target.clientWidth)), height: Math.max(10, Math.floor(target.clientHeight)) });
  const cursorAt = () => (u && u.cursor.idx != null && u.cursor.left >= 0 ? { x: u.posToVal(u.cursor.left, 'x'), fy: u.cursor.top / Math.max(1, u.over.clientHeight) } : null);
  const putCursor = (c) => { if (c) requestAnimationFrame(() => { if (u) u.setCursor({ left: u.valToPos(c.x, 'x'), top: c.fy * u.over.clientHeight }); }); };
  const build = () => {
    if (!target) return; // taken down
    clearTimeout(later);
    const c = cursorAt();
    u?.destroy();
    const { width, height } = box();
    u = new uPlot(inZone(make(width, height), width), cur, target);
    nameChart(target, label, u);
    onBuild?.(u);
    putCursor(c);
  };
  const start = () => {
    build();
    keepTapReadout(target);
    ro = new ResizeObserver(() => {
      if (!u) return;
      const { width, height } = box();
      if (width !== u.width || height !== u.height) { const c = cursorAt(); u.setSize({ width, height }); putCursor(c); }
    });
    ro.observe(target);
    off = onChange((ev) => {
      if (ev.dprChanged || ev.sizeChanged) build();
      else { clearTimeout(later); later = setTimeout(build, 150); }
    });
    offTheme = onTheme(() => build());
  };
  let cancelNear = null;
  if (again) start(); else cancelNear = whenNear(target, start);
  // (taken down before the page is left, as on a live refresh: nothing of the chart is held on to, though the
  // page's clean-up list still names this function)
  const destroy = () => {
    if (!target) return;
    cancelNear?.(); clearTimeout(later); ro?.disconnect(); off?.(); offTheme?.(); u?.destroy(); u = null;
    cancelNear = ro = off = offTheme = null;
    ctx.dropCleanup?.(destroy); // (an Overview left open draws its charts again every few minutes)
    if (target.__smPlot === plot) delete target.__smPlot;
    target = null; make = null; cur = null; data = null; onBuild = null;
  };
  ctx.onCleanup(destroy);
  const plot = { get u() { return u; }, setData(d) { cur = d; u?.setData(d); }, rebuild: () => { if (u) build(); }, destroy };
  target.__smPlot = plot;
  return plot;
}

// A chart over a timeAxis() of a zone: its lines stand on that zone's hours and days (uPlot's own are the browser's), and
// the label of the last one has room at the right edge. Charts stacked over each other all have it, so they stay in line.
function inZone(opts, width) {
  const x = opts.axes?.[0];
  if (!x?.zone) return opts;
  opts.tzDate ??= (t) => window.uPlot.tzDate(new Date(t * 1000), x.zone);
  if (Array.isArray(opts.padding) && !opts.axes.some((a) => a.side === 1)) opts.padding[1] = Math.max(opts.padding[1] ?? 0, x.edge(width));
  return opts;
}

// The chart's name for a screen reader: the page's label, else the nearest title and the series it draws.
function nameChart(box, label, u) {
  let name = label;
  if (!name) {
    const near = box.closest('.panel, section, .habit-block, .chart-card')?.querySelector('.chart-title, .panel-title, h2, h3');
    const series = (u?.series || []).slice(1).map((x) => x.label).filter((x) => typeof x === 'string' && x);
    name = [near?.textContent.trim(), series.length ? series.join(', ') : null].filter(Boolean).join(': ') || 'Chart';
  }
  box.setAttribute('role', 'img');
  box.setAttribute('aria-label', name);
}

// A tap on a touch screen fires mousemove, mousedown, mouseup, click and then mouseleave at once; uPlot hides
// its cursor on that mouseleave, so the value tapped would vanish. Within a second of a touch the mouseleave
// is stopped on its way down (capture on the chart's box), and the cursor and its readout stay where tapped.
function keepTapReadout(target) {
  if (target.__smTap) return;
  target.__smTap = true;
  let touched = 0;
  target.addEventListener('pointerdown', (e) => { if (e.pointerType === 'touch') touched = performance.now(); }, true);
  target.addEventListener('mouseleave', (e) => { if (performance.now() - touched < 1000) e.stopImmediatePropagation(); }, true);
  slideToRead(target);
}

// A finger slid sideways reads the chart as a mouse moved over it does: each of its moves is given to uPlot as a
// mousemove, and nothing is pressed, so no charge opens and no span is selected. (Up and down scrolls the page and two
// fingers zoom it: app.css, .u-over's touch-action.) The value stays when the finger is lifted, as after a tap.
const SLIDE_PX = 6;
function slideToRead(target) {
  let finger = null; // the one finger that is down: { id, x, y, on: it slides }
  target.addEventListener('pointerdown', (e) => {
    if (e.pointerType === 'touch') finger = e.isPrimary && e.target.closest?.('.u-over') ? { id: e.pointerId, x: e.clientX, y: e.clientY, on: false } : null;
  }, true);
  target.addEventListener('pointermove', (e) => {
    if (!finger || e.pointerId !== finger.id) return;
    const over = target.querySelector('.u-over');
    if (!over) return;
    if (!finger.on) {
      const dx = Math.abs(e.clientX - finger.x), dy = Math.abs(e.clientY - finger.y);
      if (dx < SLIDE_PX || dx <= dy) return;
      finger.on = true;
      target.__smPlot?.u?.syncRect(); // (where the chart stands now: no mouse came in, which is when uPlot looks)
    }
    // past the chart's edge the value at the edge stays
    const r = over.getBoundingClientRect(), within = (v, a, b) => Math.min(Math.max(v, a), b);
    over.dispatchEvent(new MouseEvent('mousemove', { clientX: within(e.clientX, r.left, r.right - 1), clientY: within(e.clientY, r.top, r.bottom - 1) }));
  }, { capture: true, passive: true });
  for (const end of ['pointerup', 'pointercancel']) target.addEventListener(end, () => { finger = null; }, true);
}

/** Time ticks that read as whole minutes and hours (seconds). Those between days and months give a narrow chart (a phone)
    more than one date; those of several months and a year give a long period any at all. */
export const TIME_INCRS = [60, 300, 600, 900, 1800, 3600, 7200, 10800, 21600, 43200, 86400, 172800, 259200, 345600, 604800, 1209600, 2592000,
  5184000, 7776000, 15552000, 31536000];

/**
 * An x axis of times in the car's zone: labels '5:30 PM' within a day, dates for longer spans, with the time
 * ('Dec 3, 6:00 PM') where the grid lines are less than a day apart.
 * opts.show false draws the grid without labels (charts stacked over one that shows them).
 */
export function timeAxis(tz, { show = true, spanMs = null } = {}) {
  const c = colors();
  const long = spanMs != null && spanMs > 2 * 86400000;
  const years = spanMs != null && spanMs > 300 * 86400000; // (the same date comes twice: its year is named)
  const label = (t, incr) => (!long ? formatTime(t * 1000, tz)
    : (incr < 86400 ? formatDateTime : formatDate)(t * 1000, tz, { weekday: false, year: years }));
  // room for a label: a date with its time is the widest, and only comes where half a day has the room of a date. On a
  // narrow chart (a phone) the dates stand closer: 90 days there would else have a line every other month, so one date
  const space = (u, axis, min, max, px) => {
    if (!long) return rpx(84);
    const date = px >= rpx(400) ? 96 : years ? 84 : 72;
    return rpx((px * 43200) / (max - min) >= rpx(date) ? 120 : date);
  };
  return {
    // (for mountPlot, see inZone: half the widest label)
    zone: tz || null, edge: (width) => rpx(long && (width * 43200000) / spanMs >= rpx(96) ? 44 : years ? 34 : 26),
    stroke: c.axis, font: chartFont(), grid: { stroke: c.grid, width: 1 }, ticks: { show: false },
    gap: rpx(6), space, size: show ? rpx(26) : rpx(2), incrs: TIME_INCRS,
    values: (u, v, axis, room, incr) => v.map((t) => (show ? label(t, incr) : '')),
  };
}

/** The decimals the numbers of an axis need so that lines `incr` apart never read the same: at least `digits`, at most 3. */
export function axisDigits(incr, digits = 0) {
  let d = Math.min(digits, 3);
  while (d < 3 && Math.abs(Math.round(incr * 10 ** d) - incr * 10 ** d) > 1e-6) d++;
  return d;
}

/** A y axis with plain numbers (the unit is in the chart's label). */
export function valueAxis({ digits = 0, size = 52, space = 30 } = {}) {
  const c = colors();
  return {
    stroke: c.axis, font: chartFont(), grid: { stroke: c.grid, width: 1 }, ticks: { show: false },
    gap: rpx(8), size: rpx(size), space: rpx(space),
    values: (u, v, axis, room, incr) => { const maximumFractionDigits = axisDigits(incr || 1, digits); return v.map((n) => formatNumber(n, { maximumFractionDigits })); },
  };
}

/** A vertical gradient fill for an area under a line. */
export function areaFill(color, a0 = 0.26, a1 = 0.01) {
  return (u) => {
    const { top, height } = u.bbox;
    const g = u.ctx.createLinearGradient(0, top, 0, top + height);
    g.addColorStop(0, hexA(color, a0)); g.addColorStop(1, hexA(color, a1));
    return g;
  };
}

/** Convert a column of API values to the person's units (null stays null). */
export const toUnits = (values, kind) => (kind ? values.map((v) => (v == null ? null : convert(v, kind))) : values.slice());

/**
 * One line chart on a time axis, filling target (sized by CSS):
 *   await timeChart(el, ctx, { tz, t_ms, series: [{ label, values, kind, color: '--c-soc', area: true }],
 *     range: [0, 100], showX: true, sync: 'drive-1', onCursor(i) })
 * kind converts values to the person's units. Several series share the y axis. Returns the plot handle.
 */
export async function timeChart(target, ctx, opts) {
  await loadUPlot();
  if (!ctx.alive()) return null;
  const { tz, t_ms, series, showX = true, range = null, sync = null, onCursor = null, digits = 0, onBuild = null, label = null } = opts;
  const x = t_ms.map((t) => t / 1000);
  const ys = series.map((s) => toUnits(s.values, s.kind));
  const spanMs = t_ms.length ? t_ms[t_ms.length - 1] - t_ms[0] : 0;
  const make = (width, height) => {
    const c = colors();
    return {
      width, height,
      padding: [rpx(10), rpx(14), showX ? 0 : rpx(6), 0],
      legend: { show: false },
      cursor: {
        ...(sync ? { sync: { key: sync, setSeries: false } } : {}),
        drag: { x: !!opts.zoom, y: false, setScale: false },
        points: { size: rpx(8), width: rpx(2), stroke: c.cursor },
      },
      select: { show: !!opts.zoom },
      scales: { x: { time: true }, y: range ? { range: () => range } : { auto: true } },
      axes: [timeAxis(tz, { show: showX, spanMs }), valueAxis({ digits })],
      series: [{}, ...series.map((s) => {
        const color = cssVar(s.color || '--live');
        return { label: s.label, stroke: color, width: rpx(s.width ?? 2), points: { show: false }, fill: s.area ? areaFill(color) : undefined, spanGaps: false };
      })],
      hooks: {
        setCursor: onCursor ? [(u) => onCursor(u.cursor.idx == null || u.cursor.left < 0 ? null : u.cursor.idx, u)] : [],
        ...(opts.zoom ? { setSelect: [(u) => {
          if (u.select.width < rpx(6)) return;
          const a = u.posToVal(u.select.left, 'x'), b = u.posToVal(u.select.left + u.select.width, 'x');
          u.setSelect({ left: 0, top: 0, width: 0, height: 0 }, false);
          opts.zoom(a * 1000, b * 1000);
        }] } : {}),
      },
    };
  };
  return mountPlot(target, make, [x, ...ys], ctx, onBuild, label);
}

/**
 * Bars per day (or any bucket): await barChart(el, ctx, { t_ms, values, kind, color, tz, onCursor, scale }).
 * One bar per value at its time; labels are dates in the zone. scale: true writes the values up the left side.
 */
export async function barChart(target, ctx, { t_ms, values, kind = null, color = '--live', tz, onCursor = null, label = null, scale = false }) {
  const uPlot = await loadUPlot();
  if (!ctx.alive()) return null;
  const xs = t_ms.map((t) => t / 1000);
  const ys = toUnits(values, kind);
  const make = (width, height) => {
    const c = colors();
    const col = cssVar(color);
    return {
      width, height,
      // (half a date at either side: the first and the last bar may stand at the very edge)
      padding: [rpx(8), rpx(22), 0, scale ? 0 : rpx(22)], legend: { show: false },
      cursor: { y: false, points: { show: false }, drag: { x: false, y: false } },
      scales: { x: { time: false, range: (_, a, b) => [a - 43200, b + 43200] }, y: { range: (_, a, b) => [0, Math.max(1, b * 1.12)] } },
      axes: [
        {
          // (with values up the side, their 0 stands at the corner: the dates keep clear of it)
          show: true, size: rpx(scale ? 26 : 20), gap: rpx(scale ? 8 : 2), stroke: c.axis, font: chartFont(), grid: { show: false }, ticks: { show: false },
          splits: (u) => { const n = xs.length; const step = Math.max(1, Math.ceil(n / Math.max(4, u.width / rpx(110)))); return xs.filter((_, i) => (n - 1 - i) % step === 0); },
          values: (_, sp) => sp.map((v) => formatDate(v * 1000, tz, { weekday: false, year: false })),
        },
        scale ? valueAxis({ size: 44 }) : { show: false },
      ],
      series: [{}, { stroke: col, fill: hexA(col, 0.75), width: 0, paths: uPlot.paths.bars({ size: [0.62, rpx(18), rpx(2)], radius: [0.3, 0], gap: 1 }), points: { show: false } }],
      hooks: { setCursor: onCursor ? [(u) => onCursor(u.cursor.idx)] : [] },
    };
  };
  return mountPlot(target, make, [xs, ys], ctx, null, label);
}

/** '12.4 mi' for a chart readout. */
export const readout = (v, kind, digits) => format(v, kind, digits != null ? { digits } : {});
export { unitLabel };
