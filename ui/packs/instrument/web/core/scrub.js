// A scrollable timeline: lanes of signals stacked on one time axis that you drag, wheel or pinch.
//
//   const tl = mountScrub(el, ctx, {
//     tz,                                  // the car's time zone (the axis and the readout)
//     view: [from_ms, to_ms],              // what is shown first
//     bounds: [min_ms, max_ms],            // the view never leaves it
//     maxSpanMs: 14 * 86400000,            // the widest view (default 14 days; the narrowest is 5 minutes)
//     lanes: [{ id, label, type: 'bands' | 'line', kind, unit, color, digits, range }],
//     load(from_ms, to_ms, points, signal) // -> { [laneId]: { t_ms, values, min, max, bucket_ms }   (a line)
//                                          //               | { changes, value_names, thinned } }    (bands)
//     onView(from, to),                    // the view settled after the person moved it
//     label,                               // what the chart shows, for a screen reader
//   });
//   tl.setView(a, b); tl.setLanes(lanes); tl.reload(); tl.getView(); tl.destroy(); await tl.ready;
//
// Lanes. 'line' is a number series: its mean as a line and a faint envelope from each bucket's minimum to its
// maximum (a spike of one bucket survives any zoom), breaking where a bucket is empty, with its own y range (or
// lane.range), a small y label on the left and the unit in the title. kind (a unit kind of shared/units.js) converts
// the values to the person's units. 'bands' is a named signal: coloured segments between its change points (one
// colour per raw value, from the --scrub-N theme colours), a gap where the value is null, each labelled with its
// name when it fits. A lane's title shows the value (or name) at the cursor.
//
// Data. One canvas draws all lanes, so panning and zooming redraw from what is loaded at once (60 fps, nothing
// fetched per frame). load() is asked for the view plus a span on each side, about 3 points per pixel of the
// canvas' width over three spans, and again only when the view leaves what was loaded or the loaded buckets are
// coarser than about 2 px (after 250 ms of rest; a request that is no longer wanted is aborted through the signal).
// Errors show inline with Try again. Nothing here throws.
//
// Moving: drag (mouse or one finger) pans; the wheel zooms around the pointer when the page was not just scrolled
// (a wheel that scrolls the page over the chart goes on scrolling it); a trackpad's sideways scroll pans, ctrl+wheel
// (a trackpad pinch) zooms; two fingers pinch. On touch only horizontal moves are the chart's (touch-action: pan-y),
// so a vertical swipe still scrolls the page. Buttons: earlier, later, zoom out, zoom in, presets. On the focused
// chart: left and right pan, + and - zoom. A tap or hover puts a cursor with every lane's value.
//
// The arithmetic is in core/scrubmath.js (pure); the styles are in app.css (.scrub).

import { h } from '../shared/dom.js';
import { convert, format, onUnitsChange, unitLabel } from '../shared/units.js';
import { formatNumber } from '../shared/i18n.js';
import { formatDateTime } from '../shared/time.js';
import { whenNear } from '../shared/lazy.js';
import { icon } from './icons.js';
import { rpx, dpr, onChange, onTheme } from './display.js';
import { colors, chartFont, hexA } from './chart.js';
import { errorWords } from './states.js';
import {
  HOUR, DAY, MIN_SPAN, DEFAULT_MAX_SPAN, limitsOf, clampView, zoomAt, panBy, withSpan, pinchView, ticks,
  niceRange, reduceSeries, sampleAt, bandSegments, valueAt, paletteIndex, bucketOf,
} from './scrubmath.js';

const LANE_COLORS = ['--c-power', '--c-soc', '--live', '--warm', '--c-regen', '--c-charge', '--c-speed'];
// lane sizes in rem (the stage's height in CSS is the sum, so the page does not move when the canvas is drawn)
const REM = { top: 0.25, line: 6.25, bands: 3.5, gap: 0.5, axis: 1.875, strip: 1.25 };
const PRESETS = [['1 h', HOUR], ['6 h', 6 * HOUR], ['1 day', DAY], ['3 days', 3 * DAY], ['All', 'all']];
const SETTLE_MS = 250;
const SCROLL_QUIET_MS = 400;

const clamp = (v, lo, hi) => Math.min(hi, Math.max(lo, v));

// -- what the page did lately (shared by every timeline): a wheel over the chart zooms only if the page was not
// just being scrolled, so a wheel scroll that passes over the chart keeps scrolling the page
let lastScroll = 0, lastWheel = null, prevWheel = null, watching = false;
function watchPage() {
  if (watching || typeof document === 'undefined') return;
  watching = true;
  document.addEventListener('scroll', () => { lastScroll = performance.now(); }, { capture: true, passive: true });
  document.addEventListener('wheel', (e) => {
    prevWheel = lastWheel;
    lastWheel = { t: performance.now(), onChart: !!e.target?.closest?.('.scrub-canvas'), passed: false };
  }, { capture: true, passive: true });
}

const toNum = (v) => (typeof v === 'number' && Number.isFinite(v) ? v : null);
function conv(v, kind) {
  if (v == null || !kind) return v;
  try { return convert(v, kind); } catch { return v; }
}
function convColumn(col, kind) {
  if (!col) return null;
  return kind ? col.map((v) => conv(v, kind)) : col;
}

export function mountScrub(target, ctx, opts = {}) {
  watchPage();
  const tz = opts.tz;
  const load = typeof opts.load === 'function' ? opts.load : async () => ({});
  let lanes = (opts.lanes || []).map(normLane);
  let limits = limitsOf({ bounds: opts.bounds, maxSpan: opts.maxSpanMs ?? DEFAULT_MAX_SPAN });
  const lim = () => limits;
  let view = clampView(opts.view || [(limits.bounds ? limits.bounds[1] : Date.now()) - 6 * HOUR, limits.bounds ? limits.bounds[1] : Date.now()], lim());
  const label = opts.label || 'Signals over time';

  const store = new Map(); // lane id -> { d (as loaded), mean, min, max (converted), kind }
  let loaded = null, pending = null, err = null, loading = false;
  let dead = false, cursor = null, frame = 0, settleT = 0, tapAt = 0;
  let W = 0, H = 0, D = 1, pad = { l: 0, r: 0 }, rects = [], th = null, c2 = null, ro = null;
  let offs = [], cancelNear = null, started = false;
  let resolveReady = null;
  const ready = new Promise((r) => { resolveReady = r; });

  /* ---------------------------------------------------------------- DOM */
  const btn = (name, title, onclick, children) => h('button', { class: 'btn btn--sm btn--ghost scrub-btn', type: 'button', title, 'aria-label': title, dataset: { scrub: name }, onclick }, children);
  const range = h('span', { class: 'scrub-range' });
  const presetBtns = PRESETS.map(([text, ms]) => h('button', { class: 'btn btn--sm btn--ghost scrub-preset', type: 'button', title: ms === 'all' ? 'Show everything there is' : `Show ${text}`, dataset: { preset: String(ms) }, 'aria-pressed': 'false', onclick: () => preset(ms) }, text));
  const bar = h('div', { class: 'scrub-bar', role: 'toolbar', 'aria-label': 'Move and zoom the timeline' },
    h('div', { class: 'scrub-nav' },
      btn('earlier', 'Earlier', () => step(-0.5), icon('chev-l', 'ico--sm')),
      btn('later', 'Later', () => step(0.5), icon('chev-r', 'ico--sm')),
      btn('out', 'Zoom out', () => zoomBy(2), icon('minus', 'ico--sm')),
      btn('in', 'Zoom in', () => zoomBy(0.5), icon('plus', 'ico--sm'))),
    h('div', { class: 'scrub-presets', role: 'group', 'aria-label': 'How much time to show' }, ...presetBtns),
    range);
  const canvas = h('canvas', { class: 'scrub-canvas', tabindex: '0', role: 'img', 'aria-label': label });
  const loadingBar = h('div', { class: 'scrub-loading', 'aria-hidden': 'true' });
  const msg = h('div', { class: 'scrub-msg', role: 'status', hidden: true });
  const stage = h('div', { class: 'scrub-stage', 'aria-busy': 'false' }, canvas, loadingBar, msg);
  const root = h('div', { class: 'scrub' }, bar, stage);
  target.__smScrub?.destroy();
  target.replaceChildren(root);

  /* ---------------------------------------------------------------- lanes and layout */
  function normLane(l, i) {
    return { id: String(l.id), label: l.label || String(l.id), type: l.type === 'bands' ? 'bands' : 'line', kind: l.kind || null, unit: l.unit || '', color: l.color || LANE_COLORS[i % LANE_COLORS.length], digits: l.digits ?? null, range: Array.isArray(l.range) ? l.range : null };
  }
  const laneRem = (l) => (l.type === 'bands' ? REM.bands : REM.line);
  const totalRem = () => REM.top + lanes.reduce((s, l) => s + laneRem(l) + REM.gap, 0) + REM.axis;
  function sizeStage() {
    stage.style.setProperty('--scrub-n', String(Math.round(totalRem() * 1000) / 1000));
    root.dataset.lanes = String(lanes.length);
    root.dataset.laneTypes = lanes.map((l) => l.type).join(',');
  }
  function layout() {
    const rem = (n) => rpx(n * 16);
    let y = rem(REM.top);
    rects = lanes.map((l) => { const hh = rem(laneRem(l)); const r = { y, h: hh }; y += hh + rem(REM.gap); return r; });
    pad = { l: rem(2.9), r: rem(0.65) };
  }
  const plotW = () => Math.max(10, W - pad.l - pad.r);

  /* ---------------------------------------------------------------- theme */
  function readTheme() {
    const c = colors();
    const css = (n) => getComputedStyle(document.documentElement).getPropertyValue(n).trim();
    th = {
      ...c, text2: css('--text-2') || c.axis, bg: css('--bg-1') || '#000',
      palette: Array.from({ length: 8 }, (_, i) => css(`--scrub-${i + 1}`) || c.axis),
      lane: lanes.map((l) => css(l.color) || c.live),
    };
  }

  /* ---------------------------------------------------------------- canvas */
  function resize() {
    if (dead || !started) return;
    const w = Math.max(10, Math.floor(stage.clientWidth)), hh = Math.max(10, Math.floor(stage.clientHeight));
    D = dpr();
    if (w === W && hh === H && canvas.width === Math.round(w * D)) { layout(); return; }
    W = w; H = hh;
    canvas.width = Math.round(W * D); canvas.height = Math.round(H * D);
    layout();
    redraw();
  }
  function redraw() {
    if (frame || dead) return;
    frame = requestAnimationFrame(draw);
  }

  const t2x = (t) => pad.l + ((t - view[0]) / (view[1] - view[0])) * plotW();
  const x2t = (x) => view[0] + ((x - pad.l) / plotW()) * (view[1] - view[0]);

  function fit(c, text, maxW) {
    if (c.measureText(text).width <= maxW) return text;
    let s = text;
    while (s.length > 1 && c.measureText(`${s}…`).width > maxW) s = s.slice(0, -1);
    return s.length > 1 ? `${s}…` : '';
  }
  function fmtValue(l, v) {
    if (v == null) return '—';
    if (l.kind) { try { return format(v, l.kind, l.digits != null ? { digits: l.digits } : {}); } catch { /* fall through */ } }
    return `${formatNumber(v, { maximumFractionDigits: l.digits ?? 1 })}${l.unit ? ` ${l.unit}` : ''}`;
  }
  const axisText = (step) => { const dec = clamp(-Math.floor(Math.log10(step || 1)), 0, 3); return (n) => formatNumber(n, { maximumFractionDigits: dec, minimumFractionDigits: 0 }); };

  function draw() {
    frame = 0;
    if (dead || !c2 || !W || !th) return;
    const c = c2;
    c.setTransform(D, 0, 0, D, 0, 0);
    c.clearRect(0, 0, W, H);
    const pw = plotW(), [a, b] = view;
    const left = pad.l, right = pad.l + pw;
    const bottom = rects.length ? rects[rects.length - 1].y + rects[rects.length - 1].h : rpx(8);
    // vertical grid and the time axis
    c.font = chartFont(11);
    c.textBaseline = 'alphabetic';
    const tl = ticks(a, b, tz, Math.max(2, Math.floor(pw / rpx(92))));
    c.strokeStyle = th.grid; c.lineWidth = 1;
    c.beginPath();
    for (const t of tl) { const x = Math.round(t2x(t.t)) + 0.5; c.moveTo(x, rpx(4)); c.lineTo(x, bottom); }
    c.stroke();
    c.fillStyle = th.axis; c.textAlign = 'center';
    for (const t of tl) {
      const x = t2x(t.t), w = c.measureText(t.label).width;
      if (x - w / 2 < left - rpx(4) || x + w / 2 > W - 2) continue;
      c.font = chartFont(11, t.major ? 600 : 500);
      c.fillStyle = t.major ? th.text2 : th.axis;
      c.fillText(t.label, x, bottom + rpx(17));
    }
    lanes.forEach((l, i) => {
      const r = rects[i];
      if (!r) return;
      const s = store.get(l.id);
      c.save();
      if (l.type === 'bands') drawBands(c, l, i, r, s); else drawLine(c, l, i, r, s);
      c.restore();
    });
    drawCursor(c, bottom);
    rangeText();
  }

  function laneTitle(c, l, r, valueText) {
    const strip = rpx(REM.strip * 16);
    c.font = chartFont(11, 600);
    c.textBaseline = 'middle';
    const ty = r.y + strip / 2;
    const right = pad.l + plotW();
    c.textAlign = 'right';
    c.fillStyle = th.text;
    let vw = 0;
    if (valueText) { c.font = chartFont(11, 600); vw = c.measureText(valueText).width; c.fillText(valueText, right - rpx(2), ty); }
    c.textAlign = 'left';
    c.fillStyle = th.text2;
    c.font = chartFont(11, 600);
    const unit = l.type !== 'line' ? '' : l.kind ? unitLabel(l.kind) : l.unit; // (the unit its scale is in)
    const title = unit && !l.label.endsWith(unit) ? `${l.label} (${unit})` : l.label;
    c.fillText(fit(c, title, Math.max(rpx(20), plotW() - vw - rpx(14))), pad.l + rpx(2), ty);
    c.textBaseline = 'alphabetic';
  }

  function noData(c, y, text) {
    c.font = chartFont(11);
    c.fillStyle = th.axis; c.textAlign = 'center'; c.textBaseline = 'middle';
    c.fillText(text, pad.l + plotW() / 2, y);
    c.textBaseline = 'alphabetic';
  }
  const emptyText = () => (loading || (!loaded && !err) ? '' : err ? '' : 'No data in this view');

  function drawBands(c, l, i, r, s) {
    const strip = rpx(REM.strip * 16), pw = plotW();
    const y0 = r.y + strip, bh = r.h - strip;
    const [a, b] = view;
    // the lane's track: where nothing is known stays empty
    c.fillStyle = th.grid;
    c.fillRect(pad.l, y0, pw, bh);
    const end = loaded ? loaded.to : b;
    const segs = s ? bandSegments(s.d.changes, a, b, end) : [];
    const names = s?.d.value_names || {};
    c.beginPath(); c.rect(pad.l, y0, pw, bh); c.clip();
    c.font = chartFont(11, 600);
    c.textBaseline = 'middle'; c.textAlign = 'left';
    for (const g of segs) {
      const x0 = t2x(g.a), x1 = t2x(g.b);
      const col = th.palette[paletteIndex(g.value)];
      const w = x1 - x0;
      if (w < 0.25) continue;
      c.fillStyle = hexA(col, 0.34);
      c.fillRect(x0, y0, Math.max(w, 0.5), bh);
      c.fillStyle = col;
      c.fillRect(x0, y0, Math.min(rpx(2), Math.max(w, 0.5)), bh);
      const name = g.name ?? names[String(g.value)] ?? String(g.value);
      if (w > rpx(26)) {
        c.fillStyle = th.text;
        const text = fit(c, name, w - rpx(12));
        if (text) c.fillText(text, x0 + rpx(7), y0 + bh / 2);
      }
    }
    c.restore(); c.save();
    const at = cursor != null ? valueAt(s?.d.changes, cursor, end) : null;
    laneTitle(c, l, r, cursor != null ? (at ? (at.name ?? names[String(at.value)] ?? String(at.value)) : '—') : '');
    if (!segs.length && emptyText()) noData(c, y0 + bh / 2, emptyText());
  }

  function drawLine(c, l, i, r, s) {
    const strip = rpx(REM.strip * 16), pw = plotW();
    const y0 = r.y + strip, ph = r.h - strip - rpx(3);
    const [a, b] = view;
    const col = th.lane[i] || th.axis;
    const red = s ? reduceSeries({ t_ms: s.d.t_ms, values: s.mean, min: s.min, max: s.max, bucket_ms: s.bucket }, a, b, pw) : null;
    // y range: the lane's own, else what is in view
    let lo = Infinity, hi = -Infinity;
    if (red) for (let k = 0; k < red.x.length; k++) { if (red.mean[k] == null) continue; lo = Math.min(lo, red.min[k]); hi = Math.max(hi, red.max[k]); }
    const have = Number.isFinite(lo);
    const nr = l.range ? niceRange(l.range[0], l.range[1], Math.max(2, Math.floor(ph / rpx(26)) + 1)) : have ? niceRange(lo, hi, Math.max(2, Math.floor(ph / rpx(26)) + 1)) : null;
    const rlo = l.range ? l.range[0] : nr?.lo ?? 0, rhi = l.range ? l.range[1] : nr?.hi ?? 1;
    const y = (v) => y0 + ph - ((v - rlo) / ((rhi - rlo) || 1)) * ph;
    // grid and y labels
    if (nr) {
      const fmt = axisText(nr.step);
      c.font = chartFont(10); c.textAlign = 'right'; c.textBaseline = 'middle';
      for (const t of nr.ticks) {
        if (t < rlo - 1e-9 || t > rhi + 1e-9) continue;
        const yy = Math.round(y(t)) + 0.5;
        c.strokeStyle = th.grid; c.lineWidth = 1;
        c.beginPath(); c.moveTo(pad.l, yy); c.lineTo(pad.l + pw, yy); c.stroke();
        c.fillStyle = th.axis;
        c.fillText(fmt(t), pad.l - rpx(6), yy);
      }
      c.textBaseline = 'alphabetic';
    }
    // the series, clipped to the plot
    c.save();
    c.beginPath(); c.rect(pad.l, y0 - 1, pw, ph + 2); c.clip();
    if (red && have) {
      const bucketPx = s.bucket * pw / (b - a);
      const runs = [];
      let run = [];
      for (let k = 0; k < red.x.length; k++) {
        if (red.mean[k] == null) { if (run.length) runs.push(run); run = []; continue; }
        run.push(k);
      }
      if (run.length) runs.push(run);
      // envelope
      c.fillStyle = hexA(col, 0.17);
      for (const rn of runs) {
        if (rn.length === 1) {
          const k = rn[0], half = Math.max(0.5, bucketPx / 2);
          const x = pad.l + red.x[k];
          c.fillRect(x - half, y(red.max[k]), half * 2, Math.max(1, y(red.min[k]) - y(red.max[k])));
          continue;
        }
        c.beginPath();
        rn.forEach((k, j) => { const x = pad.l + red.x[k]; if (j) c.lineTo(x, y(red.max[k])); else c.moveTo(x, y(red.max[k])); });
        for (let j = rn.length - 1; j >= 0; j--) c.lineTo(pad.l + red.x[rn[j]], y(red.min[rn[j]]));
        c.closePath(); c.fill();
      }
      // mean line
      c.strokeStyle = col; c.lineWidth = rpx(1.8); c.lineJoin = 'round'; c.lineCap = 'round';
      for (const rn of runs) {
        if (rn.length === 1) { c.fillStyle = col; c.beginPath(); c.arc(pad.l + red.x[rn[0]], y(red.mean[rn[0]]), rpx(2), 0, Math.PI * 2); c.fill(); continue; }
        c.beginPath();
        rn.forEach((k, j) => { const x = pad.l + red.x[k], yy = y(red.mean[k]); if (j) c.lineTo(x, yy); else c.moveTo(x, yy); });
        c.stroke();
      }
    }
    c.restore();
    let vt = '';
    if (cursor != null) {
      const sm = s ? sampleAt(s.d, cursor) : null;
      vt = sm ? fmtValue(l, sm.mean) : '\u2014';
    }
    laneTitle(c, l, r, vt);
    if (!have && emptyText()) noData(c, y0 + ph / 2, emptyText());
  }

  function drawCursor(c, bottom) {
    if (cursor == null || cursor < view[0] || cursor > view[1]) return;
    const x = Math.round(t2x(cursor)) + 0.5;
    c.strokeStyle = th.text2; c.lineWidth = 1;
    c.beginPath(); c.moveTo(x, rpx(4)); c.lineTo(x, bottom); c.stroke();
    const span = view[1] - view[0];
    const text = formatDateTime(cursor, tz, { weekday: false, year: false, seconds: span < 30 * 60000 });
    c.font = chartFont(11, 600);
    const w = c.measureText(text).width + rpx(12), hh = rpx(18);
    const bx = clamp(x - w / 2, 2, W - w - 2), by = bottom + rpx(3);
    c.fillStyle = th.text;
    c.beginPath();
    if (c.roundRect) c.roundRect(bx, by, w, hh, rpx(4)); else c.rect(bx, by, w, hh);
    c.fill();
    c.fillStyle = th.bg; c.textAlign = 'center'; c.textBaseline = 'middle';
    c.fillText(text, bx + w / 2, by + hh / 2 + 0.5);
    c.textBaseline = 'alphabetic';
  }

  function rangeText() {
    const t = `${formatDateTime(view[0], tz, { weekday: false, year: 'auto', now: Date.now() })} – ${formatDateTime(view[1], tz, { weekday: false, year: 'auto', now: Date.now() })}`;
    if (range.textContent !== t) range.textContent = t;
    const span = view[1] - view[0];
    for (const b of presetBtns) {
      const v = b.dataset.preset;
      const on = v === 'all' ? !!limits.bounds && Math.abs(view[1] - view[0] - Math.min(limits.maxSpan, limits.bounds[1] - limits.bounds[0])) < 1000 : Math.abs(span - Number(v)) < Math.max(1000, Number(v) * 0.01);
      if ((b.getAttribute('aria-pressed') === 'true') !== on) { b.setAttribute('aria-pressed', on ? 'true' : 'false'); b.classList.toggle('btn--primary', on); b.classList.toggle('btn--ghost', !on); }
    }
    const atMin = span <= limits.minSpan + 1, atMax = span >= limits.maxSpan - 1;
    bar.querySelector('[data-scrub="in"]').disabled = atMin;
    bar.querySelector('[data-scrub="out"]').disabled = atMax;
    bar.querySelector('[data-scrub="earlier"]').disabled = !!limits.bounds && view[0] <= limits.bounds[0] + 1;
    bar.querySelector('[data-scrub="later"]').disabled = !!limits.bounds && view[1] >= limits.bounds[1] - 1;
  }

  /* ---------------------------------------------------------------- the view */
  function setViewInternal(v, { user = true } = {}) {
    const next = clampView(v, lim());
    if (next[0] === view[0] && next[1] === view[1]) return false;
    view = next;
    redraw();
    clearTimeout(settleT);
    settleT = setTimeout(() => settle(user), SETTLE_MS);
    if (user) userMoved = true;
    return true;
  }
  let userMoved = false;
  function settle(user) {
    if (dead) return;
    ensure();
    canvas.setAttribute('aria-label', `${label}: ${lanes.map((l) => l.label).join(', ')}, from ${formatDateTime(view[0], tz, { weekday: false })} to ${formatDateTime(view[1], tz, { weekday: false })}`);
    if (userMoved) { userMoved = false; try { opts.onView?.(view[0], view[1]); } catch (e) { console.error(e); } }
  }
  const zoomBy = (f, anchor = null) => setViewInternal(zoomAt(view, f, anchor ?? (view[0] + view[1]) / 2, lim()));
  const step = (frac) => setViewInternal(panBy(view, frac * (view[1] - view[0]), lim()));
  function preset(ms) {
    if (ms === 'all') {
      const b = limits.bounds;
      setViewInternal(b ? [Math.max(b[0], b[1] - limits.maxSpan), b[1]] : view);
    } else setViewInternal(withSpan(view, ms, lim()));
  }

  /* ---------------------------------------------------------------- data */
  function wanted() {
    const span = view[1] - view[0];
    let from = view[0] - span, to = view[1] + span;
    if (limits.bounds) { from = Math.max(from, limits.bounds[0]); to = Math.min(to, limits.bounds[1]); }
    if (!(to > from)) { from = view[0]; to = view[1]; }
    const cssW = Math.max(100, W || 600);
    const points = clamp(Math.round(cssW * 3 * (to - from) / (3 * span)), 50, 20000);
    return { from, to, points, ideal: (to - from) / points };
  }
  function needs() {
    if (!lanes.length) return false;
    const eff = pending || loaded;
    if (!eff) return true;
    if (view[0] < eff.from - 1 || view[1] > eff.to + 1) return true;
    const perPx = (view[1] - view[0]) / Math.max(100, W || 600);
    const bucket = eff.bucket ?? eff.ideal;
    return bucket > 1000 && bucket > 2 * perPx && eff.ideal > 1.25 * perPx;
  }
  function ensure() {
    if (dead || !started) return;
    if (needs()) fetchNow();
  }
  function setLoading(on) {
    loading = on;
    stage.setAttribute('aria-busy', on ? 'true' : 'false');
    root.toggleAttribute('data-loading', on);
  }
  function showError(e) {
    err = e;
    msg.hidden = !e;
    if (!e) { msg.replaceChildren(); return; }
    const w = errorWords(e);
    msg.replaceChildren(h('span', { class: 'scrub-msg-text' }, `${w.title}. ${w.text}`), h('button', { class: 'btn btn--sm', type: 'button', onclick: () => reload() }, 'Try again'));
  }
  async function fetchNow() {
    if (dead) return;
    pending?.ctrl.abort();
    const w = wanted();
    const ctrl = new AbortController();
    const mine = { from: w.from, to: w.to, ideal: w.ideal, bucket: null, ctrl };
    pending = mine;
    setLoading(true);
    let res = null, failure = null;
    try {
      res = await load(w.from, w.to, w.points, ctrl.signal);
    } catch (e) {
      failure = e;
    }
    if (dead || pending !== mine || ctrl.signal.aborted) return;
    pending = null;
    setLoading(false);
    if (failure) {
      if (failure?.name === 'AbortError') return;
      showError(failure);
      redraw();
      resolveReady?.(); resolveReady = null;
      return;
    }
    showError(null);
    ingest(res || {});
    loaded = { from: w.from, to: w.to, ideal: w.ideal, bucket: loadedBucket() };
    redraw();
    resolveReady?.(); resolveReady = null;
    // the view may have moved while this was coming
    ensure();
  }
  function loadedBucket() {
    let m = 0;
    for (const s of store.values()) m = Math.max(m, s.bucket || 0);
    return m || null;
  }
  function ingest(res) {
    store.clear();
    // a lane taken for a line whose data is bands (a named signal the page did not know): drawn as bands
    let retyped = false;
    for (const l of lanes) {
      const d = res[l.id];
      if (d && l.type !== 'bands' && Array.isArray(d.changes) && !d.t_ms) { l.type = 'bands'; l.kind = null; retyped = true; }
    }
    if (retyped) { sizeStage(); layout(); }
    for (const l of lanes) {
      const d = res[l.id];
      if (!d) continue;
      if (l.type === 'bands') {
        const changes = Array.isArray(d.changes) ? d.changes.filter((c) => c && toNum(c.t_ms) != null) : [];
        store.set(l.id, { d: { ...d, changes }, bucket: d.thinned ? (d.bucket_ms || 0) : 0 });
        continue;
      }
      const t_ms = d.t_ms || [];
      const bucket = bucketOf(d) || 1000;
      const values = d.values || [];
      store.set(l.id, {
        d: { ...d, t_ms, values, min: d.min || values, max: d.max || values, bucket_ms: bucket },
        mean: convColumn(values, l.kind), min: convColumn(d.min || values, l.kind), max: convColumn(d.max || values, l.kind), bucket,
      });
      // converting can turn a range around (a decreasing conversion): keep min under max
      const s = store.get(l.id);
      if (l.kind && s.min && s.max) for (let i = 0; i < s.min.length; i++) if (s.min[i] != null && s.max[i] != null && s.min[i] > s.max[i]) { const x = s.min[i]; s.min[i] = s.max[i]; s.max[i] = x; }
    }
  }
  function reload() {
    if (dead) return;
    loaded = null;
    fetchNow();
  }
  const reconvert = () => {
    for (const l of lanes) {
      const s = store.get(l.id);
      if (!s || l.type === 'bands') continue;
      s.mean = convColumn(s.d.values, l.kind); s.min = convColumn(s.d.min, l.kind); s.max = convColumn(s.d.max, l.kind);
      if (l.kind) for (let i = 0; i < s.min.length; i++) if (s.min[i] != null && s.max[i] != null && s.min[i] > s.max[i]) { const x = s.min[i]; s.min[i] = s.max[i]; s.max[i] = x; }
    }
    redraw();
  };

  /* ---------------------------------------------------------------- pointer, wheel, keys */
  const ptrs = new Map();
  let drag = null, pinch = null;
  const localX = (e) => e.clientX - canvas.getBoundingClientRect().left;
  const setCursorAt = (x) => { const t = x2t(x); cursor = t >= view[0] && t <= view[1] ? t : null; redraw(); };

  canvas.addEventListener('pointerdown', (e) => {
    if (e.pointerType === 'mouse' && e.button !== 0) return;
    try { canvas.setPointerCapture(e.pointerId); } catch { /* not capturable */ }
    ptrs.set(e.pointerId, { x: localX(e), type: e.pointerType });
    if (e.pointerType === 'touch') tapAt = performance.now();
    if (ptrs.size === 1) { drag = { id: e.pointerId, x0: localX(e), view0: view, moved: false, t0: performance.now(), type: e.pointerType }; pinch = null; }
    else if (ptrs.size === 2) {
      const xs = [...ptrs.values()].map((p) => p.x - pad.l);
      pinch = { start: xs, view0: view };
      drag = null;
    }
    if (e.pointerType === 'mouse') canvas.classList.add('is-dragging');
  });
  canvas.addEventListener('pointermove', (e) => {
    const x = localX(e);
    const p = ptrs.get(e.pointerId);
    if (p) p.x = x;
    if (pinch && ptrs.size >= 2) {
      const xs = [...ptrs.values()].slice(0, 2).map((q) => q.x - pad.l);
      setViewInternal(pinchView(pinch.view0, pinch.start, xs, plotW(), lim()));
      return;
    }
    if (drag && drag.id === e.pointerId) {
      const dx = x - drag.x0;
      if (!drag.moved && Math.abs(dx) > rpx(4)) drag.moved = true;
      if (drag.moved) {
        const span = drag.view0[1] - drag.view0[0];
        setViewInternal(panBy(drag.view0, -(dx / plotW()) * span, lim()));
      }
    }
    if (e.pointerType === 'mouse') setCursorAt(x);
  });
  const endPointer = (e, cancelled) => {
    const p = ptrs.get(e.pointerId);
    ptrs.delete(e.pointerId);
    canvas.classList.remove('is-dragging');
    if (drag && drag.id === e.pointerId) {
      // a tap on a touch screen puts the cursor where it was tapped, and it stays
      if (!cancelled && !drag.moved && drag.type !== 'mouse' && performance.now() - drag.t0 < 600) setCursorAt(p ? p.x : drag.x0);
      drag = null;
    }
    if (pinch && ptrs.size < 2) {
      pinch = null;
      // the finger that is left goes on panning from where it is
      const [id, q] = [...ptrs.entries()][0] || [];
      if (id != null) drag = { id, x0: q.x, view0: view, moved: true, t0: performance.now(), type: q.type };
    }
  };
  canvas.addEventListener('pointerup', (e) => endPointer(e, false));
  canvas.addEventListener('pointercancel', (e) => endPointer(e, true));
  canvas.addEventListener('lostpointercapture', (e) => { if (ptrs.has(e.pointerId)) endPointer(e, true); });
  canvas.addEventListener('pointerleave', (e) => {
    if (e.pointerType !== 'mouse' || ptrs.size) return; // a tap's readout stays
    cursor = null; redraw();
  });
  canvas.addEventListener('wheel', (e) => {
    const now = performance.now();
    const k = e.deltaMode === 1 ? 16 : e.deltaMode === 2 ? H : 1;
    let dx = e.deltaX * k, dy = e.deltaY * k;
    const sideways = !e.ctrlKey && Math.abs(dx) > Math.abs(dy);
    if (sideways) {
      e.preventDefault();
      const span = view[1] - view[0];
      setViewInternal(panBy(view, (dx / plotW()) * span, lim()));
      return;
    }
    if (!dy) return;
    // a wheel that is scrolling the page (it began elsewhere, or the page scrolled a moment ago) goes on scrolling it
    const passing = prevWheel && now - prevWheel.t < SCROLL_QUIET_MS && (!prevWheel.onChart || prevWheel.passed);
    if (!e.ctrlKey && (passing || now - lastScroll < SCROLL_QUIET_MS)) { if (lastWheel) lastWheel.passed = true; return; }
    dy = clamp(dy, -240, 240);
    const f = Math.exp(dy * (e.ctrlKey ? 0.012 : 0.0016));
    const rect = canvas.getBoundingClientRect();
    const x = e.clientX - rect.left;
    const t = x2t(x);
    if (setViewInternal(zoomAt(view, f, t, lim()))) { e.preventDefault(); cursor = x2t(x); }
    else if (lastWheel) lastWheel.passed = true; // at its limit: the page may scroll
  }, { passive: false });
  canvas.addEventListener('keydown', (e) => {
    if (e.ctrlKey || e.metaKey || e.altKey) return;
    const big = e.shiftKey ? 1 : 0.25;
    let done = true;
    if (e.key === 'ArrowLeft') step(-big);
    else if (e.key === 'ArrowRight') step(big);
    else if (e.key === '+' || e.key === '=') zoomBy(0.5);
    else if (e.key === '-' || e.key === '_') zoomBy(2);
    else if (e.key === 'Escape') { cursor = null; redraw(); }
    else done = false;
    if (done) e.preventDefault();
  });

  /* ---------------------------------------------------------------- start and stop */
  function start() {
    if (dead) return;
    started = true;
    c2 = canvas.getContext('2d');
    readTheme();
    sizeStage();
    resize();
    ro = new ResizeObserver(() => resize());
    ro.observe(stage);
    offs.push(onChange((ev) => { if (ev.dprChanged || ev.sizeChanged) { W = 0; } readTheme(); resize(); redraw(); }));
    offs.push(onTheme(() => { readTheme(); redraw(); }));
    offs.push(onUnitsChange(() => reconvert()));
    redraw();
    ensure();
    if (!lanes.length) { resolveReady?.(); resolveReady = null; }
  }
  sizeStage();
  cancelNear = whenNear(stage, start);

  function destroy() {
    if (dead) return;
    dead = true;
    cancelNear?.(); clearTimeout(settleT);
    pending?.ctrl.abort();
    if (frame) cancelAnimationFrame(frame);
    ro?.disconnect();
    for (const f of offs) { try { f(); } catch { /* gone */ } }
    offs = [];
    if (target.__smScrub === api) delete target.__smScrub;
    root.remove();
    store.clear();
    resolveReady?.(); resolveReady = null;
  }
  ctx.onCleanup(destroy);

  const api = {
    ready,
    getView: () => [...view],
    setView(a, b) { setViewInternal([a, b], { user: false }); },
    setLanes(next) {
      lanes = (next || []).map(normLane);
      for (const id of [...store.keys()]) if (!lanes.some((l) => l.id === id)) store.delete(id);
      sizeStage();
      if (started) { readTheme(); layout(); resize(); }
      loaded = null;
      pending?.ctrl.abort(); pending = null;
      redraw();
      if (started) { if (lanes.length) fetchNow(); else { setLoading(false); showError(null); } }
    },
    setBounds(bounds, maxSpanMs) {
      limits = limitsOf({ bounds, maxSpan: maxSpanMs ?? opts.maxSpanMs ?? DEFAULT_MAX_SPAN });
      setViewInternal(view, { user: false });
      redraw();
    },
    reload,
    destroy,
  };
  target.__smScrub = api;
  return api;
}

export { MIN_SPAN, DEFAULT_MAX_SPAN };
