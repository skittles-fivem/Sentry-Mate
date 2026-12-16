// The parts both drawings of the Thermal page are made of: pipes with moving fluid, fans, boxes, texts that follow a
// reading, and the strip of icons on the left. One drawing unit is one unit of the car's screen (a 1680 x 1450 view).
//
// The colours here and in thermal-coolant.js and thermal-refrigerant.js are the car's own, the one exception to "never
// write a colour into a page": the drawing is a copy of the car's screen and looks the same in both themes.
//
// createDrawing(svg) gives one drawing its own state (no globals: a live refresh has two on the page for a moment):
//   update(readings)  puts the readings of thermal-math.js readingsOf() in; only what changed is written
//   tick(seconds)     moves the fluids and turns the fans by their speeds
//   moving            whether anything has a speed

import { SVG_NS, svg as make } from '../shared/dom.js';
import { setAttr, setText } from '../shared/live.js';
import { DASH } from '../shared/units.js';
import { path } from './thermal-path.js';

export const C = Object.freeze({ bg: '#4b4949', line: '#eceae4', green: '#00f400', none: '#ffffff', unknown: '#8f8c86', pipe: '#49bade', seg: '#8bdbe9', pipeHi: '#12e2f8', segHi: '#b6f7fb', grey: '#bab6ab', red: '#fb1710', redSeg: '#ffac9c', pur: '#8424f5', purSeg: '#d9b8fb' });
export const VIEW = '36 26 1680 1450';

// moving fluid: light blocks in threes, then a longer gap, as on the car's screen (lengths along the pipe)
const PATTERNS = { coolant: [54, 80, 54, 80, 54, 129], refrigerant: [52.5, 77.5, 52.5, 77.5, 52.5, 130.5] };
let drawings = 0;

export function createDrawing(svg) {
  const n = ++drawings;
  const painters = [], flows = [], wheels = [], along = {};
  let readings = null;

  const el = (p, tag, a = {}, t = null) => {
    const e = document.createElementNS(SVG_NS, tag);
    for (const k in a) if (a[k] != null) e.setAttribute(k, a[k]);
    if (t != null) e.textContent = t;
    p.append(e);
    return e;
  };
  // ids are the page's, so each drawing has its own
  const id = (name) => `th-${n}-${name}`;
  const url = (name) => `url(#${id(name)})`;
  /** f(readings) runs on every update. */
  const paint = (f) => { painters.push(f); };
  /** A part that shows only while test(readings) holds. */
  const on = (node, test) => { paint((r) => setAttr(node, 'display', test(r) ? null : 'none')); return node; };

  el(svg, 'rect', { x: 36, y: 26, width: 1680, height: 1450, fill: C.bg });

  /** A fixed text fitted between a left and a right edge. */
  const text = (p, s, x1, x2, y, size, w = 600, fill = '#fff', extra = {}) =>
    el(p, 'text', { x: x1, y, 'font-size': size, 'font-weight': w, fill, textLength: x2 - x1, lengthAdjust: 'spacingAndGlyphs', ...extra }, s);
  /**
   * A reading: of(readings) gives { number, unit }. `k` stretches it as traced, `unit` styles the unit's piece (else it
   * is written as the number is), `size` is the number's or a function of its text. No unit beside a dash.
   */
  const value = (p, of, x, y, size, k, w, fill, { anchor = 'start', unit = null } = {}) => {
    const g = el(p, 'g', { transform: `translate(${x} ${y}) scale(${k} 1)` });
    const t = el(g, 'text', { 'font-weight': w, fill, 'text-anchor': anchor });
    const a = el(t, 'tspan', { 'font-size': typeof size === 'function' ? size('') : size }, DASH), b = el(t, 'tspan', { 'font-size': typeof size === 'function' ? null : size, ...(unit || {}) });
    paint((r) => {
      const v = of(r);
      setText(a, v.number); setText(b, v.unit);
      if (typeof size === 'function') setAttr(a, 'font-size', size(v.number));
    });
    return t;
  };
  /** The light beside a name: green while its reading is there, white without one. */
  const dot = (p, x, y, has, r = 11) => {
    const c = el(p, 'circle', { cx: x, cy: y, r, fill: C.none });
    paint((s) => setAttr(c, 'fill', has(s) ? C.green : C.none));
    return c;
  };
  const mask = (p, x1, y1, x2, y2) => el(p, 'rect', { x: x1, y: y1, width: x2 - x1, height: y2 - y1, fill: C.bg });
  const box = (p, x1, y1, x2, y2, r = 15, w = 5) => el(p, 'rect', { x: x1, y: y1, width: x2 - x1, height: y2 - y1, rx: r, fill: 'none', stroke: C.line, 'stroke-width': w });
  const dashed = (p, d, o = {}) => el(p, 'path', { d, fill: 'none', stroke: '#dcd8d2', 'stroke-width': 2.5, 'stroke-dasharray': '4.6 2.6', ...o });
  // (a picture of the car's button: it does nothing here)
  const button = (p, x1, y1, x2, y2, lines) => {
    const g = el(p, 'g');
    el(g, 'rect', { x: x1, y: y1, width: x2 - x1, height: y2 - y1, rx: 12, fill: '#6f6c6c' });
    for (const [s, a, b, y] of lines) text(g, s, a, b, y, 29);
  };

  /**
   * A pipe (a path() of thermal-path.js) with fluid in it. `speed` names the speed it moves at (readings.speed),
   * `at` is where the first light block starts, `closed` fits whole patterns into a ring.
   */
  const flow = (p, pipe, { pattern = 'refrigerant', speed = 'refrigerant', w, sw, base, seg, at, closed }) => {
    const g = el(p, 'g');
    if (base) el(g, 'path', { d: pipe.d, fill: 'none', stroke: base, 'stroke-width': w, 'stroke-linejoin': 'round' });
    const s = el(g, 'path', { d: pipe.d, fill: 'none', stroke: seg, 'stroke-width': sw, 'stroke-linejoin': 'round' });
    const lengths = PATTERNS[pattern], one = lengths.reduce((a, b) => a + b), L = pipe.length, k = closed ? L / Math.round(L / one) / one : 1;
    s.setAttribute('stroke-dasharray', lengths.map((v) => v * k).join(' '));
    flows.push({ s, speed, period: one * k, start: pipe.startAt?.[at] ?? ((pipe.startAt ||= {})[at] = pipe.nearest(...at)), shown: false });
    along[speed] ??= 0;
    return g;
  };
  /** A wheel of eight curved blades that turns with a reading in RPM. */
  const fan = (p, cx, cy, r, ring, key, fill, o, rot = 0) => {
    const g = el(p, 'g', { transform: `translate(${cx} ${cy})`, opacity: o }), s = el(g, 'g');
    el(s, 'circle', { r: r - ring / 2, fill: 'none', stroke: fill, 'stroke-width': ring });
    const e = r - ring * 0.6;
    let d = '';
    for (let i = 0; i < 8; i++) {
      const a = (i * Math.PI) / 4, pt = (R, t) => `${(R * Math.cos(a + t)).toFixed(2)} ${(R * Math.sin(a + t)).toFixed(2)}`;
      d += `M${pt(e, -0.14)}Q${pt(e * 0.6, -0.42)} ${pt(e * 0.2, -0.5)}L${pt(e * 0.2, 0.5)}Q${pt(e * 0.6, 0.02)} ${pt(e, 0.14)}Z`;
    }
    el(s, 'path', { d, fill }); el(s, 'circle', { r: e * 0.27, fill });
    wheels.push({ s, key, rot });
  };

  const offsets = () => { for (const f of flows) if (f.shown) f.s.setAttribute('stroke-dashoffset', -((f.start + along[f.speed]) % f.period)); };
  const turns = () => { for (const f of wheels) f.s.setAttribute('transform', `rotate(${f.rot})`); };
  turns();
  return {
    svg, el, id, url, on, text, value, dot, mask, box, dashed, button, flow, fan, path, paint,
    update(r) {
      readings = r;
      for (const f of painters) f(r);
      for (const f of flows) f.shown = !f.s.closest('[display="none"]');
      offsets();
    },
    tick(dt) {
      if (!readings) return;
      for (const k in along) along[k] += readings.speed[k] * dt;
      offsets();
      let turned = false;
      for (const f of wheels) { const v = readings.spin(f.key); if (v) { f.rot = (f.rot + v * dt) % 360; turned = true; } }
      if (turned) turns();
    },
    get moving() { return !!readings && (flows.some((f) => f.shown && readings.speed[f.speed] > 0) || wheels.some((f) => readings.spin(f.key) > 0)); },
  };
}

/** An empty <svg> of the car's screen. What it says is in the readings list too, so a screen reader skips it. */
export const screenSvg = () => make('svg', { viewBox: VIEW, 'aria-hidden': 'true', focusable: 'false' });

/** The strip of icons on the left of the car's screen, as drawn there (nothing to press; no alert count). */
export function rail({ svg, el }) {
  const g = el(svg, 'g', { fill: '#e6e4dd', stroke: 'none' });
  const S = { fill: 'none', stroke: '#e6e4dd', 'stroke-linecap': 'round', 'stroke-linejoin': 'round' };
  el(g, 'path', { d: 'M100 113q0-5 5-6l4-9q1.5-3.500 5-3.500h14q3.500 0 5 3.500l4 9q5 1 5 6v14q0 2.500-2.500 2.500h-4q-2.500 0-2.500-2.500v-2h-24v2q0 2.500-2.500 2.500h-4q-2.500 0-2.500-2.500zM109 107h24l-3-7.500q-.7-1.500-2.300-1.500h-13.400q-1.600 0-2.300 1.500zM104 114l1 3.600 7 1.400zM138 114l-1 3.600-7 1.400z', 'fill-rule': 'evenodd' });
  el(g, 'path', { d: 'M68 167H174', ...S, stroke: '#bcb9ab', 'stroke-width': 3.5 });
  el(g, 'path', { d: 'M139 108l3-2M103 108l-3-2', ...S, 'stroke-width': 4 });
  // the crossed wrench and screwdriver
  el(g, 'path', { d: 'M108 225L121 239M117 240L130 227', ...S, 'stroke-width': 3.6 });
  el(g, 'path', { d: 'M126 243L132 249M113 243.500L107 250', ...S, 'stroke-width': 10.5 });
  el(g, 'path', { d: 'M102 223.500l6.500-4.500 5 5 1 5.500-5.500.5z' });
  el(g, 'path', { d: 'M121 222l5-3M127 227l6.500 6', ...S, 'stroke-width': 4 });
  // steering wheel
  el(g, 'circle', { cx: 118.5, cy: 354, r: 19.5, ...S, 'stroke-width': 5.5 });
  el(g, 'path', { d: 'M102 349q16.500-6.500 33 0l1 5q-12 0-14 10l-1 11h-5l-1-11q-2-10-14-10z' });
  // chip
  el(g, 'rect', { x: 103.5, y: 456.5, width: 29, height: 29, rx: 4, ...S, 'stroke-width': 6 });
  el(g, 'rect', { x: 112.5, y: 465.5, width: 11, height: 11, rx: 1, ...S, 'stroke-width': 4.5 });
  el(g, 'path', { d: 'M113 449v5M123 449v5M113 488v5M123 488v5M96 466h5M96 476h5M135 466h5M135 476h5', ...S, 'stroke-width': 4.5, 'stroke-linecap': 'butt' });
  el(g, 'path', { d: 'M118 569q1-.5 1 1l-1 15h13.500q1.500.3.700 1.500l-14.700 25.500q-1.500 1-1.500-1l1-16.500H102q-1.500-.3-.7-1.500z' });
  // 12 V battery
  el(g, 'rect', { x: 97.5, y: 699, width: 40, height: 25.5, rx: 3, ...S, 'stroke-width': 4.5 });
  el(g, 'path', { d: 'M104 692.500h9M121 692.500h9', ...S, 'stroke-width': 4 });
  el(g, 'path', { d: 'M104 711h9M120 711h11M125.500 705.500v11', ...S, 'stroke-width': 4.5 });
  // thermal, the one open
  el(g, 'rect', { x: 63, y: 773, width: 107, height: 112, rx: 13, fill: '#252424' });
  let d = '';
  for (let i = 0; i < 4; i++) {
    const a = (i * Math.PI) / 4, c = Math.cos(a), s = Math.sin(a), R = i % 2 ? 19.5 : 21;
    d += `M${117 - R * c} ${827.5 - R * s}L${117 + R * c} ${827.5 + R * s}`;
    if (i % 2 === 0) for (const z of [-1, 1]) for (const t of [-1, 1]) d += `M${117 + z * 11 * c} ${827.5 + z * 11 * s}L${117 + z * 17.5 * c - t * 6.5 * s} ${827.5 + z * 17.5 * s + t * 6.5 * c}`;
  }
  el(g, 'path', { d, ...S, stroke: '#fff', 'stroke-width': 4.5 });
  // damper
  el(g, 'circle', { cx: 133.5, cy: 928, r: 5.7 });
  el(g, 'path', { d: 'M107 946l10 8.500M112 950.500l-11 10', ...S, 'stroke-width': 4.5 });
  el(g, 'path', { d: 'M123.500 931l8 7-11 9.500-7-7z', ...S, fill: '#e6e4dd', 'stroke-width': 4 });
  el(g, 'path', { d: 'M94.500 963q.5-5 6.500-6.500 5 1 5 5 0 5-5 5.500-6.500.5-6.500-4z' });
  // door
  el(g, 'path', { d: 'M99.500 1064l10.500-16.500q1-1.500 3-1.500h21q4 0 4 4v30q0 4-4 4h-30q-4.500 0-4.500-4zM100 1064.500h37', ...S, 'stroke-width': 5 });
  el(g, 'path', { d: 'M122 1073.500l9-1.500', ...S, 'stroke-width': 4.5 });
  // airbag
  el(g, 'circle', { cx: 112.5, cy: 1173, r: 11 }); el(g, 'circle', { cx: 130.5, cy: 1171.5, r: 5 });
  el(g, 'path', { d: 'M98 1199.500q3-.5 5-4l7-7 5 2M119 1189l7 11', ...S, 'stroke-width': 5 });
  el(g, 'path', { d: 'M126 1186.500l4-5M134.500 1178l3-2', ...S, 'stroke-width': 6.5 });
  // leave
  el(g, 'path', { d: 'M119.500 1393h-18.500v41h18.500M117 1413.500h24M134.500 1405l9 8.500-9 8.500', ...S, stroke: '#ef324a', 'stroke-width': 5 });
  el(svg, 'rect', { x: 775, y: 38, width: 231, height: 6.5, rx: 3, fill: '#676363' });
}
