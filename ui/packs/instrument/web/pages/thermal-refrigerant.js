// The refrigerant circuit of the Thermal page, as the car's Service Mode draws it: the manifold with its valves, the
// condenser and chiller plates, the cabin's hoses, the compressor and the three pressure readings.
// drawRefrigerant(kit, { pressureUnit }) fills a drawing of thermal-draw.js; pressureUnit() is 'psi' or 'bar'.
//
// A valve whose reading is missing is grey with no arrows and nothing flows through it; with no word from the compressor
// the pipes are grey too.

import { rail, C } from './thermal-draw.js';
import { VALVES, temperature, pressure, rpm, joined } from './thermal-math.js';
import { DASH } from '../shared/units.js';

export function drawRefrigerant(kit, { pressureUnit }) {
  const { svg: whole, el, id, url, on, text, value, dot, dashed, button, flow, path, paint } = kit;
  const defs = el(whole, 'defs');
  rail(kit);
  const has = (k) => (r) => r.num(k) != null;
  const known = (r) => r.comp != null, unknown = (r) => r.comp == null;
  // everything up to the compressor is in one group: while nothing is known of the compressor it has no colours
  const pipes = el(whole, 'g'), plain = el(defs, 'filter', { id: id('r-plain'), filterUnits: 'userSpaceOnUse', x: 36, y: 26, width: 1680, height: 1450, 'color-interpolation-filters': 'sRGB' });
  el(plain, 'feColorMatrix', { type: 'saturate', values: 0.12 });
  paint((r) => { if (known(r)) pipes.removeAttribute('filter'); else pipes.setAttribute('filter', url('r-plain')); });
  let svg = pipes;
  const body = '#c1c0b4', cream = '#e9ebdd', pale = '#a9cfd6', white = '#f3f7ee';
  const stroke = (d, c, w, o = {}, p = svg) => el(p, 'path', { d, fill: 'none', stroke: c, 'stroke-width': w, 'stroke-linejoin': 'round', ...o });
  const grad = (name, x1, y1, x2, y2, stops) => { const g = el(defs, 'linearGradient', { id: id(name), gradientUnits: 'userSpaceOnUse', x1, y1, x2, y2 }); for (const [o, c] of stops) el(g, 'stop', { offset: o, 'stop-color': c }); return url(name); };
  // hoses that are not in use, behind the manifold where they leave it
  const hoseRed = path([[1066.5, 226], [1091, 402, 20], [1137, 463, 60], [1190, 556, 60], [1217, 600, 60], [1231, 645, 60], [1255, 752, 13], [1107, 783, 12], [1030, 689]]);
  const hoseBlue = path([[1125, 206], [1150, 398, 24], [1200, 450, 60], [1255, 550], [1279, 598, 50], [1288, 650], [1304, 735], [1330, 848]]);
  const liquid = path([[1094, 169], [1113, 300], [1127, 396, 24], [1163, 439, 60], [1190, 484], [1223, 549], [1248, 599, 80], [1262, 655], [1290, 782, 34], [1117, 832, 34], [988, 703], [938, 653]]);
  const flowLiquid = (p, base, seg = white) => flow(p, liquid, { w: 26, sw: 26, base, seg, at: [1163, 439] });
  const any = (...k) => (m) => m.comp === true && k.some((x) => m.open[x] === true), RED = { w: 26, sw: 26, base: C.red, seg: C.redSeg }, LIQ = { w: 26, sw: 26, base: '#6fcdf4', seg: '#dcf6ff' };
  const cab = any('ccl', 'ccr');
  const below = el(defs, 'clipPath', { id: id('r-below') }); el(below, 'rect', { x: 1000, y: 404, width: 400, height: 600 });
  const dark = el(svg, 'g', { 'clip-path': url('r-below') });
  stroke(hoseRed, '#8f3530', 26, {}, dark); stroke(hoseBlue, grad('g-hb', 0, 760, 0, 845, [[0, '#3d7c95'], [1, C.bg]]), 24, {}, dark);
  stroke(liquid, '#3f7f96', 26, {}, dark); flowLiquid(on(el(dark, 'g'), cab), '#3f7f96', '#dfeee9');
  const hoseHot = path([[1135, 673.5], [1141, 741, 13], [1213, 728, 12], [1196, 652, 90], [1184, 610, 60], [1146, 536, 90], [1122, 488, 60], [1076, 425, 30], [1066, 396, 60], [1053, 300], [1037.5, 184]]);
  stroke(hoseHot, '#7d302b', 26, {}, dark);
  // the manifold
  const B = 'M413 476L428 468V454Q428 452 430 452H503Q505 452 505 454V468L535 455V442L575 433V417L623 409.5V391Q623 389 625 389H664Q666 389 666 391V404.5H1157V392H1204V474Q1204 482 1199 484V530Q1199 548 1192 560L1181 579L1178 606L1192 645L1214 690V683Q1232 678 1250 678Q1276 686 1291 713Q1311 713 1312.5 735V778L1333 842Q1338 862 1329 884L1318 903L1291 925L1270 932L1135 954.5H900V1012H440V1021L413 1013Z';
  el(svg, 'path', { d: B, fill: body });
  el(svg, 'path', { d: 'M573 1033H668C652 1048 644 1077 613 1077C589 1077 573 1060 573 1033ZM694 1033H768C757 1044 747 1053 729 1053C711 1053 699 1044 694 1033ZM819 1033H882C873 1042 864 1046 850 1046C836 1046 826 1041 819 1033Z', fill: body });
  const cb = el(defs, 'clipPath', { id: id('r-body') }); el(cb, 'path', { d: B });
  const over = { 'clip-path': url('r-body') };
  // heat exchanger plates
  el(svg, 'rect', { x: 707, y: 409, width: 492, height: 181, rx: 11, fill: '#8d9286', opacity: 0.42, ...over });
  el(svg, 'rect', { x: 540, y: 777.5, width: 350, height: 155.5, rx: 13, fill: '#8d9286', opacity: 0.42 });
  // the same hoses over the manifold: lighter
  stroke(hoseBlue, grad('g-hl', 0, 750, 0, 845, [[0, '#aacfd0'], [1, body]]), 24, {}, el(svg, 'g', over));
  // liquid lines that stand still: condenser outlet, to the two valves
  stroke(path([[912, 590], [912, 608, 30], [926, 662, 60], [941, 745], [948, 772]]), '#9fcdd5', 26);
  stroke(path([[955, 772], [1062, 838, 60], [1120, 866, 60], [1225, 866]]), pale, 26);
  { const g = el(svg, 'g', over); stroke(liquid, pale, 26, {}, g); flowLiquid(on(el(g, 'g'), cab), pale); }
  stroke(hoseRed, '#dc8f85', 26, { opacity: 0.92 }, el(svg, 'g', over)); stroke(hoseHot, '#dc8f85', 26, { opacity: 0.92 }, el(svg, 'g', over));
  // liquid cooled condenser: hot gas in, cooled to liquid
  const lcc = grad('g-lcc', 760, 0, 1080, 0, [[0, '#dd8a80'], [0.3, '#d99a92'], [0.62, '#abc4c0'], [0.96, '#9bccd3']]);
  stroke(path([[753, 640], [766, 610, 12], [832, 611, 24], [858, 640]]), '#dd8a80', 26);
  el(svg, 'path', { d: 'M1080 436Q1091.5 442 1091.5 461V536Q1091.5 575 1050 575H946Q925 577 925 600H898.5Q897 549 944 549H1042Q1065 549 1065 528V500Z', fill: '#9bccd3' });
  el(svg, 'path', { d: 'M741 466Q741 435.5 771 435.5H1066Q1091.5 435.5 1091.5 461V520H1065Q1065 501 1043 501H784Q766.5 501 766.5 519V560L775 598L764 634H742L750 601L741 561Z', fill: lcc });
  const lccIn = [path([[737, 695], [753, 640], [764, 598], [754, 560], [754, 500]]), path([[861, 667], [850, 628], [832, 611, 18], [764, 610]])], lccOut = path([[1078, 505], [1078, 562, 27], [912, 562, 34], [912, 608, 30], [926, 662, 60], [946, 770, 24], [1062, 838, 60], [1120, 866, 60], [1264, 866]]);
  on(el(svg, 'path', { d: 'M743.5 631L768 637L764.5 649L740.5 643Z', fill: '#f4efdf' }), (m) => !any('lcc', 'sol')(m));
  { const g = on(el(svg, 'g'), any('lcc', 'sol')); for (const [k, d] of [['lcc', lccIn[0]], ['sol', lccIn[1]]]) flow(on(el(g, 'g'), any(k)), d, { ...RED, at: [754, 545] }); flow(g, lccOut, { ...LIQ, at: [1000, 562] }); }
  flow(on(el(svg, 'g'), (m) => any('evap')(m) && !any('lcc', 'sol')(m)), path([[937, 715], [946, 770, 24], [1062, 838, 60], [1120, 866, 60], [1264, 866]]), { ...LIQ, base: pale, seg: white, at: [1000, 800] }); // cabin liquid on its way to the evaporator
  const toEvap = path([[1264, 862], [1322, 858, 22], [1304, 735], [1288, 650], [1279, 598, 50], [1255, 550], [1200, 450, 60], [1150, 398, 24], [1125, 206]]);
  text(svg, 'Liquid Cooled Condenser', 758, 1070, 469.5, 25.5, 600, '#f3f3ec', { opacity: 0.82 }); text(svg, 'Rejects heat from refrigerant', 759, 1070, 497, 21.5, 500, '#f3f3ec', { opacity: 0.38 }); text(svg, 'to coolant.', 859, 970, 524, 21.5, 500, '#f3f3ec', { opacity: 0.38 });
  // chiller: takes heat out of the coolant
  const ch = grad('g-ch', 0, 803, 0, 908, [[0, '#9fcbd8'], [0.35, '#a9bbe2'], [0.7, '#b393e6'], [1, '#b08ae4']]);
  el(svg, 'path', { d: 'M599 803H882Q912 806 912 842V842H886Q886 829 869 829H740V882H811V908H599Q567 908 567 876V835Q567 803 599 803Z', fill: ch });
  const fm = el(defs, 'mask', { id: id('r-fade'), maskUnits: 'userSpaceOnUse', x: 739, y: 820, width: 70, height: 70 }); el(fm, 'rect', { x: 739, y: 820, width: 70, height: 70, fill: grad('g-fade', 742, 0, 800, 0, [[0, '#fff'], [1, '#000']]) });
  el(svg, 'rect', { x: 739, y: 828.5, width: 62, height: 54, fill: ch, mask: url('r-fade') });
  const feed = path([[1009, 820], [962, 941, 22], [899, 898, 24], [899, 842]]), feedAt = [927, 917]; // from the liquid line above, through its valve
  for (const [t, c] of [[(m) => !any('lcc', 'sol')(m), pale], [any('lcc', 'sol'), LIQ.base]]) stroke('M1014 808L1008 823', c, 26, {}, on(el(svg, 'g'), t));
  stroke(feed, pale, 26);
  el(svg, 'path', { d: 'M882 803Q912 806 912 842H886Q886 829 869 829V803Z', fill: '#9fcbd8' }); // (the outlet stays blue)
  flow(on(el(svg, 'g'), (m) => any('chill')(m) && !any('lcc', 'sol')(m)), feed, { w: 26, sw: 26, base: pale, seg: '#f2f6ea', at: feedAt }); flow(on(el(svg, 'g'), (m) => any('chill')(m) && any('lcc', 'sol')(m)), feed, { ...LIQ, at: feedAt });
  text(svg, 'Chiller', 691, 771, 816, 24.5); text(svg, 'Rejects heat from coolant to', 578, 883, 844, 21.5, 500, '#fff', { opacity: 0.8 }); text(svg, 'refrigerant', 673, 790, 870.5, 21.5, 500, '#fff', { opacity: 0.8 });
  // suction channel
  const lane = [[499.5, 560, 60], [499.5, 979, 44], [1394, 979, 34], [1319, 612, 90], [1319, 356.5, 20], [1667, 356.5, 20], [1667, 438]];
  const channel = path([[621, 496.5], [520, 543, 60], ...lane.map(([x, y, r]) => [x, y, r === 20 ? 12 : r])]);
  const butt = el(defs, 'clipPath', { id: id('r-chan') }); el(butt, 'path', { d: 'M460 300H1720V438H1600V1060H460Z' }); const chan = el(svg, 'g', { 'clip-path': url('r-chan') });
  stroke(channel, '#a6a79b', 52, { 'stroke-linecap': 'round' }, chan); stroke(channel, cream, 50, { 'stroke-linecap': 'round' }, chan);
  el(svg, 'path', { d: 'M1343.500 381H1357Q1343.500 381 1343.500 394.500ZM1642.500 381H1629Q1642.500 381 1642.500 394.500Z', fill: cream, stroke: cream, 'stroke-width': 1 });
  stroke(path([[622, 497], [520, 543, 60], ...lane.slice(0, 2), [910, 979]]), '#d8bdf3', 27);
  stroke(path([[592, 748], [568, 776, 20], [500, 836, 30], [500, 877]]), '#e3827c', 27, { opacity: 0.62 });
  const PUR = { w: 27, sw: 26, base: C.pur, seg: C.purSeg };
  flow(on(el(svg, 'g'), any('evap')), path([[622, 497], [520, 543, 60], ...lane.slice(0, 2), [925, 979]]), { ...PUR, at: [499.5, 800] });
  flow(on(el(svg, 'g'), (m) => any('recirc')(m) && !any('evap')(m)), path([[499.5, 862], [499.5, 979, 44], [925, 979]]), { ...PUR, at: [499.5, 880] });
  flow(on(el(svg, 'g'), any('recirc')), path([[604, 709], [592, 748], [568, 776, 20], [500, 836, 30], [500, 877]]), { ...RED, at: [568, 776] });
  el(svg, 'path', { d: 'M621 493l7-3M634 486l8-4', stroke: '#7d756e', 'stroke-width': 4 });
  { const d = path([[811, 895], [853, 895, 24], [856, 944, 26], [912, 979, 20], ...lane.slice(2)]), still = (m) => known(m) && !any('chill', 'evap', 'recirc')(m);
    stroke(d, '#c9aaf0', 27); stroke(d, C.pur, 27, {}, on(el(svg, 'g'), still));
    const past = el(defs, 'clipPath', { id: id('r-past') }); el(past, 'path', { d: 'M912 300H1720V1060H912Z' });
    flow(on(el(svg, 'g'), any('chill')), d, { ...PUR, at: [1341.5, 722] }); flow(on(el(svg, 'g', { 'clip-path': url('r-past') }), (m) => any('evap', 'recirc')(m) && !any('chill')(m)), d, { ...PUR, at: [1341.5, 722] }); }
  // cabin hoses
  const cap = { 'stroke-linecap': 'round' };
  el(svg, 'path', { d: 'M1127 177A24 24 0 0 1 1174.500 171L1204.500 392H1157V404.500H1158.500Z', fill: cream });
  el(svg, 'path', { d: 'M1071.500 171.500A18.500 18.500 0 0 1 1108.300 167L1141 404.500H1103.500Z', fill: cream });
  stroke('M1078 213L1105 404', '#f0a08c', 10, { opacity: 0.4 }); stroke('M1133.500 194L1158 392', '#a9dcd8', 9, { opacity: 0.5 });
  stroke('M1037.500 197L1067 402', cream, 34, { 'stroke-linecap': 'butt' }); el(svg, 'circle', { cx: 1037, cy: 196, r: 17, fill: cream });
  stroke('M1152 168L1176.500 343', '#d9b3f2', 26);
  stroke('M1066.500 224L1091 404', '#cf7a72', 21); el(svg, 'path', { d: 'M1055.500 228Q1055 214 1065 213Q1075 213 1077.500 225Z', fill: '#cf7a72' });
  stroke('M1124.500 206L1149.500 404', '#7fb0b5', 20); el(svg, 'path', { d: 'M1114 208Q1113 195 1124 194.500Q1134 194 1135 205Z', fill: '#7fb0b5' });
  stroke('M1037.5 184L1067 402', '#cf7a72', 26);
  const hc = el(defs, 'clipPath', { id: id('r-hose') }); el(hc, 'rect', { x: 1060, y: 160, width: 90, height: 244.5 });
  { const g = el(svg, 'g', { 'clip-path': url('r-hose') }); stroke(liquid, '#b9dcd9', 26, {}, g); flowLiquid(on(el(g, 'g'), cab), '#b9dcd9', '#f6faf0'); }
  flow(on(el(svg, 'g'), any('evap')), toEvap, { ...LIQ, w: 24, sw: 24, at: [1255, 550] });
  // faint outlines of the parts behind the plate
  const ghost = { fill: 'none', stroke: '#8f8f84', 'stroke-width': 1.6, opacity: 0.6 };
  const pill = (x, y, w, h, a, o = {}) => el(svg, 'rect', { x: -w / 2, y: -h / 2, width: w, height: h, rx: h / 2, transform: `translate(${x} ${y}) rotate(${a})`, ...ghost, ...o });
  pill(577, 651, 62, 28, -24); pill(758, 744, 50, 24, 8); pill(856, 731, 46, 22, -10); pill(1124, 731, 54, 25, 4); pill(991, 943, 54, 22, 2); pill(1295, 908, 54, 24, -36, { fill: '#dcd6c8', 'fill-opacity': 0.55 });
  el(svg, 'circle', { cx: 1052, cy: 770, r: 49, fill: '#fff', 'fill-opacity': 0.05, stroke: '#eef0e6', 'stroke-width': 1.6, opacity: 0.55 }); el(svg, 'circle', { cx: 1240, cy: 730, r: 51, fill: '#fff', 'fill-opacity': 0.12, stroke: '#eef0e6', 'stroke-width': 1.6, opacity: 0.6 });
  // discharge: compressor, round the manifold, through the open valves, up to the cabin condensers
  const trunk = [[1441, 446], [1441, 396, 21], [1363, 396, 21], [1363, 640, 90], [1443, 1017, 20], [449, 1017, 16], [449, 519, 4], [621, 431, 3], [687, 496, 8], [673, 588, 60], [668.5, 630, 60], [668.5, 720, 6], [713, 771, 8], [892, 741, 12], [957, 606, 10], [1003, 594, 60], [1136, 606, 13]];
  const hot = path([...trunk, [1141, 741, 13], [1213, 728, 12], [1196, 652, 90], [1184, 610, 60], [1146, 536, 90], [1122, 488, 60], [1076, 425, 30], [1066, 396, 60], [1053, 300], [1037.5, 184]]), hotEnd = path([...trunk, [1138, 673.5]]);
  const toRight = path([[1005, 660], [1030, 689], [1107, 783, 12], [1255, 752, 13], [1231, 645, 60], [1217, 600, 60], [1190, 556, 60], [1137, 463, 60], [1091, 402, 20], [1066.5, 226]]);
  flow(on(el(svg, 'g'), any('ccr')), toRight, { ...RED, at: [1180, 766] });
  // (from the main pipe to each valve)
  const stubOf = { recirc: path([[668, 621], [604, 695]]), lcc: path([[722, 762], [739, 690]]), sol: path([[886, 728], [866, 675]]), ccr: path([[958, 618], [1004, 655]]) }, stubs = Object.values(stubOf).join(' ');
  stroke(hotEnd, '#5a1a14', 29.5, { opacity: 0.4 }); stroke(stubs, C.red, 26, {}, on(el(svg, 'g'), known)); stroke(stubs, C.unknown, 26, {}, on(el(svg, 'g'), unknown));
  { const g = on(el(svg, 'g'), any('ccl')), h = on(el(svg, 'g'), (m) => known(m) && !any('ccl')(m)); stroke(hotEnd, C.unknown, 28, {}, on(el(svg, 'g'), unknown)); stroke(hot, '#5a1a14', 29.5, { opacity: 0.4 }, g); flow(g, hot, { ...RED, w: 28, at: [1363, 568] }); flow(h, hotEnd, { ...RED, w: 28, at: [1363, 568] }); }
  const xr = el(defs, 'clipPath', { id: id('r-cross') }); el(xr, 'path', { d: 'M879 735L944 600L969 612L905 747Z' }); // (the pale line shows through where they cross)
  stroke(path([[912, 605], [926, 662, 60], [941, 745]]), pale, 26, { opacity: 0.38, 'clip-path': url('r-cross') }); { const g = on(el(svg, 'g', { 'clip-path': url('r-cross') }), any('lcc', 'sol')); flow(g, lccOut, { ...LIQ, at: [1000, 562] }); }
  // compressor
  svg = whole;
  el(svg, 'path', { d: 'M1411 440H1577L1600 461L1623 440H1710.500V713H1628L1602 697L1577 713H1411Q1401 713 1401 703V450Q1401 440 1411 440Z', fill: '#9d9992', stroke: '#cbc8be', 'stroke-width': 1.4, 'stroke-linejoin': 'round' });
  el(svg, 'path', { d: 'M1428 425H1455V446H1428Z', fill: '#f3d9c9', opacity: 0.55 });
  dot(svg, 1431, 531, has('compressor_rpm')); text(svg, 'Compressor', 1455, 1646, 543.5, 32.5);
  for (const [word, x2, test] of [['RUNNING', 1580, (r) => r.comp === true], ['OFF', 1507, (r) => r.comp === false]]) text(on(el(svg, 'g'), test), word, 1457, x2, 578, 26.5, 500, '#eeece6');
  el(on(el(svg, 'g'), unknown), 'text', { x: 1457, y: 578, 'font-size': 26.5, 'font-weight': 500, fill: '#eeece6' }, DASH);
  text(svg, 'RPM:', 1432, 1516, 630, 32.5, 500, '#f1efe9'); value(svg, (r) => ({ number: rpm(r.num('compressor_rpm')).number, unit: '' }), 1527, 630, 32.5, 1.02, 600, '#fff');
  // valves: green = its reading is there, grey = none; the pipe shows through; two arrows tip to tip = closed
  // [x, y, radius, the reading it stands for]: the valves, and the three places where the pressures are measured
  const ring = [[588, 588.5, 37, 'suction_kpa'], [669, 625, 36, 'discharge_kpa'], [604, 709, 56, VALVES.recirc], [737, 695, 52.5, VALVES.lcc], [861.5, 667, 53, VALVES.sol], [1005, 660, 52.5, VALVES.ccr], [1135, 673.5, 52.5, VALVES.ccl], [941.5, 775, 37, 'liquid_kpa'], [991, 881.5, 52, VALVES.chill], [1264, 860, 52.5, VALVES.evap]];
  const vc = el(defs, 'clipPath', { id: id('r-valves') });
  for (const [x, y, r, k] of ring) { const c = el(svg, 'circle', { cx: x, cy: y, r }); paint((s) => c.setAttribute('fill', s.num(k) != null ? '#3bf000' : C.unknown)); el(vc, 'circle', { cx: x, cy: y, r }); }
  const thru = el(svg, 'g', { 'clip-path': url('r-valves'), opacity: 0.36 });
  const keep = el(defs, 'clipPath', { id: id('r-thru') }); el(keep, 'path', { d: 'M640 585H700V662H640ZM1118 615H1156V730H1118Z' }); // (only the two open valves carry the main flow)
  for (const k in stubOf) stroke(stubOf[k], C.red, 26, {}, on(el(thru, 'g'), (m) => known(m) && m.open[k] != null)); const SEE = { ...RED, sw: 24, seg: '#fff2a0' };
  { const k = { 'clip-path': url('r-thru') }; flow(on(el(thru, 'g', k), any('ccl')), hot, { ...SEE, at: [1363, 568] }); flow(on(el(thru, 'g', k), (m) => known(m) && !any('ccl')(m)), hotEnd, { ...SEE, at: [1363, 568] }); }
  flow(on(el(thru, 'g'), any('ccr')), toRight, { ...SEE, at: [1180, 766] });
  for (const [n, d] of [['lcc', lccIn[0]], ['sol', lccIn[1]]]) flow(on(el(thru, 'g'), any(n)), d, { ...SEE, at: [754, 545] });
  flow(on(el(thru, 'g'), any('recirc')), path([[604, 709], [592, 748], [568, 776, 20]]), { ...SEE, at: [568, 776] });
  flow(on(el(svg, 'g', { 'clip-path': url('r-valves'), opacity: 0.3 }), any('lcc', 'sol', 'evap')), lccOut, { ...LIQ, at: [1000, 562] }); flow(on(el(svg, 'g', { 'clip-path': url('r-valves'), opacity: 0.3 }), any('evap')), toEvap, { ...LIQ, at: [1255, 550] });
  flow(on(el(svg, 'g', { 'clip-path': url('r-valves'), opacity: 0.3 }), any('chill')), feed, { w: 26, sw: 26, base: pale, seg: '#f2f6ea', at: feedAt });
  const arrow = (x1, y1, x2, y2) => { const a = Math.atan2(y2 - y1, x2 - x1), L = Math.hypot(x2 - x1, y2 - y1); return el(svg, 'path', { d: `M0 -3H${L - 18}V-10.5L${L} 0L${L - 18} 10.5V3H0Z`, transform: `translate(${x1} ${y1}) rotate(${(a * 180) / Math.PI})`, fill: '#5b5350' }); };
  // [valve, the rim end of each arrow, where the tips meet]: they touch when closed and stand apart when open
  for (const [k, x1, y1, x2, y2, cx, cy] of [['recirc', 560, 665, 649, 722, 604, 693.5], ['lcc', 685, 673, 789, 694, 737, 684], ['sol', 812, 679, 906, 634, 860, 656.5], ['ccr', 967, 685, 1045, 617, 1007, 650.5], ['ccl', 1084, 667.5, 1187, 657, 1136, 662], ['chill', 941, 853, 1043, 874, 992, 863], ['evap', 1258.5, 792, 1268, 895, 1263.3, 844.5]]) {
    for (const open of [false, true]) { const g = on(el(svg, 'g'), (m) => m.open[k] === open); for (const [x, y] of [[x1, y1], [x2, y2]]) { const L = Math.hypot(cx - x, cy - y), q = (L - (open ? 15 : 1)) / L; g.append(arrow(x, y, x + (cx - x) * q, y + (cy - y) * q)); } }
  }
  // the labels' lines
  const tan = '#d6c6ba', dk = '#837a72', D = { 'stroke-width': 2.9, 'stroke-dasharray': '7 3.8' };
  dashed(svg, 'M754 141L755 326Q757 357 789 357H1040', { ...D, stroke: tan }); dashed(svg, 'M1205 358H1290', { ...D, stroke: tan }); dashed(svg, 'M1046 357.500H1200M1296 358H1312M1410 358H1438Q1470 357 1473 331', { ...D, stroke: dk, opacity: 0.75 }); dashed(svg, 'M1318 358H1410', { ...D, stroke: '#c9aef0', opacity: 0.5 }); dashed(svg, 'M1478 141L1476 330', { ...D, stroke: tan });
  dashed(svg, 'M667 399Q670 390 684 390H1042', { 'stroke-width': 3.3, 'stroke-dasharray': '9 6', stroke: tan }); dashed(svg, 'M1052 390.500H1150Q1178 390 1180 345', { 'stroke-width': 3.3, 'stroke-dasharray': '8 7', stroke: dk, opacity: 0.85 }); dashed(svg, 'M661 404V530Q659 552 616 566', { 'stroke-width': 3.1, 'stroke-dasharray': '8 6', stroke: '#8d857c' });
  dashed(svg, 'M875 168V150H1066', { ...D, stroke: tan }); el(svg, 'path', { d: 'M875 168.500L883 183.500H867ZM1237.500 229.500L1253 222V237Z', fill: tan });
  dashed(svg, 'M971 240H986Q994 240 996 222L999 172Q1000 165 1008 165H1062M1064 171L1070 214', { ...D, stroke: tan }); el(svg, 'path', { d: 'M970 231L960 240L969 249M1329.500 170L1339 180L1348.500 170', fill: 'none', stroke: tan, 'stroke-width': 3.6 });
  dashed(svg, 'M1127 152H1339V172M1121 155Q1114 163 1119 186', { ...D, stroke: tan }); dashed(svg, 'M1182 176H1214Q1218 176 1218 180V225Q1218 229.500 1222 229.500H1237', { ...D, stroke: tan }); dashed(svg, 'M1092 153L1095 191M1035 172L1042 214M1180 176H1160Q1154 176 1154.500 182L1159 213', { ...D, stroke: dk, opacity: 0.8 });
  // the outline round the hoses
  el(svg, 'path', { d: 'M1027 233Q1016 214 1016 196Q1017 174 1037 174C1052 182 1062 170 1068 158C1076 141 1094 141 1106 149C1117 154 1128 152 1138 145C1150 138 1166 143 1171 158C1177 176 1180 196 1177 202C1172 211 1152 210 1143 233M1088 249Q1090 232 1110 235', fill: 'none', stroke: '#f4f1ea', 'stroke-width': 3.4, 'stroke-linecap': 'round' });
  // words and readings
  text(svg, 'HVAC Case (Vehicle Interior)', 942, 1255, 78, 23, 600, '#eeebe7');
  text(svg, 'Cabin Condensers', 769, 970, 205, 24); text(svg, '(Left and Right) Reject', 766, 974, 229, 19.5, 600, '#efece8'); text(svg, 'heat from refrigerant', 772, 969, 253, 19.5, 600, '#efece8'); text(svg, 'to warm cabin air.', 788, 951, 276, 19.5, 600, '#efece8');
  const off = '#a09b98', off2 = '#848079';
  text(svg, 'Cabin Evaporator', 1267, 1454, 205, 24, 600, off); text(svg, 'Rejects heat from', 1279, 1443, 229.5, 19.5, 600, off2); text(svg, 'cabin air to refrigerant', 1257, 1465, 253, 19.5, 600, off2); text(svg, 'to cool cabin.', 1297, 1422, 276, 19.5, 600, off2);
  // a pressure with its temperature under it: digits and unit in one text, the digits smaller where they must fit
  const read = (x, name, x2, color, p, t, bx, by, tx, ty, tight = false) => {
    dot(svg, x, by - 101, has(p)); text(svg, name, x + 21, x2, by - 88.5, 24.5);
    const now = (r) => pressure(r.num(p), pressureUnit());
    for (const u of ['bar', 'psi']) {
      const size = u === 'bar' ? 97 : (s) => (s.length < 3 ? 81 : tight ? 72 : 78);
      value(on(el(svg, 'g'), () => pressureUnit() === u), now, bx, by, size, 1.01, 600, color, { unit: u === 'bar' ? { 'font-size': 36, dx: 9, dy: -12.5 } : { 'font-size': 33, dx: 7, dy: -10 } });
    }
    value(svg, (r) => ({ number: joined(temperature(r.num(t))), unit: '' }), tx, ty, 49, 1.06, 600, color);
  };
  read(324, 'Suction', 441, '#9530f8', 'suction_kpa', 'suction_c', 322, 277, 331, 329, true); read(540, 'Discharge', 689, '#f8241c', 'discharge_kpa', 'discharge_c', 534, 277.5, 551, 331.5); read(1530, 'Liquid', 1629, '#52d4f6', 'liquid_kpa', 'liquid_c', 1500, 889, 1515, 941);
  button(svg, 248, 1164, 717, 1274, [['Start Refrigerant', 364, 600, 1215], ['Fill/Drain', 418, 546, 1250]]); button(svg, 746, 1163, 1182, 1272, [['Commission Heat Pump', 798, 1132, 1228]]); button(svg, 1212, 1163, 1676, 1272, [['Reset Compressor P-', 1295, 1592, 1210], ['Metric', 1398, 1490, 1246]]);
}
