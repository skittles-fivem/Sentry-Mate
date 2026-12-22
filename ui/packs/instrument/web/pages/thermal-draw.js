// What both drawings of the Thermal page are made of: pipes with moving fluid, valves, wheels, cards and texts that
// follow a reading. Colours, type and line widths are the page's (thermal.css, from the tokens), so a drawing follows
// the theme; here are only shapes and places, in units of the drawing (about one px each).
//
// createDrawing(svg, scale) gives one drawing its own state (no globals, no ids: two may be on the page at once):
//   update(readings)  puts the readings of thermal-math.js readingsOf() in; only what changed is written
//   tick(seconds)     moves the fluids and turns the wheels by their speeds
//   moving            whether anything has a speed

import { SVG_NS, svg as make } from '../shared/dom.js';
import { setAttr, setText } from '../shared/live.js';
import { DASH, NBSP } from '../shared/units.js';
import { path } from './thermal-path.js';

// moving fluid: each one has dashes of its own, so fluids and loops are told apart without their colours (lengths along
// the pipe at scale 1, as the speeds are; the round ends add to a dash, so the 1 is a dot)
const PATTERNS = { coolant: [54, 90], coolant2: [54, 58, 1, 58], hot: [30, 54], liquid: [96, 66], cold: [1, 46] };
const THIN = ' ';

/** An empty <svg> for a drawing. What it says is in the readings list too, so a screen reader skips it. */
export const drawingSvg = ([w, height], layout) => make('svg', { class: 'th-svg', viewBox: `0 0 ${w} ${height}`, 'data-layout': layout, 'aria-hidden': 'true', focusable: 'false' });

export function createDrawing(svg, scale) {
  const painters = [], flows = [], wheels = [], along = {};
  let readings = null;

  const el = (p, tag, a = {}, t = null) => {
    const e = document.createElementNS(SVG_NS, tag);
    for (const k in a) if (a[k] != null) e.setAttribute(k, a[k]);
    if (t != null) e.textContent = t;
    p.append(e);
    return e;
  };
  /** f(readings) runs on every update. */
  const paint = (f) => { painters.push(f); };
  /** A part that shows only while test(readings) holds. */
  const on = (node, test) => { paint((r) => setAttr(node, 'display', test(r) ? null : 'none')); return node; };
  // from the bottom up: what pipes lie on, pipes with nothing moving in them, the others, their fluid, its arrows, parts
  const [under, idle, live, fluid, heads, top] = ['under', 'idle', 'live', 'fluid', 'heads', 'top'].map((n) => el(svg, 'g', { class: `th-${n}` }));

  /** A group for one part, with the car's own name for it, shown when it is pointed at. */
  const part = (car, attrs = {}, p = top) => { const g = el(p, 'g', attrs); if (car) el(g, 'title', {}, car); return g; };
  const text = (p, x, y, words, cls = 'th-name', anchor = 'start') => el(p, 'text', { x, y, class: cls, 'text-anchor': anchor }, words);
  /** A reading: of(readings) gives { number, unit, of }; without one the dash, with the unit it would have (`of`). */
  const value = (p, x, y, of, cls = 'th-num', anchor = 'start') => {
    const t = text(p, x, y, null, cls, anchor), a = el(t, 'tspan', {}, DASH), b = el(t, 'tspan', { class: 'th-unit' });
    paint((r) => { const v = of(r); setText(a, v.number); setText(b, (v.number === DASH ? NBSP : THIN) + (v.unit || v.of)); setAttr(t, 'data-none', v.number === DASH ? '' : null); });
    return t;
  };
  /** Words that follow the readings: of(readings) gives them, '' for none. */
  const words = (p, x, y, of, cls = 'th-name', anchor = 'start') => { const t = text(p, x, y, '', cls, anchor); paint((r) => setText(t, of(r))); return t; };
  /** An arrow head at x, y that points `deg` degrees round from the right. */
  const arrow = (p, x, y, deg, size = svg.dataset.layout === 'tall' ? 0.85 : 1) => el(p, 'path', { d: 'M-8 -10L8 0L-8 10Z', class: 'th-arrow', transform: `translate(${x} ${y}) rotate(${deg}) scale(${size})` });
  /** A part as a card: the pipe goes in at one side and out at another. `lit(readings)`: it is in use. */
  const card = (x, y, width, height, { car = null, lit = null, tone = null } = {}) => {
    const g = part(car, { class: 'th-card', 'data-tone': tone });
    el(g, 'rect', { x, y, width, height, rx: 12 });
    if (lit) paint((r) => setAttr(g, 'data-lit', lit(r) ? '' : null));
    return g;
  };

  /**
   * A pipe along points [x, y, corner radius], the way its fluid runs.
   *   state(readings)  'on' (fluid in it), 'idle' (nothing runs here: its colour, faint), 'still' or 'unknown' (grey)
   *                    or null (not there)
   *   tone             the fluid: hot, liquid, cold, coolant, coolant2     speed  the name of its speed (readings.speed)
   *   closed           the line is a ring: whole patterns fit into it
   *   from             how far along the pattern is counted from, so pipes that share a stretch are in step: 0, 'end',
   *                    or the place [x, y] they share
   *   arrows           [x, y, degrees]: where an arrow says which way it runs
   */
  const pipe = (pts, { state, tone = null, speed = 'refrigerant', closed = false, from = 0, arrows = [] }) => {
    const pattern = PATTERNS[tone] ?? PATTERNS.coolant, period = pattern.reduce((m, n) => m + n);
    const p = path(pts), a = el(idle, 'path', { d: p.d, class: 'th-pipe' }), b = el(live, 'path', { d: p.d, class: 'th-pipe', 'data-tone': tone });
    const s = el(fluid, 'path', { d: p.d, class: 'th-flow', 'data-tone': tone }), g = el(heads, 'g', { 'data-tone': tone });
    const k = closed ? p.length / Math.max(1, Math.round(p.length / (period * scale))) / period : scale;
    s.setAttribute('stroke-dasharray', pattern.map((v) => +(v * k).toFixed(3)).join(' '));
    for (const a of arrows) arrow(g, ...a);
    const flow = { s, speed, period: period * k, start: from === 'end' ? p.length : from ? p.nearest(...from) : 0, shown: false };
    flows.push(flow);
    along[speed] ??= 0;
    paint((r) => {
      const now = state(r);
      flow.shown = now === 'on';
      setAttr(a, 'display', now && now !== 'on' ? null : 'none');
      setAttr(a, 'data-tone', now === 'idle' ? tone : null);
      for (const e of [b, s, g]) setAttr(e, 'display', flow.shown ? null : 'none');
    });
  };

  /**
   * A valve on a pipe that runs at `deg` there: an arrow along the pipe while it is open, a bar across it while it is
   * closed, a question mark in a dashed ring while that is not known. `open(readings)`: true, false or null.
   */
  const valve = (x, y, deg, { open, tone, car, r = 15 }) => {
    const g = part(car, { class: 'th-valve', 'data-tone': tone, transform: `translate(${x} ${y})` });
    el(g, 'circle', { r });
    const turn = el(g, 'g', { transform: `rotate(${deg})` });
    on(el(turn, 'path', { class: 'th-open', d: `M${-r * 0.36} ${-r * 0.5}L${r * 0.58} 0L${-r * 0.36} ${r * 0.5}Z` }), (s) => open(s) === true);
    on(el(turn, 'path', { class: 'th-shut', d: `M0 ${-r * 0.54}V${r * 0.54}` }), (s) => open(s) === false);
    on(text(g, 0, r * 0.36, '?', 'th-ask', 'middle'), (s) => open(s) == null);
    paint((s) => { const o = open(s); setAttr(g, 'data-state', o == null ? 'unknown' : o ? 'open' : 'closed'); });
    return g;
  };

  /** A part in the colour of its fluid: tone is a name, or of(readings). */
  const toned = (g, tone) => { if (typeof tone === 'function') paint((r) => setAttr(g, 'data-tone', tone(r))); else setAttr(g, 'data-tone', tone); return g; };
  /** A wheel of curved blades that turns with a reading in RPM: a pump, a fan, the compressor. */
  const wheel = (p, x, y, r, key, tone = null) => {
    const g = toned(el(p, 'g', { class: 'th-wheel', transform: `translate(${x} ${y})` }), tone);
    el(g, 'circle', { r });
    const s = el(g, 'g'), e = r * 0.76;
    let d = '';
    for (let i = 0; i < 6; i++) {
      const a = (i * Math.PI) / 3, pt = (R, t) => `${(R * Math.cos(a + t)).toFixed(2)} ${(R * Math.sin(a + t)).toFixed(2)}`;
      d += `M${pt(e * 0.24, -0.5)}Q${pt(e * 0.7, -0.62)} ${pt(e, -0.12)}Q${pt(e * 0.72, 0.1)} ${pt(e * 0.24, 0.5)}Z`;
    }
    el(s, 'path', { d });
    paint((k) => setAttr(g, 'data-none', k.num(key) == null ? '' : null));
    wheels.push({ s, key, turn: 0 });
    return g;
  };

  // (a dash pattern with a positive offset starts that much further on: the fluid moves forward as the offset falls)
  const offsets = () => { for (const f of flows) if (f.shown) f.s.setAttribute('stroke-dashoffset', (-((f.start + along[f.speed] * scale) % f.period)).toFixed(2)); };
  return {
    el, under, top, paint, on, toned, part, text, value, words, card, arrow, pipe, valve, wheel,
    update(r) { readings = r; for (const f of painters) f(r); offsets(); },
    tick(dt) {
      if (!readings) return;
      for (const k in along) along[k] += readings.speed[k] * dt;
      offsets();
      for (const w of wheels) { const v = readings.spin(w.key); if (v) { w.turn = (w.turn + v * dt) % 360; w.s.setAttribute('transform', `rotate(${w.turn.toFixed(1)})`); } }
    },
    get moving() { return !!readings && (flows.some((f) => f.shown && readings.speed[f.speed] > 0) || wheels.some((w) => readings.spin(w.key) > 0)); },
  };
}
