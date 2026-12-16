// The coolant loops of the Thermal page. The octovalve is in the middle and the four lengths of pipe it joins lie around
// it, in the one order in which none of them ever crosses another, whichever way the valve stands:
//   P  motor pump, loop inlet, inverters, charger and DC-DC converter, bottle, liquid-cooled condenser
//   R  radiator      C  battery pump, chiller      B  loop inlet, computers, battery
// Two layouts: wide (a computer) and tall (a phone). Each length starts at the port its coolant leaves the valve by.
// Every reading stands in the card of its part, which lies on the pipe.

import { setAttr } from '../shared/live.js';
import { DASH } from '../shared/units.js';
import { path } from './thermal-path.js';
import { LOOPS, bottleWords, flowRate, loopParts, rpm, temperature } from './thermal-math.js';

const deg = (k) => (r) => temperature(r.num(k)), turns = (k) => (r) => rpm(r.num(k)), litres = (k) => (r) => flowRate(r.num(k), r.num(k) < 10 ? 1 : 0);
const MID = 'middle';

/* Both layouts: where each length runs (lengths), what joins two of them inside the valve (joins: from the end of the first
 * to the start of the second), the arrows on both ([x, y, degrees]: one on every stretch between two parts, one in every
 * passage), and the passage the radiator's two pipes share while it is bypassed (dead: [points]). */

/* ---- wide: the valve's ports are two to a side, P on the left, then clockwise R, C, B */
const X = 692, Y = 266, HALF = 104, NAME = 48, A = 56, D = 80; // the valve's centre, half its side, the strip with its name, how far a port is from the middle, where a slant turns
const UP = Y - A, LOW = Y + A, WEST = X - A, EAST = X + A;
const WIDE = {
  size: [1160, 550], scale: 0.5,
  lengths: {
    P: [[X - HALF, LOW], [110, LOW], [110, UP], [X - HALF, UP]],
    R: [[WEST, Y - HALF], [WEST, 40], [EAST, 40], [EAST, Y - HALF]],
    C: [[X + HALF, UP], [1066, UP, 22], [1066, LOW, 22], [X + HALF, LOW]],
    B: [[EAST, Y + HALF], [EAST, 513], [WEST, 513], [WEST, Y + HALF]],
  },
  joins: {
    PR: [[WEST, UP, 26]], RC: [[EAST, UP, 26]], CB: [[EAST, LOW, 26]], BP: [[WEST, LOW, 26]], PC: [],
    RP: [[EAST, Y - D, 20], [X - D, LOW, 20]], BC: [[WEST, Y + D, 20], [X + D, UP, 20]],
    PB: [[X - D, UP, 20], [EAST, Y + D, 20]], CR: [[X + D, LOW, 20], [WEST, Y - D, 20]],
  },
  dead: [[WEST, Y - 86, 12], [EAST, Y - 86, 12]],
  arrows: {
    P: [[576, LOW, 180], [392, LOW, 180], [208, LOW, 180], [207, UP, 0], [350, UP, 0], [576, UP, 0]],
    R: [[WEST, 92, -90], [EAST, 92, 90]], C: [[805, UP, 0], [977, UP, 0], [930, LOW, 180]],
    B: [[EAST, 382, 90], [EAST, 469, 90], [691, 513, 180], [WEST, 430, -90]],
    PR: [[WEST - 8, UP - 8, -45]], RC: [[EAST + 8, UP - 8, 45]], CB: [[EAST + 8, LOW + 8, 135]], BP: [[WEST - 8, LOW + 8, -135]], PC: [[X, UP, 0]],
    RP: [[X - 12, Y - 12, 135]], BC: [[X + 12, Y + 12, -45]], PB: [[X - 12, Y + 12, 45]], CR: [[X + 12, Y - 12, -135]],
  },
  valve: [X - HALF, Y - HALF - NAME, 2 * HALF, 2 * HALF + NAME],
};

/* ---- tall: P and R above the valve, B and C below it; p1, r0 and r1 are not over their neighbours b1, c0 and c1 */
const T = { p0: 58, p1: 189, r0: 266, r1: 318, b1: 136, c0: 211, c1: 289, top: 362, bottom: 488 };
const step = (from, to) => [[from, T.top + 61, 12], [to, T.top + 61, 12]];
const TALL = {
  size: [350, 820], scale: 0.36,
  lengths: {
    P: [[T.p0, T.top], [T.p0, 60], [T.p1, 60], [T.p1, T.top]], R: [[T.r0, T.top], [T.r0, 200], [T.r1, 200], [T.r1, T.top]],
    C: [[T.c1, T.bottom], [T.c1, 646], [T.c0, 646], [T.c0, T.bottom]], B: [[T.b1, T.bottom], [T.b1, 783], [T.p0, 783], [T.p0, T.bottom]],
  },
  joins: {
    PR: [[T.p1, T.top + 24, 14], [T.r0, T.top + 24, 14]], RP: [[T.r1, T.top + 47, 14], [T.p0, T.top + 47, 14]], BP: [],
    CB: [[T.c0, T.bottom - 24, 14], [T.b1, T.bottom - 24, 14]], BC: [[T.p0, T.bottom - 47, 14], [T.c1, T.bottom - 47, 14]],
    PC: [[T.p1, T.top + 47, 14], [T.c1, T.top + 47, 14]], RC: step(T.r1, T.c1), PB: step(T.p1, T.b1), CR: step(T.c0, T.r0),
  },
  dead: [[T.r0, T.top + 17, 12], [T.r1, T.top + 17, 12]],
  arrows: {
    P: [[T.p0, 321, -90], [T.p0, 217, -90], [T.p0, 119, -90], [T.p1, 119, 90], [T.p1, 201, 90], [T.p1, 313, 90]],
    R: [[T.r0, 307, -90], [T.r1, 307, 90]], C: [[T.c1, 499, 90], [T.c1, 603, 90], [T.c0, 552, -90]],
    B: [[T.b1, 499, 90], [T.b1, 597, 90], [T.b1, 739, 90], [T.p0, 640, -90]],
    PR: [[228, T.top + 24, 0]], RP: [[188, T.top + 47, 180]], BP: [[T.p0, 425, -90]], CB: [[173, T.bottom - 24, 180]], BC: [[173, T.bottom - 47, 0]],
    PC: [[239, T.top + 47, 0]], RC: [[T.r1, T.top + 32, 90]], PB: [[162, T.top + 61, 180]], CR: [[239, T.top + 61, 0]],
  },
  valve: [6, 332, 338, 156],
};
const layout = (tall) => (tall ? TALL : WIDE);
export const coolantSize = (tall) => layout(tall).size;
export const coolantScale = (tall) => layout(tall).scale;

/** The car's own names for the parts. */
const CAR = {
  pump: 'PT Pump', inlet: 'PT Loop Inlet', bottle: 'Coolant Bottle', lcc: 'LCC', octo: 'Octovalve', radiator: 'Radiator, Radiator Fan and Ambient Air',
  batteryPump: 'Battery Pump', chiller: 'Chiller', batteryInlet: 'Battery Loop Inlet', electronics: 'PCS and Drive Inverters', computers: 'Autopilot and Infotainment', battery: 'HV Battery',
};
/** In the order the coolant meets them. */
const ELECTRONICS = [['DC-DC', 'dcdc_c'], ['Charger', 'charger_c'], ['Rear inverter', 'rear_inverter_c'], ['Front inverter', 'front_inverter_c']];

export function drawCoolant(kit, { tall }) {
  const L = layout(tall), { el, on, under, part, pipe } = kit, [x, y, width, height] = L.valve;
  const body = part(CAR.octo, { class: 'th-octo' }, under);
  el(body, 'rect', { x, y, width, height, rx: 16 });
  /** The passages through the valve's body while it stands this way. */
  const bores = (loop, lines) => { const g = on(el(body, 'g', { class: 'th-bores' }), (r) => r.loop === loop); for (const pts of lines) { const b = el(g, 'g', { class: 'th-bore' }), d = String(path(pts)); el(b, 'path', { d }); el(b, 'path', { d }); } };
  const passage = (n, next) => [L.lengths[n].at(-1), ...L.joins[n + next], L.lengths[next][0]];

  // each way the valve stands: its rings. Only the joins inside the valve differ
  for (const loop in LOOPS) {
    const rings = loopParts(loop).map(([names]) => [...names].map((n, k) => [n, names[k + 1] ?? names[0]])), dead = [L.lengths.R[0], ...L.dead, L.lengths.R.at(-1)];
    const bypassed = !rings.flat().some(([n]) => n === 'R');
    bores(loop, [...rings.flat().map((j) => passage(...j)), ...(bypassed ? [dead] : [])]);
    if (bypassed) pipe(dead, { state: (r) => (r.loop === loop ? 'idle' : null) });
    loopParts(loop).forEach(([names, speed], i) => {
      const q = [...names].flatMap((n, k) => [...L.lengths[n], ...L.joins[n + (names[k + 1] ?? names[0])]]);
      const middle = [(q.at(-1)[0] + q[0][0]) / 2, (q.at(-1)[1] + q[0][1]) / 2];
      pipe([middle, ...q, middle], { state: (r) => (r.loop !== loop ? null : r.still[speed] ? 'still' : 'on'), tone: i ? 'coolant2' : 'coolant', speed, closed: true, arrows: rings[i].flatMap(([n, next]) => [...L.arrows[n], ...L.arrows[n + next]]) });
    });
  }
  // a length the valve leaves out, and all four while it is not known how the valve stands: grey, joined to nothing
  for (const n in L.lengths) pipe(L.lengths[n], { state: (r) => (r.loop == null ? 'unknown' : loopParts(r.loop).some(([names]) => names.includes(n)) ? null : 'idle') });
  (tall ? partsTall : partsWide)(kit);
}

const octovalve = (r) => (r.loop ? LOOPS[r.loop] : r.num('octovalve_deg') == null ? DASH : 'Unknown position');
const cooling = (r) => r.loop != null && r.loop !== 'bypass';
const radiator = (r) => (r.loop == null ? '' : cooling(r) ? 'In use' : 'Bypassed');
// the colour of the ring a length of pipe is in
const toneOf = (n) => (r) => (loopParts(r.loop)[1]?.[0].includes(n) ? 'coolant2' : 'coolant');
/** Coolant moves through this length. */
const runs = (n) => (r) => loopParts(r.loop).some(([names, speed]) => names.includes(n) && !r.still[speed]);
/** In the card of the power electronics: arrows from one to the next, and the line they are on (a computer has the room). */
function order({ el, on, toned, arrow }, g, arrows, rail) {
  const s = el(g, 'g', { class: 'th-order' }), flowing = on(el(s, 'g'), runs('P'));
  paintTone(toned, s);
  if (rail) { el(s, 'path', { d: `M${rail[0]} ${rail.at(-1)}V${rail[1]}`, class: 'th-rail' }); for (const y of rail.slice(1)) el(s, 'circle', { cx: rail[0], cy: y, r: 4.5, class: 'th-stop' }); s.append(flowing); }
  for (const a of arrows) arrow(flowing, ...a, 0.6);
}
const paintTone = (toned, g) => toned(g, (r) => (runs('P')(r) ? 'coolant' : null));
/** The Autopilot computer's temperature, or that it is asleep. */
function autopilot({ value, text, on }, ...at) {
  on(value(...at, deg('autopilot_c')), (r) => !r.sleeps('autopilot_c'));
  on(text(...at, 'Asleep', 'th-state'), (r) => r.sleeps('autopilot_c'));
}
/** What the car says of the coolant bottle. */
function bottle({ words, paint }, ...at) {
  const t = words(...at.slice(0, 3), (r) => bottleWords(r.is('coolant_ok')), 'th-state', at[3]);
  paint((r) => setAttr(t, 'data-low', r.is('coolant_ok') === false ? '' : null));
}
// the chiller and the liquid-cooled condenser: refrigerant runs through them too, and their valves say whether it does
const chills = (r) => r.comp === true && r.open.chill === true, warms = (r) => r.comp === true && (r.open.lcc === true || r.open.sol === true);
const chiller = (r) => r.standing('chill');
const condenser = (r) => (r.open.lcc ? r.standing('lcc') : r.open.sol ? 'Open' : r.open.lcc === false && r.open.sol === false ? 'Closed' : 'Unknown');

function partsWide(kit) {
  const { card, text, value, words, wheel } = kit;
  /** A card on the pipe at y: its name, then a row of what it reads. */
  const put = (x, y, width, name, opts) => { const g = card(x, y - 31, width, 62, opts); text(g, x + 12, y - 9, name, 'th-strong'); return g; };
  const pair = (g, x, y, name, of, gap) => { text(g, x, y, name); value(g, x + gap, y + 1, of); };
  // P
  let g = put(408, LOW, 156, 'Motor loop pump', { car: CAR.pump });
  wheel(g, 435, LOW + 11, 14, 'powertrain_pump_rpm', toneOf('P')); value(g, 456, LOW + 18, turns('powertrain_pump_rpm'));
  g = put(220, LOW, 156, 'Motor loop inlet', { car: CAR.inlet });
  value(g, 232, LOW + 18, deg('powertrain_inlet_c')); value(g, 364, LOW + 18, litres('powertrain_flow_lpm'), 'th-num', 'end');
  g = card(4, 166, 192, 200, { car: CAR.electronics }); text(g, 16, 191, 'Power electronics', 'th-strong');
  ELECTRONICS.forEach(([name, key], i) => {
    // (from the bottom up: the coolant comes in below and leaves above)
    const y = 343 - i * 39;
    text(g, 38, y, name); value(g, 184, y + 1, deg(key), 'th-num', 'end');
  });
  order(kit, g, [318, 279, 240].map((y) => [22, y, -90]), [22, 221, 260, 299, 338]);
  g = put(218, UP, 121, 'Coolant bottle', { car: CAR.bottle }); bottle(kit, g, 230, UP + 17);
  g = put(361, UP, 204, 'Liquid-cooled condenser', { car: CAR.lcc, tone: 'hot', lit: warms }); text(g, 373, UP + 17, 'Valve'); words(g, 553, UP + 17, condenser, 'th-state', 'end');
  // R
  g = card(X - 168, 8, 336, 62, { car: CAR.radiator, lit: cooling });
  text(g, 536, 30, 'Radiator', 'th-strong'); words(g, 848, 30, radiator, 'th-state', 'end');
  pair(g, 536, 56, 'Outside air', deg('outside_c'), 74); wheel(g, 702, 50, 14, 'fan_rpm'); pair(g, 724, 56, 'Fan', turns('fan_rpm'), 30);
  // the valve: its name on a strip that the pipes go under
  g = card(X - HALF, Y - HALF - NAME, 2 * HALF, NAME, { car: CAR.octo }); text(g, X, Y - HALF - 29, 'Octovalve', 'th-name', MID); words(g, X, Y - HALF - 11, octovalve, 'th-strong', MID);
  // C
  g = put(815, UP, 152, 'Battery loop pump', { car: CAR.batteryPump });
  wheel(g, 842, UP + 11, 14, 'battery_pump_rpm', toneOf('C')); value(g, 863, UP + 18, turns('battery_pump_rpm'));
  g = put(987, UP, 170, 'Chiller', { car: CAR.chiller, tone: 'cold', lit: chills }); text(g, 999, UP + 17, 'Valve'); words(g, 1145, UP + 17, chiller, 'th-state', 'end');
  // B
  g = put(EAST - 75, 426, 150, 'Battery loop inlet', { car: CAR.batteryInlet });
  value(g, EAST - 63, 444, deg('battery_inlet_c')); value(g, EAST + 63, 444, litres('battery_flow_lpm'), 'th-num', 'end');
  g = put(710, 513, 296, 'Computers', { car: CAR.computers }); text(g, 722, 530, 'Autopilot'); autopilot(kit, g, 788, 531); pair(g, 856, 530, 'Infotainment', deg('infotainment_c'), 86);
  g = put(404, 513, 268, 'Battery', { car: CAR.battery }); pair(g, 416, 530, 'Warmest', deg('battery_max_c'), 64); pair(g, 544, 530, 'Coolest', deg('battery_min_c'), 58);
}

function partsTall(kit) {
  const { card, text, value, words, wheel } = kit;
  const { p0, p1, c1, b1 } = T;
  const pump = (x, y, half, name, key, n, car) => {
    const g = card(x - half, y, 2 * half, 82, { car });
    wheel(g, x, y + 20, 13, key, toneOf(n)); text(g, x, y + 50, name, 'th-strong', MID); value(g, x, y + 71, turns(key), 'th-num', MID);
  };
  const inlet = (x, y, name, t, f, car) => {
    const g = card(x - 52, y, 104, 76, { car });
    text(g, x, y + 21, name, 'th-strong', MID); value(g, x, y + 43, deg(t), 'th-num', MID); value(g, x, y + 65, litres(f), 'th-num', MID);
  };
  // P
  let g = card(6, 6, 338, 102, { car: CAR.electronics }); text(g, 18, 28, 'Power electronics', 'th-strong');
  ELECTRONICS.forEach(([name, key], i) => { const x = i > 1 ? 182 : 18, y = i % 3 ? 56 : 94; text(g, x, y, name); value(g, x + 150 - (i > 1 ? 0 : 4), y + 1, deg(key), 'th-num', 'end'); });
  order(kit, g, [[26, 71, -90], [173, 51, 0], [T.p1, 71, 90]]);
  inlet(p0, 130, 'Motor inlet', 'powertrain_inlet_c', 'powertrain_flow_lpm', CAR.inlet);
  pump(p0, 228, 52, 'Motor pump', 'powertrain_pump_rpm', 'P', CAR.pump);
  g = card(p1 - 56, 130, 112, 58, { car: CAR.bottle }); text(g, p1, 154, 'Coolant bottle', 'th-strong', MID); bottle(kit, g, p1, 175, MID);
  g = card(p1 - 56, 214, 112, 80, { car: CAR.lcc, tone: 'hot', lit: warms }); text(g, p1, 237, 'Liquid-cooled', 'th-strong', MID); text(g, p1, 255, 'condenser', 'th-strong', MID); words(g, p1, 279, condenser, 'th-state', MID);
  // R
  g = card(249, 130, 95, 150, { car: CAR.radiator, lit: cooling });
  text(g, 258, 152, 'Radiator', 'th-strong'); words(g, 258, 171, radiator, 'th-state');
  text(g, 258, 196, 'Outside air'); value(g, 258, 218, deg('outside_c')); text(g, 258, 245, 'Fan'); wheel(g, 328, 240, 10, 'fan_rpm'); value(g, 258, 267, turns('fan_rpm'));
  // the valve: its name on a strip that the pipes go under
  g = card(6, 332, 338, 30, { car: CAR.octo }); text(g, 18, 352, 'Octovalve'); words(g, 332, 352, octovalve, 'th-strong', 'end');
  // C
  pump(c1, 510, 55, 'Battery pump', 'battery_pump_rpm', 'C', CAR.batteryPump);
  g = card(196, 614, 148, 62, { car: CAR.chiller, tone: 'cold', lit: chills }); text(g, 270, 640, 'Chiller', 'th-strong', MID); words(g, 270, 661, chiller, 'th-state', MID);
  // B
  inlet(b1, 510, 'Battery inlet', 'battery_inlet_c', 'battery_flow_lpm', CAR.batteryInlet);
  g = card(76, 608, 110, 118, { car: CAR.computers }); text(g, 86, 630, 'Computers', 'th-strong');
  text(g, 86, 652, 'Autopilot'); autopilot(kit, g, 86, 673); text(g, 86, 696, 'Infotainment'); value(g, 86, 717, deg('infotainment_c'));
  g = card(6, 752, 338, 62, { car: CAR.battery }); text(g, 18, 774, 'Battery', 'th-strong');
  text(g, 18, 800, 'Warmest'); value(g, 164, 801, deg('battery_max_c'), 'th-num', 'end'); text(g, 186, 800, 'Coolest'); value(g, 332, 801, deg('battery_min_c'), 'th-num', 'end');
}
