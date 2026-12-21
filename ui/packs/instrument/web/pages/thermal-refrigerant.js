// The refrigerant circuit of the Thermal page, as one ring the refrigerant runs clockwise: on the left it takes heat in
// (evaporator, chiller), the compressor in the middle makes it hot, on the right it gives the heat off (condensers), and
// the liquid goes back along the bottom. On a phone (tall) the ring stands upright: heat off above, heat in below.
//
// Every way through is one pipe from one part to the next, and the ways that share a stretch lie on each other there
// with their fluid in step, so a stretch moves as soon as one of them does and no dash is cut where two ways meet.
// Between the evaporator and the cabin's condensers, the parts that cool and warm it, is the cabin's air
// (thermal-cabin.js); the upright drawing has no room there and is that much longer at its end.
// A valve whose reading is missing is grey and nothing runs through it; with no word from the compressor all is grey.

import { setAttr } from '../shared/live.js';
import { CABIN_HEIGHT, drawCabin } from './thermal-cabin.js';
import { pressure, rpm, temperature } from './thermal-math.js';

const R = 16, MID = 'middle';
const SIZE = { wide: [1160, 566], tall: [350, 730] }, SCALE = { wide: 0.5, tall: 0.36 };
export const refrigerantSize = (tall) => SIZE[tall ? 'tall' : 'wide'];
export const refrigerantScale = (tall) => SCALE[tall ? 'tall' : 'wide'];

/** The car's own names for the parts and the valves. */
const CAR = { evap: 'Cabin Evaporator', chill: 'Chiller', ccl: 'Cabin Condensers (Left)', ccr: 'Cabin Condensers (Right)', lcc: 'Liquid Cooled Condenser (LCC)', suction: 'Suction', discharge: 'Discharge', liquid: 'Liquid', comp: 'Compressor' };
const CAR_VALVE = { recirc: 'Recirc Valve', lcc: 'LCC Valve', sol: 'LCC Solenoid', ccl: 'CCL Valve', ccr: 'CCR Valve', chill: 'Chiller Valve', evap: 'Evaporator Valve' };
const HOT = ['ccl', 'ccr', 'lcc', 'sol'];

const deg = (k) => (r) => temperature(r.num(k));
/** Refrigerant runs through one of these valves. */
const any = (...k) => (r) => r.comp === true && k.some((x) => r.open[x] === true);
const running = (r) => r.comp === true;
const HEAT = ['evap', 'chill'];
/** The liquid's ways back: from each condenser through `meet`, where its reading is, to each part that takes heat in. A
 * way whose other end has no open valve goes as far as `meet`. `arrows`: on the stretch before and after `meet`, and
 * right after a condenser (out, by its y) and right before a part (into). */
function liquid(run, outs, sources, way, meet, arrows) {
  for (const [k, head] of outs) {
    const y = head[0][1];
    run([...head, ...way[0], meet], 'liquid', (r) => any(...k)(r) && !any(...HEAT)(r), { from: 'end', arrows: [arrows.out(y), ...arrows.before] });
    for (const s of HEAT) run([...head, ...way[0], ...way[1], ...sources[s]], 'liquid', (r) => any(...k)(r) && any(s)(r), { from: meet, arrows: [arrows.out(y), ...arrows.before, ...arrows.after, arrows.into[s]], quiet: true });
  }
  for (const s of HEAT) run([meet, ...way[1], ...sources[s]], 'liquid', (r) => any(s)(r) && !any(...HOT)(r), { arrows: [...arrows.after, arrows.into[s]] });
}
const compressor = (r) => (r.comp == null ? '' : r.comp ? 'Running' : 'Off');
/** What a heat exchanger does while refrigerant runs through it, or that it is not in use: the compressor stands, or
 * every valve to it is closed (either one of two side by side lets refrigerant through). */
const doing = (words, keys) => (r) => (any(...keys)(r) ? words : r.comp === false || keys.every((k) => r.open[k] === false) ? 'Not in use' : 'Unknown');

export function drawRefrigerant(kit, { tall, pressureUnit }) {
  const { text, words, value, card, part, top } = kit, pad = tall ? 12 : 16;
  (tall ? drawTall : drawWide)({
    ...kit,
    run: (pts, tone, test, { quiet = false, ...more } = {}) => kit.pipe(pts, { tone, state: (r) => (r.comp == null ? 'unknown' : test(r) ? 'on' : quiet ? null : 'idle'), ...more }),
    /** A valve with its state written at x1, y1 (and a name over it). */
    tap(x, y, angle, k, tone, x1, y1, anchor = MID, name = null) {
      kit.valve(x, y, angle, { open: (r) => r.open[k], tone, car: CAR_VALVE[k] });
      if (name) text(top, x1, y1 - 17, name, 'th-name', anchor);
      words(top, x1, y1, (r) => r.standing(k), 'th-state', anchor);
    },
    /** The fluid's name, its pressure and its temperature, each at [x, y, anchor]. */
    fluid(name, tone, p, t, car, a, b, c) {
      const g = part(car, { 'data-tone': tone });
      text(g, a[0], a[1], name, 'th-fluid', a[2]); value(g, b[0], b[1], (r) => pressure(r.num(p), pressureUnit()), 'th-num', b[2]); value(g, c[0], c[1], deg(t), 'th-num', c[2]);
    },
    exchanger(x, y, w, height, name, tone, does, keys) {
      const g = card(x, y, w, height, { car: CAR[keys[0]], tone, lit: any(...keys) }), m = y + height / 2;
      text(g, x + pad, m - 4, name, 'th-strong'); words(g, x + pad, m + 17, doing(does, keys), 'th-small');
    },
  });
}

function drawWide(kit) {
  const { run, tap, fluid, exchanger, card, text, words, value, wheel, top } = kit;
  const left = 32, right = 1128, hot = 752, cold = 408, mid = 252, low = 540, meet = 580; // the upright pipes, the compressor's line, the liquid's line and its reading
  const sinks = { ccl: 96, ccr: 206, lcc: 330, sol: 416 }, outs = [[['ccl'], 96], [['ccr'], 206], [['lcc', 'sol'], 373]], sources = { evap: 104, chill: 374 }, leaves = [686, mid, 0], enters = [479, mid, 0];
  run([[582, mid], [hot - R, mid]], 'hot', (r) => running(r) && !any(...HOT, 'recirc')(r), { arrows: [leaves] });
  for (const k of HOT) run([[582, mid], [hot, mid, R], [hot, sinks[k], R], [860, sinks[k]]], 'hot', any(k), { arrows: [leaves, [840, sinks[k], 0], ...(k === 'ccr' ? [] : [[hot, k === 'ccl' ? 150 : 296, k === 'ccl' ? -90 : 90]])] });
  run([[582, mid], [708, mid, R], [708, 440, R], [452, 440, R], [452, mid + 6]], 'hot', any('recirc'), { arrows: [leaves, [708, 350, 90], [516, 440, 180], [452, 350, -90]] });
  liquid(run, outs.map(([k, y]) => [k, [[1060, y], [right, y, R]]]), { evap: [[left, sources.evap, R], [160, sources.evap]], chill: [[left, sources.chill, R], [160, sources.chill]] }, [[[right, low, R]], [[left, low, R]]], [meet, low],
    { out: (y) => [1097, y, 0], before: [[right, 470, 90], [860, low, 180]], after: [[240, low, 180], [left, 458, -90]], into: { evap: [118, sources.evap, 0], chill: [118, sources.chill, 0] } });
  for (const k in sources) run([[350, sources[k]], [cold, sources[k], R], [cold, mid, R], [582, mid]], 'cold', any(k), { from: 'end', arrows: [[378, sources[k], 0], [cold, k === 'evap' ? 178 : 314, k === 'evap' ? 90 : -90], enters] });
  run([[452, mid], [582, mid]], 'cold', any('recirc'), { from: 'end', arrows: [enters] });

  text(top, 136, 32, 'Takes heat in', 'th-cap'); text(top, 860, 32, 'Gives heat off', 'th-cap');
  exchanger(136, 54, 218, 100, 'Cabin evaporator', 'cold', 'Cools the cabin air', ['evap']);
  exchanger(136, 324, 218, 100, 'Chiller', 'cold', 'Cools the coolant', ['chill']);
  exchanger(860, 54, 222, 84, 'Left cabin condenser', 'hot', 'Warms the cabin air', ['ccl']);
  exchanger(860, 164, 222, 84, 'Right cabin condenser', 'hot', 'Warms the cabin air', ['ccr']);
  exchanger(860, 290, 222, 166, 'Liquid-cooled condenser', 'hot', 'Warms the coolant', ['lcc', 'sol']);
  for (const k of HOT) tap(806, sinks[k], 0, k, 'hot', 806, sinks[k] + (k === 'sol' ? 50 : 32), MID, k === 'sol' ? 'On/off valve' : null);
  for (const k in sources) tap(84, sources[k], 0, k, 'liquid', 84, sources[k] + 32);
  tap(meet, 440, 180, 'recirc', 'hot', meet, 490, MID, 'Recirculation');

  drawCabin(kit, 432, 14, 296);

  const g = card(500, 170, 164, 164, { car: CAR.comp, lit: running });
  wheel(g, 582, 208, 22, 'compressor_rpm'); text(g, 582, 262, 'Compressor', 'th-strong', MID); words(g, 582, 283, compressor, 'th-state', MID); value(g, 582, 313, (r) => rpm(r.num('compressor_rpm')), 'th-num', MID);
  fluid('Cold gas', 'cold', 'suction_kpa', 'suction_c', CAR.suction, [456, mid - 64, MID], [456, mid - 40, MID], [456, mid - 17, MID]);
  fluid('Hot gas', 'hot', 'discharge_kpa', 'discharge_c', CAR.discharge, [708, mid - 64, MID], [708, mid - 40, MID], [708, mid - 17, MID]);
  fluid('Liquid', 'liquid', 'liquid_kpa', 'liquid_c', CAR.liquid, [meet - 46, low - 16, 'end'], [meet, low - 16, MID], [meet + 46, low - 16, 'start']);
}

function drawTall(kit) {
  const { run, tap, fluid, exchanger, card, text, words, value, top, paint } = kit;
  const side = 16, right = 336, x = 170, up = 352, down = 500, meet = 426; // the hot and cold pipe, the liquid's, the compressor's, where it turns, the liquid's reading
  const sinks = { ccl: 46, ccr: 126, lcc: 204, sol: 262 }, outs = [[['ccl'], 46], [['ccr'], 126], [['lcc', 'sol'], 233]], sources = { evap: 600, chill: 688 };
  const leaves = [100, up, 180], enters = [100, down, 0];
  run([[x, meet], [x, up, R], [side + R, up]], 'hot', (r) => running(r) && !any(...HOT, 'recirc')(r), { arrows: [leaves] });
  for (const k of HOT) run([[x, meet], [x, up, R], [side, up, R], [side, sinks[k], R], [120, sinks[k]]], 'hot', any(k), { arrows: [leaves, [side, 312, -90], [93, sinks[k], 0]] });
  run([[x, meet], [x, up, R], [side, up, R], [side, down - R]], 'hot', any('recirc'), { arrows: [leaves, [side, 388, 90], [side, 464, 90]] });
  liquid(run, outs.map(([k, y]) => [k, [[300, y], [right, y, 10]]]), { evap: [[right, sources.evap, R], [230, sources.evap]], chill: [[right, sources.chill, R], [230, sources.chill]] }, [[], []], [right, meet],
    { out: (y) => [316, y, 0], before: [[right, 330, 90]], after: [[right, 540, 90]], into: { evap: [252, sources.evap, 180], chill: [252, sources.chill, 180] } });
  for (const k in sources) run([[60, sources[k]], [side, sources[k], 10], [side, down, R], [x, down, R], [x, meet]], 'cold', any(k), { from: 'end', arrows: [[38, sources[k], 180], [side, 552, -90], enters] });
  run([[side, down - R], [side, down, R], [x, down, R], [x, meet]], 'cold', any('recirc'), { from: 'end', arrows: [enters] });

  exchanger(108, 18, 198, 56, 'Left cabin condenser', 'hot', 'Warms the cabin air', ['ccl']);
  exchanger(108, 98, 198, 56, 'Right cabin condenser', 'hot', 'Warms the cabin air', ['ccr']);
  exchanger(108, 180, 198, 106, 'Liquid-cooled condenser', 'hot', 'Warms the coolant', ['lcc', 'sol']);
  for (const k of HOT) tap(64, sinks[k], 0, k, 'hot', 64, sinks[k] + (k === 'sol' ? 47 : 30), MID, k === 'sol' ? 'On/off valve' : null);
  tap(side, meet, 90, 'recirc', 'hot', 38, meet + 14, 'start', 'Recirculation');
  const g = card(134, 380, 108, 92, { car: CAR.comp, lit: running });
  text(g, 146, 404, 'Compressor', 'th-strong'); words(g, 146, 426, compressor, 'th-state'); value(g, 146, 455, (r) => rpm(r.num('compressor_rpm')));
  fluid('Hot gas', 'hot', 'discharge_kpa', 'discharge_c', CAR.discharge, [40, up - 14], [102, up - 14], [184, up - 14]);
  fluid('Cold gas', 'cold', 'suction_kpa', 'suction_c', CAR.suction, [40, down + 26], [110, down + 26], [190, down + 26]);
  fluid('Liquid', 'liquid', 'liquid_kpa', 'liquid_c', CAR.liquid, [322, meet - 18, 'end'], [322, meet + 5, 'end'], [322, meet + 27, 'end']);
  exchanger(50, 572, 188, 56, 'Cabin evaporator', 'cold', 'Cools the cabin air', ['evap']);
  exchanger(50, 660, 188, 56, 'Chiller', 'cold', 'Cools the coolant', ['chill']);
  for (const k in sources) tap(282, sources[k], 180, k, 'liquid', 282, sources[k] + 31);

  const [width, height] = SIZE.tall, cabin = drawCabin(kit, 12, height + 10, 326);
  paint(() => setAttr(top.ownerSVGElement, 'viewBox', `0 0 ${width} ${cabin() ? height + 10 + CABIN_HEIGHT + 4 : height}`));
}
