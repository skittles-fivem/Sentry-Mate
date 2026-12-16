// The coolant loops of the Thermal page, as the car's Service Mode draws them: pipes, pumps, radiator, bottle, the
// octovalve in the middle and what each loop cools. drawCoolant(kit) fills a drawing of thermal-draw.js.

import { rail, C } from './thermal-draw.js';
import { LOOPS, temperature, rpm, flowRate, joined } from './thermal-math.js';
import { DASH } from '../shared/units.js';

const SOFT = '#e9e6e2';

export function drawCoolant(kit) {
  const { svg, el, id, url, on, text, value, dot, mask, box, dashed, button, flow, fan, path, paint } = kit;
  const defs = el(svg, 'defs');
  rail(kit);
  const has = (k) => (r) => r.num(k) != null;
  const never = () => false; // (a light of the car's screen with no reading behind it here)
  const looped = (k) => (r) => r.loop === k;
  const known = (r) => r.loop != null;

  // the outside pipes never change: only the links inside the valve do. Each runs the way the coolant does
  const E1 = [[824, 372, 34], [824, 286.5, 37], [596, 286.5, 38], [596, 590, 24], [571, 622, 24], [571, 1432, 46], [676, 1432, 46], [676, 470, 41.4], [759, 470, 41], [759, 744, 34], [1030, 744, 44]]; // powertrain pump, inverters, bottle, condenser
  const E2 = [[944, 793, 42], [1273, 793, 42], [1273, 594, 24], [1297, 560, 24], [1297, 457, 46], [1116.5, 457, 46]]; // battery pump, chiller
  const E3 = [[1116.5, 741, 42], [1373, 741, 46], [1373, 1356, 46], [1271, 1356, 46], [1271, 838, 42], [858, 838, 42]]; // battery
  const E4 = [[1030, 437, 40], [1054, 362, 40], [1054, 251, 40], [926, 251, 40], [926, 362, 40], [944, 437, 40]]; // radiator
  const L1 = [858, 414, 34], cup = (x1, x2) => [[x1, 571, 42.9], [x2, 571, 42.9]], arch = (x1, x2) => [[x1, 614, 42.9], [x2, 614, 42.9]];
  const ring = (...p) => { const q = p.flat(), [f] = q, m = [(q.at(-1)[0] + f[0]) / 2, (q.at(-1)[1] + f[1]) / 2]; return path([m, ...q, m]); };
  const plain = (d, p = svg) => el(p, 'path', { d, fill: 'none', stroke: C.grey, 'stroke-width': 32, 'stroke-linejoin': 'round' });

  // the radiator's pipes while the valve leaves it out
  const left = on(el(svg, 'g'), looped('bypass'));
  plain(path([[944, 497], [944, 437, 40], [926, 362, 40], [926, 251, 40], [1054, 251, 40], [1054, 362, 40], [1030, 437, 40], [1030, 497]]), left);
  el(left, 'path', { d: 'M944 528A43 43 0 0 0 1030 528', fill: 'none', stroke: '#eeebdb', 'stroke-width': 32 });
  // how the valve stands is not known: the outside pipes alone, grey, with nothing between them
  const apart = on(el(svg, 'g'), (r) => !known(r));
  for (const p of [[[858, 514], L1, ...E1, [1030, 655]], [[944, 655], ...E2, [1116.5, 514]], [[1116.5, 655], ...E3, [858, 655]], [[1030, 514], ...E4, [944, 514]]]) plain(path(p), apart);

  const BLUE = { base: C.pipe, seg: C.seg, hi: C.pipeHi, hiSeg: C.segHi, x: '#3fd3ee', xSeg: '#8eeaf3' }, PURPLE = { base: '#7d4cc0', seg: '#a783d8', hi: '#a05cf5', hiSeg: '#dcb8ff', x: '#a05cf5', xSeg: '#dcb8ff' };
  const at = [571, 687], atB = [1373, 1000], atR = [1273, 700];
  const layout = { // [pipe, colours, where the first band starts, the speed it moves at]
    bypass: [[ring([...E1, ...arch(1030, 944)], E2, E3, [L1]), BLUE, at, 'coolant']],
    series: [[ring(E1, E4, E2, E3, [L1]), BLUE, at, 'coolant']],
    parallel: [[ring(E1, E4, cup(944, 858), [L1]), BLUE, at, 'powertrain'], [ring(E3, arch(858, 944), E2), PURPLE, atB, 'battery']],
    ambient: [[ring(E1, arch(1030, 1116.5), E3, [L1]), BLUE, at, 'powertrain'], [ring(E2, cup(1116.5, 1030), E4), PURPLE, atR, 'battery']],
  };
  // brighter inside the valve, through the bottle and where two pipes cross
  const clip = (name, rects) => { const c = el(defs, 'clipPath', { id: id(name) }); for (const [a, b, x, y] of rects) el(c, 'rect', { x: a, y: b, width: x - a, height: y - b }); return url(name); };
  const cValve = clip('valve', [[798, 514, 1181, 655]]), cCross = clip('cross', [[842, 728, 874, 760], [928, 728, 960, 760], [1257, 725, 1289, 757], [660, 779, 692, 866]]);
  const pipes = (part) => { for (const k in layout) { const g = on(el(svg, 'g'), looped(k)); for (const l of layout[k]) part(g, ...l); } };
  const water = { pattern: 'coolant', w: 32.5, sw: 27, closed: true };
  pipes((g, d, c, a0, speed) => flow(g, d, { ...water, speed, base: c.base, seg: c.seg, at: a0 }));
  const bottle = el(svg, 'path', { d: 'M614 779H801V853q0 13-13 13H627q-13 0-13-13z' });
  paint((r) => bottle.setAttribute('fill', known(r) ? '#43b9d6' : '#7b7873'));
  pipes((g, d, c, a0, speed) => {
    flow(el(g, 'g', { 'clip-path': cValve }), d, { ...water, speed, base: c.hi, seg: c.hiSeg, at: a0 });
    flow(el(g, 'g', { 'clip-path': cCross }), d, { ...water, speed, base: c.x, seg: c.xSeg, at: a0 });
  });

  fan(svg, 994.5, 244, 53.5, 8, 'fan_rpm', '#fbf4e6', 0.6, 31);
  // pumps: the pipe shows through the wheel
  fan(svg, 595.5, 597, 43, 8.5, 'powertrain_pump_rpm', '#f6f3e6', 0.5, 12); fan(svg, 1273.5, 590.5, 42.5, 8.5, 'battery_pump_rpm', '#f6f3e6', 0.5, 30);
  const out = { fill: 'none', stroke: C.line, 'stroke-width': 3.2 };
  el(svg, 'path', { d: 'M546 597A49.700 49.700 0 1 1 599.5 646.5V670.5H546Z', ...out });
  el(svg, 'path', { d: 'M1324.2 590A49.900 49.900 0 1 1 1271 540.4V517H1324.2Z', ...out });
  el(svg, 'circle', { cx: 571.5, cy: 808, r: 29.5, ...out }); el(svg, 'circle', { cx: 1371.5, cy: 806, r: 29.5, ...out });

  // radiator
  box(svg, 850, 167, 1148, 323, 17); mask(svg, 866, 150, 977, 182); text(svg, 'Radiator', 875, 966, 174, 24.5);
  el(svg, 'path', { d: 'M1155 167.5L1208 127M1061 221.5L1208 201', stroke: C.line, 'stroke-width': 4.6, fill: 'none' });
  dot(svg, 899, 114, has('outside_c')); text(svg, 'Ambient Air:', 921, 1058, 123, 24.5);
  value(svg, (r) => temperature(r.num('outside_c')), 1064, 123, 24.5, 1.02, 600, '#fff');
  dot(svg, 1236, 122, never); text(svg, 'Radiator', 1258, 1350, 130, 24.5);
  dot(svg, 1236, 198, has('fan_rpm')); text(svg, 'Radiator Fan', 1258, 1395, 207, 24.5);
  const turning = (x, y, key) => { text(svg, 'RPM:', x, x + 71, y, 29, 500, SOFT); value(svg, (r) => ({ number: rpm(r.num(key)).number, unit: '' }), x + 85, y, 29, 0.95, 600, '#fff'); };
  turning(1265, 245, 'fan_rpm');

  // supermanifold
  dashed(svg, 'M326 328Q299 330 299 358V859Q299 889 329 889H1630Q1660 889 1660 859V358Q1660 328 1630 328H478');
  text(svg, 'Supermanifold', 336, 474, 333.5, 20, 600, '#e4e1dd');
  const tag = (n1, n2, x1, x2, l1, l2, r1, r2, name, t1, t2) => {
    el(svg, 'rect', { x: r1, y: 366, width: r2 - r1, height: 30, fill: '#6d3470' }); text(svg, 'Refrigerant', t1, t2, 393.5, 25.5, 600, '#d7a3d3');
    box(svg, x1, 353.5, x2, 485, 14); mask(svg, l1, 345, l2, 364); text(svg, name, n1, n2, 361, 24.5);
  };
  tag(649, 695, 623, 801, 639, 705, 629, 797, 'LCC', 638, 779); tag(1187, 1257, 1159, 1335, 1176, 1267.5, 1168, 1331, 'Chiller', 1176, 1315);

  // the octovalve: its name over the lower edge of its box (a dash while how it stands is not known)
  mask(svg, 900, 497, 1098, 536);
  const names = { bypass: [848, 1200], series: [850, 940], parallel: [850, 970], ambient: [850, 1098] };
  for (const k in names) mask(on(el(svg, 'g'), looped(k)), names[k][0] - 10, 653, names[k][1] + 6, 688);
  mask(on(el(svg, 'g'), (r) => !known(r)), 840, 653, 892, 688);
  el(svg, 'path', { d: 'M898 514H814Q798 514 798 530V651Q798 667 814 667H837M1099 514H1166Q1181 514 1181 530V652', fill: 'none', stroke: C.line, 'stroke-width': 4.5 });
  dot(svg, 917, 515, has('octovalve_deg')); text(svg, 'Octovalve', 938, 1092, 528, 32.5);
  for (const k in names) text(on(el(svg, 'g'), looped(k)), LOOPS[k], ...names[k], 682, 32);
  el(on(el(svg, 'g'), (r) => !known(r)), 'text', { x: 850, y: 682, 'font-size': 32, 'font-weight': 600, fill: '#fff' }, DASH);
  const edge = (x) => ({ d: `M${x} 667H1166Q1181 667 1181 652`, fill: 'none', stroke: C.line, 'stroke-width': 4.5 });
  for (const k of ['series', 'parallel', 'ambient']) el(on(el(svg, 'g'), looped(k)), 'path', edge(names[k][1] + 10));
  el(on(el(svg, 'g'), (r) => !known(r)), 'path', edge(896));

  dot(svg, 364, 575, has('powertrain_pump_rpm')); text(svg, 'PT Pump', 386, 487, 583, 24.5); turning(394, 622, 'powertrain_pump_rpm');
  dot(svg, 1343, 564, has('battery_pump_rpm')); text(svg, 'Battery Pump', 1365, 1514, 572, 24.5); turning(1371, 610, 'battery_pump_rpm');
  const inlet = (x, y, name, x2, t, f) => {
    const a = x + 8;
    dot(svg, x - 21, y - 8, has(t)); text(svg, name, x, x2, y, 24.5);
    text(svg, 'Temp:', a, a + 81, y + 37.5, 29, 500, SOFT); value(svg, (r) => temperature(r.num(t)), a + 94, y + 37.5, 29, 1, 600, '#fff', { unit: { 'font-size': 25, 'font-weight': 500, fill: SOFT, dx: 2 } });
    text(svg, 'Flow:', a, a + 71, y + 71, 29, 500, SOFT); value(svg, (r) => flowRate(r.num(f)), a + 85, y + 71, 29, 1, 600, '#fff', { unit: { 'font-size': 22.5, 'font-weight': 500, fill: SOFT, dx: 3 } });
  };
  inlet(359, 781, 'PT Loop Inlet', 506, 'powertrain_inlet_c', 'powertrain_flow_lpm'); inlet(1446, 779, 'Battery Loop Inlet', 1642, 'battery_inlet_c', 'battery_flow_lpm');
  box(svg, 612.5, 771, 803, 867.5, 13); dot(svg, 654.5, 811.5, never); text(svg, 'Coolant', 676, 761, 805, 23.5); text(svg, 'Bottle', 676, 741, 832, 23.5);

  // a temperature with its light; on the right side it ends at the edge, so a long one (three digits) moves the light
  const degrees = (lx, ly, x, y, key, end = false) => {
    const l = dot(svg, lx, ly, has(key));
    value(svg, (r) => temperature(r.num(key)), x, y, 24.5, 1.02, 500, '#e2dfda', { anchor: end ? 'end' : 'start' });
    if (end) paint((r) => l.setAttribute('cx', joined(temperature(r.num(key))).length > 4 ? lx - 14 : lx));
  };
  // powertrain loop
  dashed(svg, 'M314 916Q301 922 301 942V1439Q301 1467 329 1467H695Q723 1467 723 1439V942Q723 914 695 914H484');
  text(svg, 'Powertrain Loop', 325, 480, 922, 19.5, 600, '#dad7d3');
  box(svg, 322, 949.5, 636, 1119, 16); mask(svg, 340, 934, 407, 961); text(svg, 'PCS', 348, 398, 958, 24.5); mask(svg, 531, 934, 618, 961); text(svg, 'DCDC', 540, 609, 957, 24.5);
  mask(svg, 509, 1104, 618, 1131); text(svg, 'Charger', 517, 608, 1126.5, 24.5); dashed(svg, 'M340 1035H620', { 'stroke-width': 3.5 });
  degrees(362, 992.5, 387, 1002.5, 'dcdc_c'); degrees(362, 1077, 387, 1086.5, 'charger_c');
  box(svg, 322, 1155.5, 635, 1242.5, 14); mask(svg, 340, 1142, 568, 1168); text(svg, 'Rear Drive Inverter', 350, 558, 1165, 24.5); degrees(362, 1200, 387, 1209, 'rear_inverter_c');
  box(svg, 322, 1278, 635, 1364, 14); mask(svg, 340, 1264, 576, 1292); text(svg, 'Front Drive Inverter', 350, 566, 1287.5, 24.5); degrees(362, 1323, 387, 1331.5, 'front_inverter_c');
  // battery loop
  mask(svg, 1330, 899, 1461, 922);
  dashed(svg, 'M1326 914Q1314 920 1314 940V1429Q1314 1457 1342 1457H1632Q1660 1457 1660 1429V940Q1660 911 1632 911H1461');
  text(svg, 'Battery Loop', 1337, 1457, 918, 19.5, 600, '#dad7d3');
  box(svg, 1333, 946, 1641, 1113.5, 15); mask(svg, 1349, 930, 1469, 957); text(svg, 'Autopilot', 1359, 1460, 953, 24.5); mask(svg, 1466, 1100, 1624, 1127); text(svg, 'Infotainment', 1475, 1614, 1121.5, 24.5);
  dashed(svg, 'M1352 1030.5H1630', { 'stroke-width': 3.5 }); degrees(1525.5, 987, 1609, 998, 'autopilot_c', true); degrees(1526.5, 1071, 1609, 1080, 'infotainment_c', true);
  box(svg, 1335, 1151, 1641, 1319.5, 15); mask(svg, 1351, 1135, 1489, 1162); text(svg, 'HV Battery', 1360, 1479, 1159.5, 24.5); mask(svg, 1558, 1138, 1624, 1164); text(svg, 'Max', 1568, 1614, 1158.5, 24.5); mask(svg, 1565, 1306, 1624, 1334); text(svg, 'Min', 1575, 1614, 1327, 24.5);
  dashed(svg, 'M1353 1234.5H1630', { 'stroke-width': 3.5 }); degrees(1532, 1192, 1609, 1202, 'battery_max_c', true); degrees(1532, 1277, 1609, 1286, 'battery_min_c', true);
  button(svg, 786, 938, 1206, 1047, [['Coolant Purge Start', 859, 1132, 1003]]); button(svg, 786, 1075, 1206, 1184, [['Start Coolant Fill/Drain', 838, 1155, 1140.5]]);
  button(svg, 786, 1214, 1206, 1323, [['Pump Identification', 861, 1134, 1279]]); button(svg, 786, 1352, 1206, 1463, [['Coolant Valve Test', 867, 1126, 1419]]);
}
