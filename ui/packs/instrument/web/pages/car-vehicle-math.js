// The figures behind the Overview's Vehicle view (pages/car-vehicle.js), with no page code in them: which part of the
// car each reading belongs to, how hot or cold each part is (its band), what the view says of each part and what its
// list says, and how the pack's bricks lie on the drawing. Plain functions on the car's Now (`GET cars/{car}/now`:
// values `{ value, at_ms }`, temperatures in °C, pressures in kPa, powers in kW, voltages in V); nothing is converted
// to the person's units here, and nothing is invented: a part the car never sent a reading of is not in the answer.
// (The tyre temperatures are the least certain: where 0x219 carries them on current firmware is not yet confirmed.)

import { BATTERY_RANGE, batteryHigh, batteryRange } from './battery-temp.js';
import { brickTones, packLayout, DEFAULT_ORIENT } from './battery-pack-math.js';

/** A value is old when it is more than this older than the car's newest value (ms): `aged()` of the Overview's rule. */
export const OLD_MS = 10 * 60000;

/**
 * Where each part's colour bands change (°C): cold below the first edge, normal below the second, warm below the
 * third, hot from the third up. The battery's follow its own range (`batteryBand`); the outside temperature has none.
 */
export const EDGES = Object.freeze({
  drive: [20, 90, 130],   // the stator, the magnet and the inverter of a drive unit
  coolant: [10, 45, 60],  // the coolant at the powertrain's inlet
  cabin: [16, 26, 32],
  tyre: [10, 40, 60],
  port: [0, 60, 80],      // the hottest pin of the charge port
});

/** The battery is cold below this (°C): the bottom of its everyday range. */
export const BATTERY_COLD_C = BATTERY_RANGE.normal.band[0];

export const BAND_WORDS = Object.freeze({ cold: 'Cold', normal: 'Normal', warm: 'Warm', hot: 'Hot' });

const val = (p) => (p != null && typeof p === 'object' && 'value' in p ? p.value : p ?? null);
const num = (p) => { const v = val(p); return typeof v === 'number' && Number.isFinite(v) ? v : null; };
const atOf = (p) => (p != null && typeof p === 'object' && typeof p.at_ms === 'number' ? p.at_ms : null);

/** Whether a value recorded at `t` is old against the car's newest value `newest` (both ms). */
export const isOld = (t, newest) => t != null && newest != null && newest - t > OLD_MS;

/** The band of `v` (°C) by three edges: 'cold' below the first, 'normal' below the second, 'warm' below the third, else 'hot'. */
export function bandIn(v, edges) {
  if (typeof v !== 'number' || !Number.isFinite(v)) return null;
  return v < edges[0] ? 'cold' : v < edges[1] ? 'normal' : v < edges[2] ? 'warm' : 'hot';
}

/**
 * The battery's band by the range it has now (`batteryRange`): cold below its everyday range's bottom (15 °C), normal
 * below the top of the range now (35 °C, or 60 °C while the pack is warmed for Supercharging), warm up to where it is
 * high (40 °C, or 60 °C), hot above that (the same test as the Temperatures card's `batteryHigh`).
 */
export function batteryBand(v, br) {
  if (typeof v !== 'number' || !Number.isFinite(v)) return null;
  const range = br || batteryRange({ batteryC: v });
  if (v < BATTERY_COLD_C) return 'cold';
  if (v < range.band[1]) return 'normal';
  return batteryHigh(v, range) ? 'hot' : 'warm';
}

/**
 * A climate set point as the car shows it: 15 °C is "LO" and 28 °C is "HI" (the ends of what the car sends), a text
 * (the API's older "LO" and "HI") as it is, a number between them is itself. `{ text }` or `{ value }`; null for none.
 */
export function setpointOf(pair) {
  const v = val(pair);
  if (typeof v === 'string') return v ? { text: v } : null;
  if (typeof v !== 'number' || !Number.isFinite(v)) return null;
  return v <= 15 ? { text: 'LO' } : v >= 28 ? { text: 'HI' } : { value: v };
}

/**
 * Which of a line's items carry the unit: the last one of every run of items of one kind (so "stator 58 · magnet 51 ·
 * inverter 44 °C"), and any item with a note after it ("coolest 29.5 °C (sensor 3)"). Items are
 * `{ label?, values: [number | text], kind?, digits?, note?, text? }`; an item of text only (`text`, or `values` that
 * are all text) has no kind and breaks a run. Returns the items with `kind` and `unit` settled.
 */
export function withUnits(items) {
  const out = items.map((it) => {
    const numeric = it.kind && !it.text && (it.values || []).some((x) => typeof x === 'number');
    return { ...it, kind: numeric ? it.kind : null, unit: false };
  });
  out.forEach((it, i) => {
    if (!it.kind) return;
    const next = out[i + 1];
    it.unit = !!it.note || !next || next.kind !== it.kind;
  });
  return out;
}

const range = (xs) => xs.filter((x) => x != null);
const hottest = (pairs) => pairs.filter(([v]) => v != null).reduce((m, p) => (m == null || p[0] > m[0] ? p : m), null);

const WHEELS = [['fl', 'Front left'], ['fr', 'Front right'], ['rl', 'Rear left'], ['rr', 'Rear right']];
const T = (label, v, digits) => (v == null ? null : { label, values: [v], kind: 'temperature', digits });

/** Whether tyre `i` (pressure `kpa`) is low as `shared/tyres.js` judges it, and by how many kPa under the pressure it is judged against. */
const tyreLow = (tyre, i, kpa) => {
  const low = tyre?.low?.[i] === true;
  return { low, under: low && kpa != null && typeof tyre?.against?.[i] === 'number' ? tyre.against[i] - kpa : null };
};

/**
 * The parts the Vehicle view puts beside the drawing, each left out when the car never sent its main reading:
 * `{ left, right, all }`, each part `{ key, label, side, main, kind, digits, pair, at, old, band, detail, ... }`:
 *   - `main`: the number shown big (in `kind`: 'temperature' °C or 'pressure' kPa), `pair` its `{ value, at_ms }`,
 *     `at` its time and `old` whether it is more than 10 minutes older than `newest`;
 *   - `band`: 'cold' | 'normal' | 'warm' | 'hot' | null (a tyre with only its pressure has none);
 *   - `detail`: the items of the line under it (see `withUnits`);
 *   - a tyre also has `low` and `under` (kPa below the pressure it is judged against); the battery `high`.
 * Left of the car: the front left tyre, the front motor, the battery, the charge port and the rear left tyre; right
 * of it: the front right tyre, the cabin, the coolant, the rear motor and the rear right tyre.
 * `opts`: `br` the battery's range now (`batteryRange`), `live(pair)` a drive unit's power while driving (else null),
 * `newest` the car's newest value's time, `tyre` the tyres as `shared/tyres.js` judges them (`low`, `against`).
 * The tyres are parts only while the sensor slots are mapped to the wheels (`tyres_slots_mapped`): until then no
 * reading of one is put on a corner of the drawing.
 */
export function pins(n, { br = null, live = () => null, newest = null, tyre = null } = {}) {
  const now = n || {};
  const mapped = now.tyres_slots_mapped === true;
  const parts = {};
  const put = (key, side, p) => { if (p && p.main != null) parts[key] = { key, side, ...p, at: atOf(p.pair), old: isOld(atOf(p.pair), newest) }; };

  WHEELS.forEach(([key, word], i) => {
    if (!mapped) return;
    const c = num(now.tyres_c?.[i]), kpa = num(now.tyres_kpa?.[i]);
    const { low, under } = tyreLow(tyre, i, kpa);
    if (c != null) {
      put(key, i % 2 ? 'right' : 'left', { label: `${word} tyre`, main: c, kind: 'temperature', digits: 0, pair: now.tyres_c[i], band: bandIn(c, EDGES.tyre),
        detail: kpa == null ? [] : [{ values: [kpa], kind: 'pressure' }], low, under });
    } else if (kpa != null) {
      put(key, i % 2 ? 'right' : 'left', { label: `${word} tyre`, main: kpa, kind: 'pressure', pair: now.tyres_kpa[i], band: null, detail: [], low, under });
    }
  });

  const motor = (key, side, label, stator, magnet, inverter, kw) => {
    const c = num(stator);
    if (c == null) return;
    const m = num(magnet), inv = num(inverter), power = num(live(kw));
    const top = Math.max(...range([c, m, inv]));
    put(key, side, { label, main: c, kind: 'temperature', digits: 0, pair: stator, band: bandIn(top, EDGES.drive), hottest: top,
      detail: [T('stator', c, 0), T('magnet', m, 0), T('inverter', inv, 0), power == null ? null : { values: [power], kind: 'power' }].filter(Boolean) });
  };
  motor('fm', 'left', 'Front motor', now.front_motor_c, now.front_magnet_c, now.front_inverter_c, now.front_motor_kw);
  motor('rm', 'right', 'Rear motor', now.rear_motor_c, now.rear_magnet_c, now.rear_inverter_c, now.rear_motor_kw);

  const bc = num(now.battery_c);
  if (bc != null) {
    const sensor = (t) => (t?.sensor != null ? `(sensor ${t.sensor})` : null);
    const cool = now.bricks?.coolest_c, warm = now.bricks?.warmest_c;
    const range1 = br || batteryRange({ batteryC: bc });
    put('bat', 'left', { label: 'Battery', main: bc, kind: 'temperature', digits: 1, pair: now.battery_c, band: batteryBand(bc, range1), high: batteryHigh(bc, range1),
      detail: [cool && typeof cool.value === 'number' ? { ...T('coolest', cool.value, 1), note: sensor(cool) } : null,
        warm && typeof warm.value === 'number' ? { ...T('warmest', warm.value, 1), note: sensor(warm) } : null].filter(Boolean) });
  }

  const pinPairs = [now.charge_pin1_c, now.charge_pin2_c, now.charge_pin3_c].map((p) => [num(p), p]);
  const topPin = hottest(pinPairs);
  if (topPin) {
    put('port', 'left', { label: 'Charge port', main: topPin[0], kind: 'temperature', digits: 0, pair: topPin[1], band: bandIn(topPin[0], EDGES.port),
      detail: [{ label: 'pins', values: pinPairs.map((p) => p[0]).filter((x) => x != null), kind: 'temperature', digits: 0 }] });
  }

  const cabin = num(now.cabin_c);
  if (cabin != null) {
    const set = [setpointOf(now.setpoint_left_c), setpointOf(now.setpoint_right_c)].filter(Boolean);
    const words = set.map((s) => s.text ?? s.value);
    const outside = num(now.outside_c);
    put('cab', 'right', { label: 'Cabin', main: cabin, kind: 'temperature', digits: 1, pair: now.cabin_c, band: bandIn(cabin, EDGES.cabin),
      detail: [words.length ? { label: 'set', values: words.length === 2 && words[0] === words[1] ? [words[0]] : words, kind: 'temperature', digits: 1 } : null,
        T('outside', outside, 1)].filter(Boolean) });
  }

  // (the coolant at the battery's inlet is not on the Overview: the Stream Deck and MQTT have it)
  const pt = num(now.powertrain_inlet_c);
  if (pt != null) {
    put('cool', 'right', { label: 'Coolant', main: pt, kind: 'temperature', digits: 1, pair: now.powertrain_inlet_c, band: bandIn(pt, EDGES.coolant), detail: [] });
  }

  const order = (keys) => keys.map((k) => parts[k]).filter(Boolean);
  const left = order(['fl', 'fm', 'bat', 'port', 'rl']), right = order(['fr', 'cab', 'cool', 'rm', 'rr']);
  return { left, right, all: [...left, ...right], mapped };
}

/** One row of the list: `{ key, label, items, pair, at, title? }` (null when the car sent nothing for it). */
const row = (key, label, items, pair, extra = {}) => {
  const shown = items.filter((it) => it && (it.text != null || (it.values || []).length));
  return shown.length ? { key, label, items: shown, pair, at: atOf(pair), ...extra } : null;
};

/**
 * The list under the drawing: `[{ title, rows }]` in three groups, a row (and a group) left out where the car sent
 * nothing. Drive units: each unit's stator, magnet and inverter. Battery: the average brick, the spread, the lowest and
 * highest brick, the coolest and warmest sensor, the coolant at the powertrain's inlet (the battery's is not on the
 * Overview). Tyres and cabin: each tyre's temperature and pressure (by wheel once the sensors are mapped, else "Sensor 1" to "Sensor 4" in
 * the car's own order; a low one says how far under, mapped or not), the cabin with its set point, the outside temperature.
 * `opts.tyre`: the tyres as `shared/tyres.js` judges them (`low`, `against`).
 */
export function listGroups(n, { tyre = null } = {}) {
  const now = n || {};
  const mapped = now.tyres_slots_mapped === true;
  const rows = (...r) => r.filter(Boolean);
  const unit = (side, c, m, i) => rows(
    num(c) == null ? null : row(`${side}-stator`, `${side} stator`, [T(null, num(c), 0)], c),
    num(m) == null ? null : row(`${side}-magnet`, `${side} magnet`, [T(null, num(m), 0)], m),
    num(i) == null ? null : row(`${side}-inverter`, `${side} inverter`, [T(null, num(i), 0)], i));
  const drive = [...unit('Front', now.front_motor_c, now.front_magnet_c, now.front_inverter_c), ...unit('Rear', now.rear_motor_c, now.rear_magnet_c, now.rear_inverter_c)];

  const b = now.bricks && now.bricks.count > 0 ? now.bricks : null;
  const stats = b ? brickTones(b).stats : null;
  const cool = b?.coolest_c, warm = b?.warmest_c;
  const bp = b ? { at_ms: b.at_ms } : null;
  const sensors = [cool, warm].filter((t) => t && t.sensor != null).map((t) => `Sensor ${t.sensor}`).join(' · ') || null;
  const pack = rows(
    stats && stats.avg != null ? row('avg', 'Average brick', [{ values: [stats.avg], kind: 'voltage', digits: 4 }], bp) : null,
    stats && stats.spreadMv != null ? row('spread', 'Spread', [{ text: `${Math.round(stats.spreadMv)} mV` }], bp) : null,
    stats && stats.readings > 1 && stats.hi.v > stats.lo.v ? row('extremes', 'Lowest · highest', [{ text: `brick ${stats.lo.n} · brick ${stats.hi.n}` }], bp) : null,
    cool || warm ? row('sensors', cool && warm ? 'Coolest · warmest' : cool ? 'Coolest' : 'Warmest',
      [cool && typeof cool.value === 'number' ? T(null, cool.value, 1) : null, warm && typeof warm.value === 'number' ? T(null, warm.value, 1) : null].filter(Boolean), { at_ms: Math.max(cool?.at_ms ?? 0, warm?.at_ms ?? 0) || null }, { title: sensors }) : null,
    num(now.powertrain_inlet_c) == null ? null : row('drive-inlet', 'Drive inlet', [T(null, num(now.powertrain_inlet_c), 1)], now.powertrain_inlet_c));

  const tyres = WHEELS.map(([key, word], i) => {
    const c = num(now.tyres_c?.[i]), kpa = num(now.tyres_kpa?.[i]);
    const { low, under } = tyreLow(tyre, i, kpa);
    return row(`tyre-${key}`, mapped ? word : `Sensor ${i + 1}`, [T(null, c, 0), kpa == null ? null : { values: [kpa], kind: 'pressure' }].filter(Boolean), c != null ? now.tyres_c[i] : now.tyres_kpa?.[i], { low, under });
  });
  const set = [setpointOf(now.setpoint_left_c), setpointOf(now.setpoint_right_c)].filter(Boolean).map((s) => s.text ?? s.value);
  const setWords = set.length === 2 && set[0] === set[1] ? [set[0]] : set;
  const cabin = num(now.cabin_c);
  const out = num(now.outside_c);
  const rest = rows(
    ...tyres,
    cabin == null ? null : row('cabin', setWords.length ? 'Cabin · set' : 'Cabin', [T(null, cabin, 1), setWords.length ? { values: setWords, kind: 'temperature', digits: 1 } : null].filter(Boolean), now.cabin_c),
    out == null ? null : row('outside', 'Outside', [T(null, out, 1)], now.outside_c));
  return [{ title: 'Drive units', rows: drive }, { title: 'Battery', rows: pack }, { title: 'Tyres and cabin', rows: rest }].filter((g) => g.rows.length);
}

/** Where the pack lies on the drawing (viewBox 0 0 260 560): under the glass roof, between the axles. */
export const PACK_BOX = { x: 60, y: 140, width: 140, height: 256 };
const MODULE_GAP = 4;

/**
 * The geometry of a known layout (`packLayout`'s `{ kind: 'modules' }`) in the pack's box: one entry per module, in the
 * layout's order, `{ x, y, width, height, pitch, tiles }` with a rect `{ x, y, width, height }` per brick of
 * `module.bricks` (same order: from the front). The modules lie side by side, each as long as its bricks (an outer
 * module shorter than a centre one is centred against it), a brick a band across its module; the pack lying across
 * (110) stacks its five modules front to rear, each brick a thin row.
 */
export function packGeometry(layout) {
  const mods = layout.modules, n = mods.length, box = PACK_BOX, pad = 6;
  if (layout.across) {
    const height = (box.height - 2 * pad - (n - 1) * MODULE_GAP) / n, width = box.width - 2 * pad;
    return mods.map((m, i) => {
      const y = box.y + pad + i * (height + MODULE_GAP), x = box.x + pad, pitch = height / m.n, gap = pitch > 6 ? 1.2 : 0.5;
      return { x, y, width, height, pitch, tiles: m.bricks.map((_, k) => ({ x, y: y + k * pitch + gap / 2, width, height: pitch - gap })) };
    });
  }
  const width = (box.width - (n - 1) * MODULE_GAP) / n, longest = Math.max(...mods.map((m) => m.len)), full = box.height - 2 * pad;
  return mods.map((m, i) => {
    const height = full * m.len / longest, x = box.x + i * (width + MODULE_GAP), y = box.y + (box.height - height) / 2;
    const pitch = height / m.n, gap = pitch > 6 ? 1.2 : 0.5;
    return { x, y, width, height, pitch, tiles: m.bricks.map((_, k) => ({ x, y: y + k * pitch + gap / 2, width, height: pitch - gap })) };
  });
}

/** Half the width of the outline the lowest and the highest brick are drawn with (car.css `.veh-b.is-min` and `.is-max`: 1.6). */
const OUTLINE_HALF = 0.8;

/**
 * Where the ring texture of a round-cell pack goes over a brick `tile` (one of packView's, with its `rect`): `null` for
 * a brick with no reading, as the Pack card draws none there; else its rect, drawn in by half the outline's width on the
 * lowest and the highest brick so the texture stays off the stroke.
 */
export function ringRect(tile) {
  if (!tile || tile.empty || !tile.rect) return null;
  const { x, y, width, height } = tile.rect, d = tile.min || tile.max ? Math.min(OUTLINE_HALF, width / 4, height / 4) : 0;
  return { x: x + d, y: y + d, width: width - 2 * d, height: height - 2 * d };
}

/**
 * The stroke width of the outline drawn round the lowest and the highest brick (`tile` as packView has it, with its `rect`):
 * the outline's 1.6, but never more than half the brick's height, so a thin row of the pack lying across (110: about 1.57
 * tall) keeps half its own colour showing inside the stroke.
 */
export function outlineWidth(tile) {
  const h = tile?.rect?.height;
  return Math.min(2 * OUTLINE_HALF, Number.isFinite(h) && h > 0 ? h / 2 : 2 * OUTLINE_HALF);
}

/**
 * The pack as the drawing shows it: null when the car sent no bricks (a legacy Model S/X or an API-only car has none:
 * no pack is drawn); else `{ kind, at, tones, layout, modules }`. `kind` is 'modules' for a pack whose layout is known
 * (the Battery page's Pack card has the same one, numbered by `orient`, the choice kept for the car) and `modules` then
 * one entry per module: `{ number, n, geometry, tiles }` with `geometry` as packGeometry gives it and `tiles` the
 * module's bricks from the front (`brickTones`' tile of each, with its `rect`); any other pack is 'floor': its outline
 * alone, no tile, since no layout of it is published.
 */
export function packView(n, orient = DEFAULT_ORIENT) {
  const b = n?.bricks;
  if (!b || !(b.count > 0)) return null;
  const layout = packLayout(b.count, orient);
  const tones = brickTones(b);
  if (layout.kind !== 'modules') return { kind: 'floor', at: b.at_ms ?? null, tones, layout, modules: null };
  const geo = packGeometry(layout);
  const modules = layout.modules.map((m, i) => ({ number: m.number, n: m.n, geometry: geo[i], tiles: m.bricks.map((k, j) => ({ ...tones.tiles[k - 1], rect: geo[i].tiles[j] })) }));
  return { kind: 'modules', at: b.at_ms ?? null, tones, layout, modules };
}
