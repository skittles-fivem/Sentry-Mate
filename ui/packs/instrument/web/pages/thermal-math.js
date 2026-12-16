// The readings of the Thermal page, worked out without a page: what each one says, whether it is current, how the
// octovalve joins the coolant pipes, which valves are open and how fast the fluids move. A reading the car did not
// send stays unknown (null) all the way: a dash, a neutral valve, no flow; never a made-up number.
// Pure: ui/tools/thermal-math.test.js.

import { DASH, parts } from '../shared/units.js';
import { formatNumber } from '../shared/i18n.js';

/** The page follows the car's stream this closely while it is live (ms), and looks this seldom otherwise. */
export const READ_LIVE_MS = 1000;
export const READ_IDLE_MS = 15_000;
/** A live view this old (ms) is not live any more. */
export const FRESH_MS = 15_000;
/** A reading this much older (ms) than the newest one says its own age. */
export const OLDER_MS = 60_000;

/** The car's names for how the octovalve joins the pipes. */
export const LOOPS = Object.freeze({ bypass: 'Series Radiator Bypass', series: 'Series', parallel: 'Parallel', ambient: 'Ambient Source' });
/** The octovalve's position (degrees) -> how it joins the pipes. Only positions that are known for certain: any other
 * one is drawn with no joins. A new one is one line here. */
const OCTOVALVE = Object.freeze([[5, 'series'], [65, 'ambient'], [95, 'bypass'], [125, 'parallel']]);
const OCTOVALVE_NEAR = 2;
/** The four lengths of coolant pipe the octovalve joins (P powertrain, R radiator, C chiller, B battery): for each way
 * it stands its rings, each in the order the coolant runs, with the name of the speed it runs at. */
const PARTS = Object.freeze({ bypass: [['PCB', 'coolant']], series: [['PRCB', 'coolant']], parallel: [['PR', 'powertrain'], ['BC', 'battery']], ambient: [['PB', 'powertrain'], ['CR', 'battery']] });
export const loopParts = (loop) => PARTS[loop] ?? [];

/** The valves of the refrigerant circuit -> their reading: percent open, or for `sol`, the liquid-cooled condenser's
 * shut-off valve, whether it is. */
export const VALVES = Object.freeze({ recirc: 'recirc_pct', lcc: 'lcc_pct', sol: 'lcc_solenoid', ccr: 'cabin_right_pct', ccl: 'cabin_left_pct', chill: 'chiller_pct', evap: 'evaporator_pct' });
/** Under this many percent a valve counts as closed. */
export const OPEN_PCT = 1;

/** Coolant: units of the drawing a second for each RPM of its pump. Refrigerant: one speed whenever the compressor
 * runs, whatever its RPM, as the car draws it. Fans and pump wheels: degrees a second for each RPM. */
const COOLANT_PER_RPM = 0.096, REFRIGERANT_SPEED = 145, WHEEL_PER_RPM = 300 / 3300;

/** Readings of a computer bus that the car puts to sleep while the rest of it is awake. */
export const SLEEPERS = new Set(['autopilot_c']);

const numberOf = (pair) => (pair && typeof pair.value === 'number' && Number.isFinite(pair.value) ? pair.value : null);

export function loopOf(deg) {
  if (deg == null) return null;
  return OCTOVALVE.find(([at]) => Math.abs(at - deg) <= OCTOVALVE_NEAR)?.[1] ?? null;
}

/** true open, false closed, null not known. */
export const valveOpen = (pct) => (pct == null ? null : pct >= OPEN_PCT);

/** Whether the car's live view is live: `elapsedMs` is how long ago the answer came in. */
export function isLive(body, elapsedMs = 0) {
  const l = body?.live;
  return l?.state === 'live' && (l.age_ms ?? 0) + Math.max(0, elapsedMs) <= FRESH_MS;
}

/**
 * What the page draws, from the answer of /cars/{car}/thermal (null before there is one):
 *   num(name)  the reading or null (is(name): one that is true or false)   at(name)  its time or null       now(name)  it, only while it is current
 *   standing(valve)  a valve in words   loop, open { valve: true | false | null }, comp (the compressor runs: true | false | null), mode (words or null)
 *   still { coolant, powertrain, battery }  the pumps of that loop are known to stand: nothing moves in it
 *   sleeps(name)  the reading's part sends nothing while the rest of the car does (the Autopilot computer on its own bus)
 *   newest     the time of the newest reading (null: none at all)   live   speed { coolant, powertrain, battery, refrigerant }
 *   says       what the car is doing, in one line (null: not known)
 *   spin(name) how fast a wheel with this reading turns (degrees a second; 0 unless it is current)
 * `heard`: the names of readings this car is known to have sent before.
 */
export function readingsOf(body, elapsedMs = 0, heard = null) {
  const values = body?.values || {};
  const num = (k) => numberOf(values[k]);
  const is = (k) => (typeof values[k]?.value === 'boolean' ? values[k].value : null);
  const at = (k) => (values[k]?.value == null ? null : values[k].at_ms ?? null);
  const live = isLive(body, elapsedMs);
  const times = Object.keys(values).map(at).filter((x) => x != null);
  const newest = times.length ? Math.max(...times) : null;
  // (the server says of each reading whether the car's stream gave it and it still holds)
  const current = (k) => live && at(k) != null && values[k].live === true;
  const now = (k) => (current(k) ? num(k) : null);
  // whether the compressor runs: its own reading, else its speed
  const on = is('compressor_on'), turns = num('compressor_rpm');
  const comp = on != null ? on : turns == null ? null : turns > 0;
  const open = {};
  for (const [v, k] of Object.entries(VALVES)) open[v] = is(k) ?? valveOpen(num(k));
  const pump = now('powertrain_pump_rpm'), battery = now('battery_pump_rpm');
  const mode = values.heat_pump_mode?.value;
  const stands = (...k) => k.every((x) => num(x) === 0);
  return {
    num, is, at, now, live, newest, open,
    sleeps: (k) => SLEEPERS.has(k) && live && !current(k) && (at(k) != null || !!heard?.has(k)),
    standing: (v) => (open[v] == null ? 'Unknown' : open[v] && num(VALVES[v]) != null ? valveWords(num(VALVES[v])) : open[v] ? 'Open' : 'Closed'),
    loop: loopOf(num('octovalve_deg')),
    comp,
    mode: modeWords(mode),
    says: saying(comp, mode, open),
    speed: {
      // (the loop the powertrain's pump drives, in series both: the battery's pump alone moves it too; and the loop
      // that only the battery's pump drives)
      coolant: (pump || battery || 0) * COOLANT_PER_RPM,
      powertrain: (pump || 0) * COOLANT_PER_RPM,
      battery: (battery || 0) * COOLANT_PER_RPM,
      refrigerant: comp && current(on != null ? 'compressor_on' : 'compressor_rpm') ? REFRIGERANT_SPEED : 0,
    },
    still: { coolant: stands('powertrain_pump_rpm', 'battery_pump_rpm'), powertrain: stands('powertrain_pump_rpm'), battery: stands('battery_pump_rpm') },
    spin: (k) => (now(k) || 0) * WHEEL_PER_RPM,
  };
}

/** The heat pump's modes the server names -> in words, and what each one warms. */
const MODES = Object.freeze({
  off: ['Off', ''], battery_heat: ['Battery heat', 'battery'], cabin_heat: ['Cabin heat', 'cabin'],
  cabin_battery_heat: ['Cabin and battery heat', 'cabin battery'], cabin_heat_from_coolant: ['Cabin heat from the coolant', 'cabin'],
});

/**
 * What the car is doing, in one line; null when that is not known, and when the mode, the compressor and the valves do
 * not agree (one of them is then on its way). Where heat goes: the mode and the valves. Where it is taken: the valves alone.
 */
export function saying(comp, mode, open) {
  if (comp == null) return null;
  const warms = MODES[mode]?.[1] ?? null; // (null: a mode without a name here, or none)
  if (!comp) return warms ? null : 'The heat pump is off';
  const cabin = open.ccl === true || open.ccr === true, coolant = open.lcc === true || open.sol === true, chill = open.chill === true, evap = open.evap === true;
  const source = chill && !evap ? ' with heat from the coolant' : '';
  if (warms) {
    if (warms.includes('cabin') !== cabin || warms.includes('battery') !== coolant) return null;
    if (mode === 'cabin_heat_from_coolant' && !chill) return null;
    if (warms === 'battery') return evap ? null : 'Warming the battery';
    if (evap) return coolant ? null : 'Warming and drying the cabin air';
    return `Warming the cabin${coolant ? ' and the battery' : ''}${coolant ? '' : source}`;
  }
  if (warms === '' && cabin && !evap) return null; // (off, yet the cabin's condensers are in use)
  if (evap) return cabin ? 'Drying the cabin air' : chill ? 'Cooling the cabin and the coolant' : 'Cooling the cabin';
  if (cabin) return coolant ? null : `Warming the cabin${source}`;
  return chill && !coolant ? 'Cooling the coolant' : null; // (with its condenser open too the coolant is cooled and warmed)
}

/** The heat pump's mode in words, or null. */
export function modeWords(mode) {
  if (typeof mode !== 'string' || !mode.trim()) return null;
  const s = mode.trim().replace(/_/g, ' ');
  return MODES[mode.trim()]?.[0] ?? s[0].toUpperCase() + s.slice(1);
}

/* ---- words and units: { number, unit }; with no reading { number: the dash, unit: '', of: the unit it would have } */
const none = (unit) => ({ number: DASH, unit: '', of: unit });
const whole = (v) => formatNumber(v, { maximumFractionDigits: 0, useGrouping: false, signDisplay: 'negative' });
const of = (v, kind, opts) => { const p = parts(v ?? 0, kind, opts); if (v == null) return none(p.unit); return { number: p.number, unit: p.unit }; };

/** A temperature in the person's unit, whole as on the car's screen. */
export const temperature = (c) => of(c, 'temperature', { digits: 0 });
/** A pressure in the page's own unit (psi or bar). */
export const pressure = (kpa, unit, digits = 0) => of(kpa, 'pressure', { units: { pressure: unit }, digits });
export const rpm = (v) => (v == null ? none('RPM') : { number: whole(v), unit: 'RPM' });
export const flowRate = (v, digits = 0) => (v == null ? none('L/min') : { number: formatNumber(v, { minimumFractionDigits: digits, maximumFractionDigits: digits }), unit: 'L/min' });
/** The two pieces as one text, a temperature's unit close up as on the car's screen. */
export const joined = (p, sep = '') => (p.unit ? p.number + sep + p.unit : p.number);
/** The octovalve in words: its name, its position when that has no name yet, or the dash. */
export function octovalveWords(deg) {
  if (deg == null) return DASH;
  const loop = loopOf(deg);
  return loop ? LOOPS[loop] : `Unknown position (${whole(deg)}°)`;
}
/** The line under the motors' oil, '' for none: why there is nothing, or that a temperature shown is still rough. */
export function oilNote(r, motors) {
  if (motors.every((m) => r.num(`${m}_oil_c`) == null && r.num(`${m}_oil_flow_lpm`) == null)) return 'Shown while the motors are awake.';
  if (motors.some((m) => r.num(`${m}_oil_c`) != null && r.is(`${m}_oil_sure`) !== true)) return 'The car is still working out the oil temperature. This takes about 8 minutes after it wakes.';
  return '';
}
/** A fluid's bottle in words: the car says it has enough, or not. */
export const bottleWords = (ok) => (ok == null ? DASH : ok ? 'OK' : 'Low');
/** A valve in words. */
export function valveWords(pct) {
  if (pct == null) return DASH;
  return valveOpen(pct) ? `${whole(pct)} % open` : 'Closed';
}
/** The page's pressure unit from the person's preference: psi unless they chose bar. */
export const pressureUnit = (prefs) => (prefs?.thermal_pressure === 'bar' ? 'bar' : 'psi');
/** The screens the page can show, and the one an address asks for. */
export const SCREENS = Object.freeze(['coolant', 'refrigerant', 'both']);
export const screenOf = (query) => (SCREENS.includes(query?.screen) ? query.screen : 'coolant');
