// "Cabin air" in the refrigerant drawing of the Thermal page: where the air blows now (windshield, vents, floor), how
// fast the fan turns and whether defrost or defog is on. A way in use has its colour, a bold name and arrows of air; one
// not in use has none of them, one not known has a dash. Nothing in it moves. It is there once the car has said
// something of its climate, and then stays. What it says is in the readings list too, which a screen reader reads.

import { setAttr } from '../shared/live.js';
import { DASH } from '../shared/units.js';
import { cabinFanWords, defrostWords } from './thermal-math.js';

export const CABIN_HEIGHT = 140;
const MID = 'middle';

/** Three arrows of air from y to y2 (up or down). */
const air = (y, y2) => [-10, 0, 10].map((x) => `M${x} ${y}V${y2}M${x - 3.5} ${y2 + Math.sign(y - y2) * 3.5}L${x} ${y2}L${x + 3.5} ${y2 + Math.sign(y - y2) * 3.5}`).join('');
/** Each way: its name, its shape round 0 0, its air, and how far down the dash stands in the air's place. */
const WAYS = [
  ['windshield', 'Windshield', 'M-20 -2Q0 -8 20 -2L14 -19Q0 -23 -14 -19Z', air(19, 8), 18],
  ['vents', 'Vents', 'M-20 -19H20V-5H-20ZM-7 -19V-5M7 -19V-5', air(4, 15), 14],
  ['floor', 'Floor', 'M-12 2V19H14Q14 13 6 11L-2 8V2Z', air(-20, -9), -9],
];
const tag = (r) => (['defog', 'defrost'].includes(r.cabin.asked) ? defrostWords(r.cabin) : '');

/** Draws it with its corner at x, y; returns whether it is there. */
export function drawCabin({ el, card, text, words, on, paint }, x, y, width) {
  let there = false;
  const g = on(card(x, y, width, CABIN_HEIGHT, { car: 'Cabin Air', tone: 'air', lit: (r) => !!r.cabin.to?.length }), (r) => (there ||= r.cabin.there));
  text(g, x + 14, y + 24, 'Cabin air', 'th-strong');
  const t = on(el(g, 'g', { class: 'th-tag' }), (r) => tag(r) !== '');
  el(t, 'rect', { x: x + width - 106, y: y + 8, width: 92, height: 23, rx: 11.5 });
  words(t, x + width - 60, y + 24, tag, 'th-state', MID);
  WAYS.forEach(([key, name, shape, arrows, dash], i) => {
    const cx = x + (width * (2 * i + 1)) / 6, cy = y + 66, state = (r) => (r.cabin.to == null ? 'unknown' : r.cabin.to.includes(key) ? 'lit' : 'dim');
    const way = el(g, 'g', { class: 'th-way', 'data-way': key }), at = el(way, 'g', { transform: `translate(${cx} ${cy})` });
    el(at, 'path', { d: shape, class: 'th-shape' });
    on(el(at, 'path', { d: arrows, class: 'th-air' }), (r) => state(r) === 'lit');
    on(text(way, cx, cy + dash, DASH, 'th-state', MID), (r) => state(r) === 'unknown');
    text(way, cx, y + 108, name, 'th-name', MID);
    paint((r) => setAttr(way, 'data-state', state(r)));
  });
  words(g, x + 14, y + 130, (r) => (r.cabin.on === false ? 'Climate off' : `Fan ${cabinFanWords(r.cabin)}`), 'th-state');
  return () => there;
}
